---
sidebar_position: 15
title: "Azure AI Foundry"
description: "Use Hermes Agent with Azure AI Foundry: OpenAI-style endpoints and Claude deployments"
---

# Azure AI Foundry

Hermes Agent works with Azure AI Foundry and Azure OpenAI. A single Azure resource can host models with two different wire formats, and each has its own provider name in Hermes:

| Wire format | Endpoint | Hermes provider |
|-------------|----------|-----------------|
| **OpenAI-style**: `POST /chat/completions` | `https://<resource>.openai.azure.com/openai/v1` | `azure-foundry` |
| **Anthropic-style**: `POST /v1/messages` (Claude deployments) | `https://<resource>.services.ai.azure.com/anthropic` | `anthropic` |

## Prerequisites

- An Azure AI Foundry or Azure OpenAI resource with at least one deployment
- An API key for that resource (available in the Azure Portal under 'Keys and Endpoint')
- The deployment's endpoint URL

You write the endpoint, the key's variable name and the deployment name in `~/.reformed-agent/config.yaml` yourself. `hermes setup` has no Azure entry.

## OpenAI-style endpoints (GPT, Llama, etc.)

Put the key in `~/.reformed-agent/.env`:

```
AZURE_FOUNDRY_API_KEY=<your-azure-key>
```

Then name that variable in `~/.reformed-agent/config.yaml`:

```yaml
model:
  provider: azure-foundry
  base_url: https://my-resource.openai.azure.com/openai/v1
  api_key_env: AZURE_FOUNDRY_API_KEY
  default: gpt-5.4-mini              # your deployment name
```

Important behaviour:

- **Both `base_url` and `api_key_env` are required.** Hermes has no default endpoint and no default key variable for `azure-foundry`. The variable can have any name, as long as `api_key_env` names it.
- **Requests always use chat completions.** Hermes adds `/chat/completions` to `base_url` and sends the key as a bearer token. `api_mode` does not change this for `azure-foundry`, so choose a deployment that accepts chat completions.
- **Do not put a query string in `base_url`.** Hermes adds the path to the end of the URL as it is written, so a URL that ends in `?api-version=...` becomes malformed. Use the `/openai/v1` endpoint.

## Anthropic-style endpoints (Claude via Azure Foundry)

For Claude deployments, use `provider: anthropic` with the Azure base URL:

```yaml
model:
  provider: anthropic
  base_url: https://my-resource.services.ai.azure.com/anthropic
  api_key_env: AZURE_FOUNDRY_API_KEY
  default: claude-sonnet-4-6         # your deployment name
```

Important behaviour:

- **The path is added for you.** Hermes adds `/v1/messages` to the base URL, or `/messages` when the base URL already ends in `/v1`.
- **`api-version` is added for you.** Hermes adds `api-version=2025-04-15` to the request when the base URL has no `api-version`.
- **The key is sent as a bearer token** on Azure endpoints, not in the `x-api-key` header.
- **Leave `ANTHROPIC_API_KEY` unset for this setup.** Hermes uses it before the variable that `api_key_env` names.

## Deployment names

Type the deployment name in `default`. Azure does not let an API key list your *deployed* models. To list them, use `az cognitiveservices account deployment list`, which needs an Azure sign-in.

For a Claude deployment, `hermes chat -q` accepts only the model names in Hermes's own Anthropic list. It replaces any other name with one from the list and prints a line that starts with `[Model remediation`. Give the deployment the model's own name, such as `claude-sonnet-4-6`, to avoid this. `azure-foundry` keeps the name that you set.

## Troubleshooting

**Hermes says that no key is configured.**
Check that `api_key_env` is under `model:`, that it is spelt this way and that the variable it names is set in `~/.reformed-agent/.env`.

**400 or 404 from an OpenAI-style deployment.**
Check that `base_url` ends in `/openai/v1` with no query string, that `default` is the deployment name and that the deployment accepts chat completions.

**A Claude deployment fails under `azure-foundry`.**
`azure-foundry` never uses the Anthropic format. Change `provider` to `anthropic`, as shown above.

## Related

- [Environment variables](/reference/environment-variables)
- [Configuration](/user-guide/configuration)
- [AWS Bedrock](/guides/aws-bedrock): the other major cloud provider integration
