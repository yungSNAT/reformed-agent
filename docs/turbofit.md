# Adaptive local inference with TurboFit

Use `reformed-turbofit` to keep the same model name in Reformed Agent as
available memory changes. The optional Rust service tries shorter contexts
for the current model, then the next model in your list. It unloads its
model if none fits. Each usable context has at least 65,536 tokens.

The service uses a dedicated [llama.cpp router](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)
or a local [Ollama](https://docs.ollama.com/faq) server with cloud features
disabled. It implements the adaptive selection and recovery
behaviour of [TurboFit](https://github.com/SouthpawIN/turbofit) in Rust.
There is no Python plugin, model download or change to your settings.

## Start with llama.cpp

1. Build the optional binary in the Reformed Agent checkout.

   ```sh
   cargo build --release --locked -p hermes-http --bin reformed-turbofit
   ```

   The commands below assume the resulting binary is on your path.
   Its name on Windows is `reformed-turbofit.exe`.

2. Use a recent `llama-server` with router memory measurements. Give it
   a dedicated port and an INI file containing only trusted local GGUF
   paths. Keep downloads, automatic loading and other clients off this
   router. Choose contexts that the model supports. This example uses
   one CPU model and a single slot. Replace both paths with its path.

   ```ini
   version = 1

   [*]
   parallel = 1
   offline = true
   n-gpu-layers = 0
   load-on-startup = false

   [writer-131072]
   model = /models/writer.gguf
   ctx-size = 131072

   [writer-65536]
   model = /models/writer.gguf
   ctx-size = 65536
   ```

   ```sh
   llama-server --offline --host 127.0.0.1 --port 8080 --models-preset models.ini --models-max 1 --no-models-autoload --models-memory-margin 1024
   ```

3. Wait for `GET http://127.0.0.1:8080/models` to show measured presets.
   Start TurboFit in another terminal.

   ```sh
   reformed-turbofit auto 8080
   ```

   This reads the router once to create an in-memory configuration.
   The gateway listens on `127.0.0.1:8091`. The first accepted request
   loads a model. Stop the service with Ctrl+C to release it.

## Connect Reformed Agent

Add `turbofit` alongside the other providers in the profile that should use
local inference. Keep any existing `custom` provider. The cloud policy applies
to the whole profile, so use a separate profile if you also need cloud models.

```yaml
safety:
  cloud_escalation: never
llm_providers:
  turbofit:
    model: auto
    base_url: http://127.0.0.1:8091/v1
```

Check the advertised models, then ask for a short reply. The model list
alone cannot establish that the weights load or produce tokens.

```sh
curl http://127.0.0.1:8091/v1/models
reformed --model turbofit:auto -z "Write one sentence about rain."
curl http://127.0.0.1:8091/turbofit/status
```

## Preview or change the order

With the dedicated router idle, run `reformed-turbofit setup 8080` to
print a JSON configuration. Save it to a new file named `profiles.json`
and edit the order or reserves there. Setup lists skipped entries on
standard error. It never writes a file or loads weights.

```sh
reformed-turbofit check profiles.json
reformed-turbofit probe profiles.json
reformed-turbofit plan profiles.json
reformed-turbofit serve profiles.json
```

- `check` validates only the file.
- `probe` reads available RAM and any required card budgets.
- `plan` checks the idle router and prints the recommended main and
  auxiliary presets, available memory and matching provider settings.
  A null recommendation means no matching preset fits now.
- `serve` starts the gateway with that file. Stop any earlier instance
  first. Restart the service after changing a file or router preset.

Setup groups names ending in `-<context>` and orders groups alphabetically.
Within each group, contexts run from largest to smallest. It imports
presets with text input and output only when the minimum and maximum
agree on the context and memory needed. It adds the bytes for weights,
context and computation on each device and rounds up to MiB. Before a
load, a new router measurement can rule out a preset that exceeds a
saved budget. After loading, the gateway checks the actual allocation
when the router reports it. If it exceeds a budget or uses an unlisted
card, the gateway releases the model before sending the prompt. The
router cannot account for unmeasured adapters or projectors.

If the router lacks measurements, use a file based on the example below.
The numbers illustrate the format. Replace them with measured peak
requirements for your weights, context and device placement before use.

```json
{
  "listen_port": 8091,
  "router_port": 8080,
  "reserve_ram_mib": 2048,
  "reserve_vram_mib": 1024,
  "recovery_samples": 3,
  "preference": "chain",
  "models": [
    {
      "name": "writer",
      "steps": [
        {"preset": "writer-131072", "context": 131072, "ram_mib": 12000},
        {"preset": "writer-65536", "context": 65536, "ram_mib": 9000}
      ]
    }
  ]
}
```

For discrete cards, add `"vram_mib": [6000, 2000]` to a step to charge
6,000 MiB to card 0 and 2,000 MiB to card 1. The reserve applies separately
to each card in use. Keep CUDA and `nvidia-smi` device numbering aligned.
If a required reading is missing, that step is ineligible. A CPU preset
must actually disable GPU offload. On shared memory systems include the
entire allocation in the RAM measurement.

Put main models in your preferred order. Mark an optional smaller model
with `"auxiliary": true` and explicitly select `turbofit:aux`
for that work. The router serves one preset at a time. A named model
such as `turbofit:writer` restricts the choice to its own contexts.
The names `auto` and `aux` are reserved.

## Use Ollama with measured profiles

Start with a dedicated Ollama server in
[local-only mode](https://docs.ollama.com/faq#how-do-i-disable-ollamas-cloud-features).
Set `OLLAMA_NO_CLOUD=1` for that server, restart it and confirm that
`GET /api/status` returns `cloud.disabled` set to `true`. Use a version
that understands the `:local` suffix and reports
`serving_context_length` on `/api/show` and `context_length` on `/api/ps`.
If the server cannot confirm these, the gateway refuses to send the prompt.

1. Create a local alias for each context using an Ollama Modelfile
   with a fixed `PARAMETER num_ctx`. For example, `writer-65536:latest`
   should use `PARAMETER num_ctx 65536`. Measure RAM and per-card VRAM
   with that alias on your hardware.
2. Add `"engine": "ollama"` to the top level of the JSON example and
   change `router_port` to your Ollama port, usually 11434. Use bare
   names such as `writer-65536` for presets. Omit any preset you lack.
   Update the example memory costs.
3. Run `check`, `plan` and `serve` with this file. Use the same
   `turbofit:auto` settings as for llama.cpp. Automatic measurement
   import with `setup` or `auto` requires llama.cpp.

## Control a running gateway

| Request | Behaviour |
|---|---|
| `GET /v1/models` | Lists the configured model names and aliases. |
| `POST /v1/chat/completions` | Accepts text, tools and streamed or ordinary replies. |
| `GET /turbofit/status` | Shows the active request, preset, fallback order, last memory reading, recovery progress and selection error. |
| `POST /turbofit/rescan` | Refreshes available memory without loading or switching models. |
| `POST /turbofit/shift` | Changes the selection for subsequent decisions without editing the file. |

Send a JSON body such as `{"preference":"chain","pinned":"writer"}`
to pin a main model. Send `{"preference":"chain"}` to clear the pin.
A pin cannot bypass the memory reserve or the request's context budget.

To rank by `speed`, supply measured `tokens_per_second` on each model.
For `intelligence`, supply comparable positive integer `quality` scores up
to 10,000. The `balanced` preference multiplies the 2 measures. Equal
scores keep the file order. Automatic setup supplies neither score.

## Limits and recovery

The gateway accepts requests from native clients on IPv4 loopback.
It rejects browser origins and unexpected hosts. Use a trusted machine
because other processes on it can reach the unauthenticated local ports.
It forwards no client credentials, follows no redirects and has no remote
fallback. Keep the router on loopback as well.

The gateway allows one in-flight request, including the full response
stream. It checks the model and available memory at dispatch and every
5 seconds between requests. It waits for consecutive good readings before
moving back up, checks memory again after a change and releases its model
after 5 minutes idle. It leaves models owned by other clients alone.

Status is available during a stream. A null `fits_memory` means memory
is unknown. A positive result estimates whether a preset fits after
releasing the current one. It does not guarantee that the router has
that preset. A failed load waits 60 seconds before another attempt.
If host memory readings disappear, the service yields its model.

Linux uses available RAM and the tighter limits on the service's visible
cgroup v2 hierarchy. Run the engine and gateway in the same memory group.
Windows reads available physical RAM. macOS counts free and inactive
pages. Discrete GPU readings require NVIDIA's `nvidia-smi`. The automatic
importer recognises host and CUDA measurements. Use manual RAM profiles
for unified memory.

Requests are limited to 2 MiB. The gateway budgets one token per serialised
UTF-8 byte, framing space and the requested output allowance. It reserves
4,096 output tokens by default. This conservative estimate can reject a
prompt that the tokenizer could fit. The model still enforces its own limit.

HTTP 413 means the request exceeds the budget. HTTP 503 can mean a busy
service, missing measurements, insufficient memory or a router failure.
Check status and the dedicated router before retrying. If a completion
fails after dispatch, the gateway never replays the prompt on another model.
