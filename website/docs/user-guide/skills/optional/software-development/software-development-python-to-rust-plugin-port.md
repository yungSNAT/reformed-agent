---
title: "Python To Rust Plugin Port — Port Python plugins to Rust with tested registration"
sidebar_label: "Python To Rust Plugin Port"
description: "Port Python plugins to Rust with tested registration"
toc_max_heading_level: 2
---

{/* This page is auto-generated from the skill's SKILL.md by `cargo run -p hermes-parity-tools -- generate-skill-docs`. Edit the source SKILL.md, not this page. */}

# Python To Rust Plugin Port

Port Python plugins to Rust with tested registration.

## Skill metadata

| Field | Value |
|---|---|
| Source | Optional — install with `reformed skills install yungSNAT/reformed-agent/optional-skills/software-development/python-to-rust-plugin-port` |
| Path | `optional-skills/software-development/python-to-rust-plugin-port` |
| Version | `0.1.0` |
| Author | Brock (Suacett), Hermes Agent |
| License | MIT |
| Platforms | linux |
| Tags | `plugins`, `rust`, `python`, `porting`, `hermes-agent` |
| Related skills | [`systematic-debugging`](/user-guide/skills/bundled/software-development/software-development-systematic-debugging), [`test-driven-development`](/user-guide/skills/bundled/software-development/software-development-test-driven-development) |

## Reference: full SKILL.md

:::info
The following is the complete skill definition that Reformed Agent loads when this skill is triggered. This is what the agent sees as instructions when the skill is active.
:::

Port one Python plugin to a working Rust plugin. Preserve its observable behaviour and verify production registration. Do not treat a Python plugin directory as executable Rust code.

## When to Use

- Port a Python plugin's tools, hooks, CLI commands, context engine, or dashboard routes to Rust.
- Add a specific plugin to an install without adding a Python runtime dependency.
- Replace a Python plugin because the installed runtime must remain Python-free.

Do not use this skill for an MCP server, a skill migration, or a general upstream parity port. Those have different interfaces and verification requirements.

## Prerequisites

- A Reformed Agent source checkout and its Rust toolchain.
- The `terminal`, `read_file`, `search_files`, `write_file`, and `patch` tools.
- No Python runtime dependency in the installed binary.

## How to Run

Load this skill when the user names a Python plugin to port. Use `read_file` and `search_files` to inspect the source plugin and the Rust interfaces. Use `references/porting-checklist.md` to record the behaviour inventory and completion checks.

Start with `references/rust-plugin-template.rs`. It is a compile-checked example of `Plugin`, `ToolHandler`, and `PluginManager` registration. Replace its example behaviour with the ported behaviour.

## Procedure

1. **Inventory the Python behaviour.** Record the manifest, registration function, tool schemas, handlers, hooks, CLI commands, context engine, dashboard routes, environment variables, and external dependencies. Include exact source paths and line numbers. Cover success cases, invalid input, errors, and side effects. Stop and report any behaviour the Rust interfaces cannot represent.

2. **Choose the Rust interfaces.** Use `Plugin`, `PluginMeta`, `PluginContext`, `ToolHandler`, `ToolSchema`, `JsonSchema`, `AgentError`, and `ToolError` from `crates/hermes-agent/src/plugins.rs` and `crates/hermes-core/src/`. Use Tokio, structured errors, and `tracing`. Reuse existing helpers and dependencies. Do not add a crate unless the crate boundary requires it.

3. **Implement and register the plugin.** Create a focused Rust module in the appropriate existing crate. Implement `Plugin` and each required `ToolHandler`. Register tools and hooks through `PluginContext`. Register the plugin with `PluginManager::register(Arc::new(plugin))`, initialise it with `initialize_all`, and attach the manager with `AgentLoop::with_plugins` where the host needs it.

4. **Check production registration.** Find a production caller in the same release. `AgentLoop::with_plugins` alone does not make a plugin available in an install. Implement the missing registration or explicitly report that the port is not yet usable.

5. **Verify behaviour.** Add deterministic tests for every inventoried behaviour. Cover metadata, schemas, valid input, invalid input, errors, hooks, commands, context injection, lifecycle, registration, failure, and shutdown where applicable. Run focused tests first, then the affected crate suite and required quality gates.

6. **Report the result.** Report the source plugin, behaviour mappings, modified files, test commands and totals, and remaining limitations. Do not claim that a plugin is installed or available until production registration and an install-level check have passed.

## Quick Reference

| Python surface | Rust surface |
| --- | --- |
| Plugin metadata | `Plugin::meta` and `PluginMeta` |
| Tool schema | `ToolSchema` and `JsonSchema` |
| Tool handler | `ToolHandler::execute` |
| Plugin registration | `Plugin::register` and `PluginContext::register_tool` |
| Hooks | `PluginContext::on` with `HookType` and `HookResult` |
| CLI command | `PluginContext::register_cli_command` |
| Context injection | `ContextEngine` or `PluginContext::inject_message` |
| Lifecycle | `Plugin::initialize` and `Plugin::shutdown` |

From the repository root, run the example first, then the crate tests and Clippy.

```bash
cargo test --locked -p hermes-agent --test skill_catalog_contracts plugin_template::
cargo test --locked -p hermes-agent
cargo clippy --locked -p hermes-agent --all-targets -- -D warnings
```

Also run `cargo fmt --all --check`, `bash scripts/check-runtime-placeholders.sh`, and the repository's crate-layer, Rust-only, and module-size gates when the change touches runtime code.

## Pitfalls

1. Treating `plugin.yaml` as executable plugin code. It only supplies discovery metadata.
2. Implementing `Plugin` without registering it with a production `PluginManager`.
3. Dropping Python error handling or invalid-input behaviour.
4. Adding a Python runtime dependency to make the port easier.
5. Testing only the Rust module while missing host registration.
6. Claiming parity without a behaviour inventory and deterministic tests.

## Verification

Use `references/porting-checklist.md` as the final checklist. Every item must be checked or have an explicit limitation. The template's registration and invalid-input tests must pass with warnings denied.
