---
title: Fallback Providers
description: Configure backup models for failed requests, and a backup provider for when your main one has no credentials.
sidebar_label: Fallback Providers
sidebar_position: 8
---

# Fallback Providers

Hermes Agent has 2 ways to keep working when a provider has a problem:

1. **[Credential pools](./credential-pools.md)**: rotate across multiple API keys for the *same* provider (tried first)
2. **Fallback models**: a list of other models to try

This page covers the fallback list, and the side tasks that have a model of their own. Both ways are optional and work independently.

## Primary Model Fallback

Hermes uses your fallback list at 2 main moments:

- **When a request fails.** Hermes sends the request again with the model name of each entry, **to the provider that you are already using**. It does not change to the entry's provider.
- **When a session starts.** If your main provider has no credentials, a chat session or the messaging gateway starts with the first entry whose provider has them. `reformed chat -q` does not do this.

Failed tool calls can also change the model. When calls fail in 2 turns in a row, the rest of that run uses the first fallback entry, at the entry's own provider. Without a list, `openai` models and OpenAI models from Nous Portal use a built-in backup model. A slow reply never changes the model. To turn this off, set `HERMES_PERFORMANCE_GOVERNOR=0`.

### Configuration

Add a `fallback_providers` list to `~/.reformed-agent/config.yaml`. Hermes tries the entries in order:

```yaml
model:
  provider: openrouter
  default: anthropic/claude-opus-4

fallback_providers:
  - provider: openrouter
    model: anthropic/claude-sonnet-4    # for a failed request
  - provider: deepseek
    model: deepseek-chat                # for a start without an OpenRouter key
```

To cover failed requests, list models that your main provider serves.

Each entry needs a `model`. Hermes ignores an entry without one. An entry can also be a string, such as `"openrouter:anthropic/claude-sonnet-4"`.

:::note `fallback_model` vs `fallback_providers`
`fallback_model` holds a single fallback. When both are set, Hermes tries `fallback_providers` first, then `fallback_model`.
:::

### Supported Providers

At the start of a session, an entry counts only if its provider has what this table lists:

| Provider | Value | Requirements |
|----------|-------|-------------|
| AI Gateway | `ai-gateway` | `AI_GATEWAY_API_KEY` |
| OpenRouter | `openrouter` | `OPENROUTER_API_KEY` |
| TrustedRouter | `trustedrouter` (aliases `trusted-router`, `trustedrouter.com`) | `TRUSTEDROUTER_API_KEY` (optional: `TRUSTEDROUTER_BASE_URL`) |
| Nous Portal | `nous` | `reformed setup` (OAuth) |
| OpenAI Codex | `openai-codex` | `reformed setup` (ChatGPT OAuth) |
| GitHub Copilot | `copilot` | `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, or `GITHUB_TOKEN` |
| Anthropic | `anthropic` | `ANTHROPIC_API_KEY` or Claude Code credentials |
| z.ai / GLM | `zai` | `GLM_API_KEY` |
| Kimi / Moonshot | `kimi-coding` | `KIMI_API_KEY` |
| MiniMax | `minimax` | `MINIMAX_API_KEY` |
| MiniMax (China) | `minimax-cn` | `MINIMAX_CN_API_KEY` |
| DeepSeek | `deepseek` | `DEEPSEEK_API_KEY` |
| NVIDIA NIM | `nvidia` | `NVIDIA_API_KEY` (optional: `NVIDIA_BASE_URL`) |
| GMI Cloud | `gmi` | `GMI_API_KEY` (optional: `GMI_BASE_URL`) |
| CoreWeave Inference (not live-tested) | `coreweave` | `COREWEAVE_API_KEY` |
| Together AI (not live-tested) | `together` (aliases `together-ai`, `togetherai`) | `TOGETHER_API_KEY` (optional: `TOGETHER_BASE_URL`) |
| Reka (not live-tested) | `reka` (alias `reka-ai`) | `REKA_API_KEY` (optional: `REKA_BASE_URL`) |
| bf16.ai | `bf16` (aliases `bf16.ai`, `bf16-ai`) | `BF16_API_KEY` (optional: `BF16_BASE_URL`) |
| StepFun | `stepfun` | `STEPFUN_API_KEY` (optional: `STEPFUN_BASE_URL`) |
| Ollama Cloud | `ollama-cloud` | `OLLAMA_API_KEY` |
| Google AI Studio | `gemini` | `GOOGLE_API_KEY` (alias: `GEMINI_API_KEY`) |
| xAI (Grok) | `xai` (alias `grok`) | `XAI_API_KEY` (optional: `XAI_BASE_URL`) |
| AWS Bedrock | `bedrock` | Standard boto3 auth (`AWS_REGION` + `AWS_PROFILE` or `AWS_ACCESS_KEY_ID`) |
| Qwen Portal (OAuth) | `qwen-oauth` | `reformed setup`, after you sign in with the Qwen CLI (optional: `HERMES_QWEN_BASE_URL`) |
| OpenCode Zen | `opencode-zen` | `OPENCODE_ZEN_API_KEY` |
| OpenCode Go | `opencode-go` | `OPENCODE_GO_API_KEY` |
| Kilo Code | `kilocode` | `KILOCODE_API_KEY` |
| Xiaomi MiMo | `xiaomi` | `XIAOMI_API_KEY` |
| Arcee AI | `arcee` | `ARCEEAI_API_KEY` |
| Alibaba / DashScope | `alibaba` | `DASHSCOPE_API_KEY` |
| Alibaba Coding Plan | `alibaba-coding-plan` | `DASHSCOPE_API_KEY` |
| Kimi / Moonshot (China) | `kimi-coding-cn` | `KIMI_CN_API_KEY` |
| Tencent TokenHub | `tencent-tokenhub` | `TOKENHUB_API_KEY` |
| Azure AI Foundry | `azure-foundry` | `base_url` + `api_key_env` (see [Azure AI Foundry](/guides/azure-foundry)) |
| LM Studio (local) | `lmstudio` | None for a local server (optional: `LMSTUDIO_API_KEY`, `LMSTUDIO_BASE_URL`, default `http://127.0.0.1:1234/v1`) |
| Hugging Face | `huggingface` | `HF_TOKEN` |
| Custom endpoint | `custom` | `base_url`, and `api_key_env` if it needs a key (see below; keyless checks allow `localhost` and literal private/loopback/link-local IPs only, not private DNS hostnames or public addresses) |

