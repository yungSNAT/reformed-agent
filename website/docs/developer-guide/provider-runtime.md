---
sidebar_position: 4
title: "Provider Runtime Resolution"
description: "How Hermes resolves providers, credentials, API modes, and auxiliary models at runtime"
---

# Provider Runtime Resolution

Hermes has a shared provider runtime used by the CLI, the gateway and other entry points.

Primary implementation, under `crates/`:

- `hermes-provider-runtime/src/lib.rs`: chooses the provider and model, and builds the first client
- `hermes-core/src/providers.rs`: provider ids, aliases and API key variables
- `hermes-agent/src/provider_profiles.rs`: default addresses, address variables, key resolution and request rules
- `hermes-agent/src/agent_loop/methods_runtime_provider.rs`: builds a client when the model changes during a run
- `hermes-agent/src/auxiliary_builder.rs`: auxiliary model routing
- `hermes-cli/src/model_switch.rs`: model choice in the CLI

If you are trying to add a new first-class inference provider, read [Adding Providers](./adding-providers.md) alongside this page.

## Resolution precedence

The model setting can name its provider, as in `openrouter:anthropic/claude-sonnet-4.6`. If it does not, Hermes looks for a provider whose configured `model` is the same, then uses the only configured provider if there is just one, and then uses `openai`.

For the provider's **address**, most providers use the first of:

1. `base_url` in `config.yaml`
2. the provider's address variable, such as `DEEPSEEK_BASE_URL`
3. the provider's default address

For `gmi`, `arcee`, `xiaomi`, `tencent-tokenhub`, `deepinfra`, `upstage`, `together`, `reka`, `bf16` and the local servers, such as `ollama-local` and `lmstudio`, the address variable comes before `base_url`. `HERMES_BASE_URL` replaces the address of every provider in the config. `openrouter` always uses its own address.

For its **API key**, Hermes uses the first of:

1. the provider's own key variable, if `crates/hermes-config/src/loader/env_bridges.rs` lists it. That list has `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY` and others
2. `api_key` in `config.yaml`
3. the variable that `api_key_env` names in `config.yaml`
4. the provider's other key variables
5. a stored sign-in

## Providers

Current provider families include (see `KNOWN_PROVIDERS` in `providers.rs` for the full set):

- AI Gateway (Vercel)
- OpenRouter
- Nous Portal
- OpenAI Codex
- Copilot / Copilot ACP
- Anthropic (native)
- Google / Gemini (`gemini`, `google-gemini-cli`)
- Alibaba / DashScope (`alibaba`, `alibaba-coding-plan`)
- DeepSeek
- Z.AI
- Kimi / Moonshot (`kimi-coding`, `kimi-coding-cn`)
- MiniMax (`minimax`, `minimax-cn`)
- Kilo Code
- Hugging Face
- OpenCode Zen / OpenCode Go
- AWS Bedrock
- Azure Foundry
- NVIDIA NIM
- xAI (Grok)
- Arcee
- GMI Cloud
- StepFun
- Qwen OAuth
- Xiaomi
- Ollama Cloud
- LM Studio
- Tencent TokenHub
- Custom (`provider: custom`) — first-class provider for any OpenAI-compatible endpoint
- Named custom providers (`custom_providers` list in config.yaml)

## AI Gateway

Set `AI_GATEWAY_API_KEY` in `~/.reformed-agent/.env` and run with `--provider ai-gateway`. Hermes fetches available models from the gateway's `/models` endpoint, filtering to language models with tool-use support.

## Native Anthropic path

When provider resolution selects `anthropic`, Hermes uses the native Anthropic Messages API through `crates/hermes-agent/src/provider/anthropic.rs`.

## OpenAI Codex path

`openai-codex` uses the Responses API through its own client. `openai` uses the same client at start-up when its key is a ChatGPT sign-in token.

## Auxiliary model routing

Two side tasks have a model of their own:

- The `vision_analyze` tool reads the `AUXILIARY_VISION_*` variables. See `crates/hermes-tools/src/backends/vision.rs`.
- `hermes kanban specify` reads `auxiliary.triage_specifier` in `config.yaml`. See `crates/hermes-cli/src/kanban/specify.rs`.

