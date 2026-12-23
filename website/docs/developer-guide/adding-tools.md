---
sidebar_position: 2
title: "Adding Tools"
description: "How to add a new tool to Hermes Agent: schemas, handlers, registration and toolsets"
---

# Adding Tools

Before writing a tool, ask yourself: **should this be a [skill](creating-skills.md) instead?**

:::warning Built-in Core Tools Only
This page is for adding a **built-in Hermes tool** to the repository itself.
If you want a personal or project-local tool without modifying Hermes core,
connect an [MCP server](/user-guide/features/mcp) instead.
:::

Make it a **Skill** when the capability can be expressed as instructions + shell commands + existing tools (arXiv search, git workflows, Docker management, PDF processing).

Make it a **Tool** when it requires end-to-end integration with API keys, custom processing logic, binary data handling or streaming (browser automation, TTS, vision analysis).

## Overview

Adding a tool touches **4 files** in `crates/hermes-tools/src`:

1. **`tools/your_tool.rs`**: the handler and its schema
2. **`tools/mod.rs`**: a `pub mod your_tool;` line
3. **`register_builtins.rs`**: the registration call
4. **`toolset.rs`**: the tool name in a toolset

## Step 1: Create the Built-in Tool File

A tool is a type that implements `ToolHandler`:

```rust
// crates/hermes-tools/src/tools/weather.rs
//! Weather tool: look up the current weather for a location.

use async_trait::async_trait;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use indexmap::IndexMap;
use serde_json::{json, Value};

pub fn weather_api_key() -> Option<String> {
    std::env::var("WEATHER_API_KEY")
        .ok()
        .filter(|key| !key.trim().is_empty())
}

pub struct WeatherHandler;

#[async_trait]
impl ToolHandler for WeatherHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let location = params
            .get("location")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidParams("Missing 'location'".into()))?;
        let _key = weather_api_key()
            .ok_or_else(|| ToolError::ExecutionFailed("WEATHER_API_KEY is not set".into()))?;
        // ... call the weather API ...
        Ok(json!({ "location": location, "temp": 22 }).to_string())
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "location".into(),
            json!({
                "type": "string",
                "description": "City name or coordinates (e.g. 'London' or '51.5,-0.1')"
            }),
        );
        tool_schema(
            "weather",
            "Get current weather for a location.",
            JsonSchema::object(props, vec!["location".into()]),
        )
    }
}
```

### Key Rules

:::danger Important
- `execute` returns a `String`. Return a JSON string when the result has more than one field
- Return a problem as a `ToolError`. Do not panic
- `params` holds the model's tool call arguments, so check each one
- The tool's name and description come from `schema()`
:::

## Step 2: Register the Tool

Add a call in `register_builtin_tools_with_data_dir` in `register_builtins.rs`. Use `reg` for a tool that is always available. Use `reg_with_check` when the tool needs something, such as an API key:

```rust
reg_with_check(
    registry,
    "weather",
    Arc::new(crate::tools::weather::WeatherHandler),
    "🌤️",
    vec!["WEATHER_API_KEY".into()],
    Arc::new(|| crate::tools::weather::weather_api_key().is_some()),
);
```

The arguments are the registry, the toolset, the handler, an emoji, the environment variables that the tool needs and the check. When the check returns `false`, the model does not see the tool.

## Step 3: Add the Tool to a Toolset

In `toolset.rs`, add a constant and register it beside the other built-in toolsets:

```rust
/// Weather lookup tools.
pub const TOOLSET_WEATHER: &[&str] = &["weather"];
```

Then add `"weather"` to the list of the `hermes-cli` toolset in the same file. The model sees only the toolsets in that list, or the ones that a user names under `platform_toolsets` in `config.yaml`. The other platforms have lists of their own there, such as `hermes-api-server`.

To put the tool in a toolset that exists, add its name to that toolset's constant instead.

## API Keys

A tool reads its key from the environment, so a user sets it in `~/.reformed-agent/.env`:

```
WEATHER_API_KEY=your-key
```

Add the variable to `website/docs/reference/environment-variables.md`. Also add it to the lists in `crates/hermes-core/src/subprocess_env.rs`, so that shell commands which the agent runs do not receive the key.

## Checklist

- [ ] The handler is in `tools/` and `tools/mod.rs` names it
- [ ] The tool is registered in `register_builtins.rs`, with a check if it needs a key
- [ ] The name is in a toolset in `toolset.rs`, and the toolset is in the list of each platform that needs it
- [ ] Bad arguments and failures return a `ToolError`
- [ ] New keys are in `subprocess_env.rs` and in the environment variable reference
- [ ] The tool has tests
