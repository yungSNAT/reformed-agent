---
sidebar_position: 9
---

# Adding a Platform Adapter

This guide covers adding a new messaging platform to the Hermes gateway. A platform adapter connects Hermes to an external messaging service (Telegram, Discord, IRC and so on) so users can interact with the agent through that service.

:::tip
Adapters are Rust code in this repository. The IRC adapter is a good model: it is small and it touches every place that a new adapter needs.
:::

## Architecture Overview

```
User ↔ Messaging Platform ↔ Platform Adapter ↔ Gateway ↔ AIAgent
```

Every adapter implements the `PlatformAdapter` trait in `crates/hermes-core/src/traits.rs`. These methods have no default, so each adapter must have them:

| Method | Purpose |
|--------|---------|
| `start()` | Connect and start listening for messages |
| `stop()` | Disconnect and release resources |
| `send_message()` | Send text to a chat |
| `edit_message()` | Change a message that was sent |
| `send_file()` | Send a file with an optional caption |
| `is_running()` | Say whether the adapter is connected |
| `platform_name()` | Return the platform's name, such as `irc` |

The other methods have defaults. Replace them when the platform supports the feature: threads, status updates, images, message deletion, reactions and splitting long messages (`splits_long_messages()`).

Incoming messages go the other way. The adapter sends an `IncomingMessage` (platform, chat ID, user ID, text, message ID, thread ID and whether it is a direct message) through a channel, and the gateway reads it.

## Step-by-Step Checklist

The examples use a made-up platform called `newplat`.

### 1. Adapter File

Create `crates/hermes-gateway/src/platforms/newplat.rs` with 2 types:

- `NewPlatConfig`, with a `from_platform_config` function that reads the platform's section of `config.yaml`
- `NewPlatAdapter`, which implements `PlatformAdapter`

Read each setting from its environment variable first, then from the config:

```rust
impl NewPlatConfig {
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        let token = std::env::var("NEWPLAT_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| platform.token.clone())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        Self { token }
    }
}
```

`PlatformConfig` already has the shared fields: `enabled`, `token`, `webhook_url`, `require_mention`, `unauthorized_dm_behavior`, `group_sessions_per_user`, `typing_indicator`, `home_channel`, `allowed_users` and `admin_users`. Any other key under `platforms.newplat` is in the `extra` field, so a user writes it beside the shared ones.

`BasePlatformAdapter` in `crates/hermes-gateway/src/adapter.rs` holds what most adapters share: the token check, proxy settings, HTTP clients and the running state.

### 2. Cargo Features

Each adapter has its own feature, so a build can leave it out:

- `crates/hermes-gateway/Cargo.toml`: add `newplat = []`
- `crates/hermes-cli/Cargo.toml`: add `gateway-newplat = ["hermes-gateway/newplat"]`, and add `gateway-newplat` to `gateway-adapters-all`

Declare the module behind the feature in `crates/hermes-gateway/src/platforms/mod.rs`:

```rust
#[cfg(feature = "newplat")]
pub mod newplat;
```

Add the same feature check where `crates/hermes-gateway/src/lib.rs` exports the platform.

### 3. Gateway Registration

In `crates/hermes-cli/src/main/gateway_adapters.rs`:

- Add a `register_newplat_adapter` function. It creates the message channel, gives the sender to the adapter, calls `gateway.register_adapter("newplat", adapter)` and starts `run_gateway_incoming_loop`.
- Call it from `register_gateway_adapters` when the platform is in the config and enabled.

Import the types in `crates/hermes-cli/src/main.rs`. Add `gateway-newplat` to the feature lists in `main.rs`, `gateway_adapters.rs` and `gateway_adapters_helpers.rs` beside the other adapters that use the same helpers.

### 4. Access Control

In `crates/hermes-cli/src/main/gateway_access.rs`:

- Add the platform to `missing_gateway_adapter_feature`, so a build without the feature names the one that is missing.
- If users can set the allowed users in the environment, add an entry to `PLATFORM_GATEWAY_AUTH_ENVS` with `NEWPLAT_ALLOWED_USERS` and `NEWPLAT_ALLOW_ALL_USERS`.

### 5. Secrets

Add each secret, such as `NEWPLAT_TOKEN`, to `SUBPROCESS_ALWAYS_STRIP_KEYS` in `crates/hermes-core/src/subprocess_env.rs`. Shell commands that the agent runs then do not receive it.

### 6. Optional: Platform Hints

To tell the model how to write for the platform, add it to `platform_hint_text` in `crates/hermes-agent/src/agent_loop/methods_hooks_memory_context.rs`. A platform with no entry gets no hint.

### 7. Tests

- Test the adapter beside its code, as the IRC adapter does in `platforms/irc/`.
- Add the platform to `crates/hermes-cli/src/main/tests/gateway_registration_contract.rs`, which checks that a configured adapter is registered.

### 8. Documentation

| File | What to add |
|------|-------------|
| `website/docs/user-guide/messaging/newplat.md` | Full platform setup page |
| `website/docs/user-guide/messaging/index.md` | Platform comparison table and links |
| `website/docs/reference/environment-variables.md` | All `NEWPLAT_*` variables |
| `website/sidebars.ts` | Sidebar entry for the docs page |

## Configuration

Users turn the platform on in `config.yaml`:

```yaml
platforms:
  newplat:
    enabled: true
    allowed_users: ["alice"]
    home_channel: "general"
    server: "chat.example.com"
```

The token goes in `~/.reformed-agent/.env`:

```
NEWPLAT_TOKEN=your-token
```

## Parity Audit

Before you mark the work as complete, compare it with an adapter that exists:

```bash
# Every Rust and Cargo file that names the reference platform
grep -rlE "irc|Irc" crates --include="*.rs" --include="Cargo.toml" | sort

# The same for the new platform
grep -rlE "newplat|NewPlat" crates --include="*.rs" --include="Cargo.toml" | sort
```

Any file in the first list but not the second is a possible gap.

## Reference Implementations

These files are in `crates/hermes-gateway/src/platforms/`:

| Adapter | Pattern | Good reference for |
|---------|---------|--------------------|
| `irc.rs` | Socket connection | A small, complete adapter |
| `ntfy.rs` | HTTP stream | Reconnecting and skipping the agent's own replies |
| `wecom_callback.rs` | Callback/webhook | Receiving messages over HTTP |
| `telegram.rs` | Bot API | Full-featured adapter with groups and threads |