Context compression does not use a model. `crates/hermes-agent/src/context.rs` writes the summary.

## Fallback models

Hermes supports a fallback chain: a list of models tried in order when the primary model fails.

### How it works internally

1. **Config**: `fallback_models`, `fallback_providers` and `fallback_model` in `config.yaml` join into 1 list, in that order and without repeats. An entry is either `provider:model` text or a mapping with `provider` and `model`. An entry with no `model` is skipped.

2. **Environment**: `HERMES_FALLBACK_MODELS` (a comma-separated list) replaces the list from `config.yaml`. If it is not set, `HERMES_FALLBACK_MODEL` replaces the list with a single model.

3. **At start-up**: if the primary model has no credentials, a chat session or the gateway starts with the first model in the chain that has them. `hermes chat -q` skips this step.

4. **During a run**, the agent loop in `methods_prompt_llm.rs` uses the chain:
   - after the retries for a failed request run out (3 retries by default)
   - at once on a rate limit, when changing to another key in the credential pool cannot help

   The loop sends each fallback's model name to the client that is already in use. It does not build a client for the fallback's own provider.

   An error that a retry cannot fix, such as a failed sign-in, does not use the chain. The run stops with the error. So does a streamed reply that fails after its first text, once it cannot be [started again](#lost-connections).

5. **Next request**: the fallback answers only the request that failed. The next request tries the primary model again.

### Where the chain applies

- **CLI and gateway**: both build their agent settings in `crates/hermes-app-runtime/src/lib.rs`, which adds the chain.
- **Subagents**: a subagent copies its parent's settings, with the chain.
- **Cron jobs**: the job runner in `crates/hermes-cron/src/runner.rs` makes its own agent settings and does not add the chain.
- **Auxiliary tasks**: they do not use the chain. See [Auxiliary model routing](#auxiliary-model-routing).

## Lost connections

### Part-way through a streamed reply

The agent loop requests the reply again, up to `HERMES_STREAM_RETRIES` times. Each request counts towards the session's spending limit, because the provider may charge for all of them. Tools run only once a reply is whole, so a tool call in a dropped reply never starts.

A connection can also close without an error. If the stream ends with no end marker (a finish reason, `[DONE]` or the provider's own final event) and the arguments of a tool call are not complete JSON, the agent loop treats it as a dropped connection. A reply that holds only text is kept, because some providers send no end marker.

`AgentCallbacks::streamed_text` says what happens to the text already shown:

| Where the reply is shown | Setting | What the user sees |
| --- | --- | --- |
| Terminal UI | `CanWithdraw` | The partial text disappears, then the new reply streams. |
| Chat platforms and the HTTP server | `RepeatedAtEnd` | The preview stops. The finished reply arrives as its own message. |
| Desktop app | `CanWithdraw` | The preview stops, because its window cannot take text back. The finished reply replaces it. If the turn fails or is stopped, the text of the new reply is saved, not the dropped part. |
| Editors (ACP) and any caller that does not choose | `Stays` | The partial text stays and the turn ends with the error. The reply is not requested again, because the editor cannot take text back. |

### A host that cannot be reached

With no network, no address for the host's name or a refused connection, no server receives the request. The agent loop waits for the host and tries again. These waits use none of the retries and cost nothing.

- The user is told once when the wait starts and again when the host answers. The HTTP server has no place to show this, so it only logs it.
- The pauses start at about 1 second and double up to about 30 seconds.
- Stopping the turn ends the wait at once.
- The request fails after 5 minutes (`RetryConfig::max_unreachable_wait_ms`), so a cron job or an unwatched chat still ends.
- Setting `agent.api_max_retries` to `0` turns the wait off as well as the retries.
- If you have set fallback models, those are tried first. The wait starts only when none of them can be reached either.

An answer from the server, such as a failed sign-in, a used-up quota or a refused request, is never treated as an unreachable host. Neither is a refused certificate or a connection that times out.

## Related docs

- [Agent Loop Internals](./agent-loop.md)
- [ACP Internals](./acp-internals.md)
- [Context Compression & Prompt Caching](./context-compression-and-caching.md)
