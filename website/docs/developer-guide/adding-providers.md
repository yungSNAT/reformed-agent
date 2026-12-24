---
sidebar_position: 5
title: "Adding Providers"
description: "How to add a new built-in inference provider to Hermes Agent: ids, credentials, setup, adapters, tests and docs"
---

# Adding Providers

Hermes can already talk to any OpenAI-compatible endpoint through `config.yaml`. See [Custom Model Providers](./model-provider-plugin.md). Do not add a built-in provider unless you want first-class support for that service:

- its own API key variable or sign-in
- a curated model catalogue
- an entry in `hermes setup`
- short names that users can type
- a request format that is not OpenAI chat completions

## The mental model

A built-in provider has to line up across a few layers:

1. `crates/hermes-core/src/providers.rs` knows its id, its aliases and its key variables.
2. `crates/hermes-agent/src/provider_profiles.rs` knows its address and its request rules.
3. `crates/hermes-provider-runtime/src/lib.rs` builds the client that sends requests.
4. `crates/hermes-cli/src/main/setup_flow.rs` lets the user choose it.
5. `crates/hermes-agent/src/auxiliary_builder.rs` lets side tasks use it.

## Choose the implementation path first

### Path A: OpenAI-compatible provider

Use this when the service accepts standard chat completions requests. `GenericProvider` sends them, so you add data and no new client.

### Path B: Native provider

Use this when the service has its own request format. Anthropic, Bedrock and OpenAI Codex work this way. You also write a type that implements `LlmProvider`.

## File checklist

### Required for every built-in provider

| File | What to add |
|------|-------------|
| `crates/hermes-core/src/providers.rs` | The id in `KNOWN_PROVIDERS`, aliases in `PROVIDER_ALIASES` and key variables in `provider_api_key_env_vars` |
| `crates/hermes-core/src/subprocess_env.rs` | The key variable, so shell commands that the agent runs do not receive it |
| `crates/hermes-agent/src/provider_profiles.rs` | The address constant, `provider_default_base_url` and `provider_base_url_from_env` |
| `crates/hermes-agent/src/auxiliary_builder.rs` | The default address, key and label for side tasks |
| `crates/hermes-cli/src/main/auth_providers.rs` | The provider in the `hermes auth` tables |
| `crates/hermes-cli/src/main/setup_flow.rs` | A setup option, its display name, its key variables and its address |
| `crates/hermes-cli/src/model_switch.rs` | The description in the model picker |
| `crates/hermes-cli/src/model_switch/curated_models.rs` | The curated model list |
| `crates/hermes-config/src/loader/env_bridges.rs` | The key variable, so it fills the provider's config |

### Additional for native providers

| File | What to add |
|------|-------------|
| `crates/hermes-agent/src/provider/` | The new client |
| `crates/hermes-provider-runtime/src/lib.rs` | A branch in `build_provider_with_managed_policy` |
| `crates/hermes-agent/src/agent_loop/methods_runtime_provider_dispatch.rs` | A branch for model changes during a run |

## Step 1: Pick one canonical provider id

Use one id everywhere, in lowercase with hyphens. Add it to `KNOWN_PROVIDERS`. Put other spellings in `PROVIDER_ALIASES`, so `canonical_provider_id` turns them into the id.

If the provider supports sign-in, also add it to `OAUTH_CAPABLE_PROVIDERS`.

## Step 2: Add the key and the address

In `provider_api_key_env_vars`, return the key variables in the order that Hermes should try them.

In `provider_profiles.rs`:

- `provider_default_base_url` returns the address that Hermes uses when the user sets none
- `provider_base_url_from_env` names the variable that can replace it

Never leave a new provider without a default address, unless users must set their own.

## Step 3: Add request rules, if any

`provider_profiles.rs` also has the small differences between services, such as `default_max_tokens`, `omit_temperature` and `supports_vision`. Change them only when the service needs it. Do not send one service's extra fields to another.

## Step 4: Add the setup entry and the models

In `setup_flow.rs`, add a `SetupModelOption` with the provider, a default model and a label. Then add the provider to `setup_provider_display`, `setup_provider_env_keys` and `setup_provider_default_base_url`.

Add the curated models in `curated_models.rs`. If the service lists its models at `/models`, check `live_catalog.rs` too.

## Step 5: Keep auxiliary calls working

One-shot side tasks, such as a draft commit message, have their own table in `auxiliary_builder.rs`. If the provider is missing there, chat works but side tasks fail or use another provider.

Add context window sizes to `crates/hermes-intelligence/src/model_metadata.rs` when the general patterns give the wrong size.

## Step 6: Native providers only

Write a type in `crates/hermes-agent/src/provider/` that implements `LlmProvider`. It turns Hermes messages and tools into the service's format, and turns replies back. Support both plain and streamed replies.

Then add the branch in both builders. `build_provider_with_managed_policy` makes the first client. `methods_runtime_provider_dispatch.rs` makes the client when the model changes during a run. If only one has the branch, a model change sends the wrong format.

## Step 7: Tests

Add tests beside the code for:

- the id, each alias and the order of the key variables
- the default address and the variable that replaces it
- the setup option
- the request format, for a native provider

Run the tests of the crates that you changed:

```bash
cargo test -p hermes-core -p hermes-agent -p hermes-provider-runtime
```

## Step 8: Live verification

Set the key, choose the model and send a message:

```bash
reformed model your-provider:your-model
reformed chat
```

Try a tool call and a streamed reply too.

## Step 9: Update user-facing docs

- `website/docs/integrations/providers.md`
- `website/docs/reference/environment-variables.md`
- `website/docs/user-guide/features/fallback-providers.md`

## Common pitfalls

### 1. Adding the id but not the address

A provider with a key but no address does not reach its own service. Test the default address.

### 2. Forgetting auxiliary paths

Chat and side tasks use different tables. Test both.

### 3. Changing one builder only

Native providers need a branch in the first builder and in the one for model changes.

### 4. Adding the key but not hiding it from commands

Add each new key variable to `subprocess_env.rs`.

## Good search targets while implementing

Search for a provider that exists, such as `together`, to find every place:

```bash
grep -rln '"together"' crates --include="*.rs"
```

## Related docs

- [Provider Runtime Resolution](./provider-runtime.md)
- [Architecture](./architecture.md)
- [Contributing](./contributing.md)