### Custom Endpoint Fallback

For a custom OpenAI-compatible endpoint, add `base_url` and optionally `api_key_env`:

```yaml
fallback_model:
  provider: custom
  model: my-local-model
  base_url: http://localhost:8000/v1
  api_key_env: MY_LOCAL_KEY          # env var name containing the API key
```

### When Fallback Triggers

The fallback activates automatically when the primary model fails with:

- **Rate limits** (HTTP 429): at once if no other key in the credential pool can take over, otherwise after the retries
- **Errors worth retrying**, such as server errors and dropped connections: after the retries

An auth failure (HTTP 401) ends the turn with an error. It does not activate the fallback.

With `streaming.enabled: true`, a reply that fails whilst it is being streamed also ends the turn with an error.

The fallback answers only the request that failed, and your conversation is kept. The next request tries the primary model again. If a fallback fails too, Hermes tries the next one in the list.

### Examples

**Another model on the same provider:**
```yaml
model:
  provider: anthropic
  default: claude-opus-4-6

fallback_model:
  provider: anthropic
  model: claude-sonnet-4-6
```

**Another provider when the main one has no key:**
```yaml
model:
  provider: anthropic
  default: claude-sonnet-4-6

fallback_model:
  provider: openrouter
  model: anthropic/claude-sonnet-4
```

**A local model when the main provider has no key:**
```yaml
fallback_model:
  provider: custom
  model: llama-3.1-70b
  base_url: http://localhost:8000/v1
```

### Where Fallback Works

| Context | Fallback Supported |
|---------|-------------------|
| CLI sessions | ✔ |
| `reformed chat -q` | ✔ for a failed request, ✘ at the start |
| Messaging gateway (Telegram, Discord, etc.) | ✔ |
| Subagent delegation | ✔ (subagents inherit the fallback list) |
| Cron jobs | ✘ (run with a fixed provider) |
| Auxiliary tasks | ✘ (see below) |

:::tip
`HERMES_FALLBACK_MODELS` (a comma-separated list) replaces the whole list from `config.yaml` for that process. `HERMES_FALLBACK_MODEL` does the same with 1 model. If both are set, Hermes uses `HERMES_FALLBACK_MODELS`.
:::

---

## Auxiliary Tasks

Two side tasks have a model of their own. They do not use the fallback list.

### Vision

The `vision_analyze` tool reads these variables from `~/.reformed-agent/.env`:

| Variable | Description |
|----------|-------------|
| `AUXILIARY_VISION_PROVIDER` | The provider. The default is `openai`, or `custom` when `AUXILIARY_VISION_BASE_URL` is set |
| `AUXILIARY_VISION_MODEL` | The model. A provider with no default model needs it |
| `AUXILIARY_VISION_BASE_URL` | The address of an OpenAI-compatible endpoint |
| `AUXILIARY_VISION_API_KEY` | The key. If it is not set, Hermes uses the provider's own key |

### Kanban specifier

`reformed kanban specify` reads `auxiliary.triage_specifier` from `config.yaml`:

```yaml
auxiliary:
  triage_specifier:
    base_url: "https://openrouter.ai/api/v1"
    model: "google/gemini-3-flash-preview"
    api_key: "your-key"
```

`base_url` and `model` are required. The address must use HTTPS unless it is on your own machine. To keep the key out of `config.yaml`, set `AUXILIARY_TRIAGE_SPECIFIER_API_KEY` instead of `api_key`.

---

## Context Compression

Context compression does not need a model or a provider. Hermes writes the summary itself from the messages that it removes.

---

## Delegation Provider Override

Subagents spawned by `delegate_task` inherit the fallback list. They can also be routed to a different provider:model pair for cost optimization:

```yaml
delegation:
  provider: "openrouter"                      # override provider for all subagents
  model: "google/gemini-3-flash-preview"      # override model
  # base_url: "http://localhost:1234/v1"      # or use a direct endpoint
  # api_key: "local-key"
```

See [Subagent Delegation](/user-guide/features/delegation) for full configuration details.

---

## Cron Job Providers

Cron jobs run with whatever provider is configured at execution time. They do not support a fallback model. To use a different provider for cron jobs, configure `provider` and `model` overrides on the cron job itself:

```python
cronjob(
    action="create",
    schedule="every 2h",
    prompt="Check server status",
    provider="openrouter",
    model="google/gemini-3-flash-preview"
)
```

See [Scheduled Tasks (Cron)](/user-guide/features/cron) for full configuration details.

---

## Summary

| Feature | Fallback Mechanism | Config Location |
|---------|-------------------|----------------|
| Main agent model | Other models on the same provider for a failed request, or another provider at the start of a session | `fallback_providers:` (top-level) |
| Vision | None | `AUXILIARY_VISION_*` variables |
| Kanban specifier | None | `auxiliary.triage_specifier` |
| Delegation | Provider override, plus the main fallback list | `delegation.provider` / `delegation.model` |
| Cron jobs | Per-job provider override only (no automatic fallback) | Per-job `provider` / `model` |
