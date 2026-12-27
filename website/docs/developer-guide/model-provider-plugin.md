---
sidebar_position: 10
title: "Custom Model Providers"
description: "How to connect Hermes Agent to another model provider from config.yaml, with no code"
---

# Connecting a Custom Model Provider

You can connect Hermes to any OpenAI-compatible service from `~/.reformed-agent/config.yaml`. You do not need a plugin or a code change.

To ship a provider with Hermes itself, with its own setup entry and model list, read [Adding Providers](/developer-guide/adding-providers).

## Minimal example: a simple API-key provider

Name the provider under `providers:` and choose it under `model:`:

```yaml
# ~/.reformed-agent/config.yaml
providers:
  acme-inference:
    base_url: https://api.acme.example.com/v1
    api_key_env: ACME_API_KEY
    models:
      - acme-large-v3
      - acme-medium-v3

model:
  provider: acme-inference
  default: acme-large-v3
```

Put the key in `~/.reformed-agent/.env`:

```
ACME_API_KEY=your-key
```

Hermes adds `/chat/completions` to `base_url` and sends the key as a bearer token.

To change model during a chat, give the provider's name and the model:

```
/model acme-inference:acme-medium-v3
```

## Provider fields

| Field | Purpose |
|-------|---------|
| `base_url` | The service's address, up to and including `/v1` |
| `api_key_env` | The name of the environment variable that holds the key |
| `api_key` | The key itself. Prefer `api_key_env` |
| `model` | A model that belongs to this provider |
| `models` | Models to list for this provider |
| `discover_models` | Whether to ask the service for its models (default `true`) |
| `max_tokens` | The most tokens that one reply may use |
| `extra_body` | Extra fields for the request body |
| `request_timeout_seconds` | A limit on the whole request (default: no limit) |

## Where the key comes from

For a provider that you name yourself, Hermes uses the first key that it finds:

1. `api_key` in the provider's section
2. The variable that `api_key_env` names

A built-in provider can also use its own variables and, if it supports one, a stored sign-in. For many of them, such as `anthropic`, `openai` and `openrouter`, the provider's own variable comes first. Unset it to use the key that `api_key_env` names.

A server addressed by `localhost` or a literal private, loopback or link-local IP address needs no key. Private DNS hostnames and public addresses are not recognised as keyless, so if a credentialed fallback is configured, startup can select that fallback instead.

## Change a built-in provider

Use the built-in provider's name to change only the fields that you need. For example, to send DeepSeek requests through a proxy:

```yaml
providers:
  deepseek:
    base_url: https://proxy.example.com/v1
    api_key_env: MY_API_KEY
```

`openrouter` always uses its own address. For an OpenRouter proxy, name a provider of your own, as in the first example.

## The `custom_providers` list

Hermes also reads a list form. Each entry needs a `name`:

```yaml
custom_providers:
  - name: acme-inference
    base_url: https://api.acme.example.com/v1
    api_key_env: ACME_API_KEY
```

The list form takes the same fields, except `request_timeout_seconds`.

## Related pages

- [Adding Providers](/developer-guide/adding-providers): add a built-in provider to the repository
- [Provider Runtime Resolution](/developer-guide/provider-runtime): how Hermes chooses the provider, address and key
- [AI Providers](/integrations/providers): the built-in providers
