---
sidebar_position: 16
title: "Google Gemini"
description: "Use Reformed Agent with Google Gemini via Google AI Studio's OpenAI-compatible endpoint, API-key setup, Vertex AI, OAuth, streaming and quota guidance"
---

# Google Gemini

Reformed Agent supports Google Gemini through Google AI Studio's OpenAI-compatible API (`https://generativelanguage.googleapis.com/v1beta/openai`), matching Google's [OpenAI compatibility guide](https://aistudio.google.com/docs/openai). Tool calling, streaming and multimodal inputs run through that endpoint using your Google AI Studio API key.

For Google Cloud workloads using service-account keys or Application Default Credentials (ADC), use the `vertex` provider (`google/gemini-helium` or `google/gemini-4-neon`). A separate **Google Gemini (OAuth)** provider (`google-gemini-cli`) is also available for Cloud Code Assist OAuth. Use the API-key provider (`gemini`) for the lowest-risk official AI Studio path.

## Prerequisites

- Create a Google AI Studio API key at [aistudio.google.com/apikey](https://aistudio.google.com/apikey).
- Attach a billing-enabled Google Cloud project for agent sessions. Gemini's free tier is small for multi-step runs because the agent may make several model calls per user turn.
- Install the Rust CLI; no extra Python package is required.

:::tip API key path
Set `GOOGLE_API_KEY` or `GEMINI_API_KEY`. The CLI checks both names for the `gemini` provider.
:::

## Quick Start

```bash
# Add your Gemini API key
echo "GOOGLE_API_KEY=..." >> ~/.hermes/.env

# Select Gemini as your provider
hermes model
# -> Choose "More providers..." -> "Google AI Studio"
# -> Select a Gemini model (default: gemini-4-neon)

# Start chatting
hermes chat
```

If you prefer direct config editing, set the OpenAI-compatible Gemini endpoint and a supported model:

```yaml
model:
  default: gemini-4-neon
  provider: gemini
  base_url: https://generativelanguage.googleapis.com/v1beta/openai
```

## Configuration

After running `hermes setup` or `hermes model` for Google AI Studio, your `~/.hermes/config.yaml` will contain:

```yaml
model:
  default: gemini-4-neon
  provider: gemini
  base_url: https://generativelanguage.googleapis.com/v1beta/openai
```

And in `~/.hermes/.env`:

```bash
GOOGLE_API_KEY=...
```

### OpenAI-Compatible Endpoint

The default AI Studio endpoint is:

```text
https://generativelanguage.googleapis.com/v1beta/openai
```

The runtime sends OpenAI-shaped chat completion requests, tool schemas and streaming calls to this endpoint. If an existing config sets `base_url` or `GEMINI_BASE_URL` to the base Gemini URL (`https://generativelanguage.googleapis.com/v1beta`), the runtime appends `/openai` automatically so existing configurations continue to work. Keep `/v1beta/openai` in new configurations and examples; do not strip `/openai`.

```bash
GEMINI_BASE_URL=https://generativelanguage.googleapis.com/v1beta/openai
```

:::note Gemini thought signatures
When Gemini attaches a `thoughtSignature` to function-call parts, the runtime preserves and replays it on the following tool turn so multi-step tool loops validate cleanly.
:::

### Vertex AI Provider

For Google Cloud billing with OAuth2 service accounts or ADC instead of a static API key, choose `vertex` in `hermes setup`. Vertex AI uses `google/`-prefixed model IDs on Vertex's OpenAI-compatible endpoint, defaulting to `vertex:google/gemini-helium` for new setups (with `google/gemini-4-neon` also available in the curated picker).

### OAuth Provider

The CLI also includes a `google-gemini-cli` provider:

```bash
hermes model
# -> Choose "Google Gemini (OAuth)"
```

This uses browser PKCE login and the Cloud Code Assist backend. Because Google may treat use of the Gemini CLI OAuth client from third-party software as a policy violation, the CLI displays a warning before login. Cloud Code Assist model availability is separate from AI Studio API-key availability. For production or lowest-risk usage, prefer the API-key provider (`gemini`) or `vertex`.

## Available Models

The `hermes model` picker lists supported Gemini models in the curated registry. Common choices include:

| Model | AI Studio ID (`gemini`) | Vertex AI ID (`vertex`) | Notes |
|-------|-------------------------|-------------------------|-------|
| Gemini 4 Neon | `gemini-4-neon` | `google/gemini-4-neon` | Default for new AI Studio setup; frontier coding and reasoning |
| Gemini Helium | `gemini-helium` | `google/gemini-helium` | Default for new Vertex AI setup; fast, high-throughput tasks |
| Gemini 3.8 Flash | `gemini-3.8-flash` | `google/gemini-3.8-flash` | Flash model for long coding and agent tasks |
| Gemini 3.5 Flash-Lite | `gemini-3.5-flash-lite` | `google/gemini-3.5-flash-lite` | Lightweight, low-cost option |

Model availability changes over time. If a model is unavailable for your key or region, run `hermes model` and select another supported entry. Existing saved configurations are preserved unless you overwrite them. On AI Studio, Google routes `gemini-3.5-flash` to `gemini-3.6-flash`.

:::info Model IDs
Use unprefixed Gemini model IDs such as `gemini-4-neon` or `gemini-helium` when `provider: gemini`. Use `google/`-prefixed IDs such as `google/gemini-helium` or `google/gemini-4-neon` for `provider: vertex` and OpenRouter.
:::

### Latest Aliases

Google publishes moving aliases for the Pro and Flash Gemini families. `gemini-pro-latest` and `gemini-flash-latest` advance automatically without config changes.

| Alias | Tracks | Notes |
|-------|--------|-------|
| `gemini-pro-latest` | Current Gemini Pro alias | Moves as Google updates its Pro default |
| `gemini-flash-latest` | Current Gemini Flash alias | Moves as Google updates its Flash default |

```yaml
model:
  default: gemini-pro-latest
  provider: gemini
  base_url: https://generativelanguage.googleapis.com/v1beta/openai
```

If you need reproducible model pins, use explicit IDs such as `gemini-4-neon` or `gemini-helium`.

### Gemma via the Gemini API

Google also exposes Gemma models through the Gemini API. The CLI recognises these as Google models, whilst hiding low-throughput Gemma entries from the default picker so new users do not accidentally select an evaluation-tier model for long agent runs.

Useful evaluation IDs include:

| Model | ID | Notes |
|-------|----|-------|
| Gemma 4 31B IT | `gemma-4-31b-it` | Larger Gemma model for compatibility and quality evaluation |
| Gemma 4 26B A4B IT | `gemma-4-26b-a4b-it` | Smaller active-parameter variant when available |

Google's Gemma API free-tier caps are low compared with paid Gemini models. Move to a paid Gemini model such as `gemini-4-neon` or `gemini-helium`, a self-hosted server or another provider for sustained sessions.

To use a Gemma model directly:

```yaml
model:
  default: gemma-4-31b-it
  provider: gemini
  base_url: https://generativelanguage.googleapis.com/v1beta/openai
```

## Switching Models Mid-Session

Use `/model` during a conversation:

```text
/model gemini-4-neon
/model gemini-helium
/model gemini-3.8-flash
/model gemini-pro-latest
/model gemini-flash-latest
/model gemma-4-31b-it
```

If you have not configured Gemini yet, exit the session and run `hermes model` or `hermes setup` first. `/model` switches amongst already-configured providers and models; it does not collect new API keys.

## Diagnostics

```bash
hermes doctor
```

The doctor checks:

- Whether `GOOGLE_API_KEY` or `GEMINI_API_KEY` is set
- Whether Gemini OAuth credentials exist for `google-gemini-cli`
- Whether configured provider credentials resolve cleanly

For OAuth quota usage, run this inside a session:

```text
/gquota
```

`/gquota` applies to the `google-gemini-cli` OAuth provider, not the AI Studio API-key provider.

## Gateway (Messaging Platforms)

Gemini works with all gateway platforms (Telegram, Discord, Slack, WhatsApp, LINE, Feishu and others). Configure Gemini as your provider, then start the gateway normally:

```bash
hermes gateway setup
hermes gateway start
```

The gateway reads `config.yaml` and uses the same Gemini provider configuration.

## Troubleshooting

### Missing API key

Add one of these to `~/.hermes/.env`:

```bash
GOOGLE_API_KEY=...
# or
GEMINI_API_KEY=...
```

Then run `hermes model` again.

### Free-tier quota limits

Free-tier quotas can be exhausted after a few agent turns because tool use, retries, compression and auxiliary tasks make multiple model calls.

Enable billing on the Google Cloud project attached to your key, regenerate the key if needed, then run:

```bash
hermes model
```

### '404 model not found'

The selected model is unavailable for your account, region or key, or has been retired. Run `hermes model` and select a current model such as `gemini-4-neon` or `gemini-helium`.

### Gemma model is not shown in `hermes model`

Low-throughput Gemma models are hidden from the default picker. Set the model ID directly in `~/.hermes/config.yaml` when evaluating one.

### '429 quota exceeded' on Gemma

Gemma models on the Gemini API have low free-tier caps. Use them for evaluation, then switch to a paid Gemini model or another provider for sustained sessions.

### Custom `GEMINI_BASE_URL` endpoint

For Google AI Studio, keep the OpenAI-compatible base URL:

```bash
GEMINI_BASE_URL=https://generativelanguage.googleapis.com/v1beta/openai
```

If you leave `GEMINI_BASE_URL` unset, the CLI uses that URL automatically. If an older config points to `https://generativelanguage.googleapis.com/v1beta`, the runtime normalises it to `/v1beta/openai`.

### OAuth login warning

The `google-gemini-cli` provider uses a Gemini CLI / Cloud Code Assist OAuth flow. The CLI warns before starting it because it is separate from the official AI Studio API-key path. Use `provider: gemini` with `GOOGLE_API_KEY` or `provider: vertex` with OAuth2/ADC for official Google API access.

### Tool calling fails with schema errors

Upgrade the CLI and rerun `hermes model`. The runtime sanitises tool schemas for Gemini's stricter parameter rules; older builds or custom endpoints may not.

## Related

- [AI Providers](/integrations/providers)
- [Configuration](/user-guide/configuration)
- [Fallback Providers](/user-guide/features/fallback-providers)
- [AWS Bedrock](/guides/aws-bedrock)
