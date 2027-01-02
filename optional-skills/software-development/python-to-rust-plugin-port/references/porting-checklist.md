# Python to Rust Porting Checklist

Use this checklist for each plugin port. Record evidence in the porting report. Do not mark an item complete without a source path, test result, or explicit limitation.

## 1. Source inventory

- [ ] Source plugin path and manifest are recorded.
- [ ] Registration entry point and lifecycle are recorded with line numbers.
- [ ] Every tool schema and handler is listed.
- [ ] Hooks, CLI commands, context injection, and dashboard routes are listed where present.
- [ ] Environment variables, secrets, and external dependencies are listed.
- [ ] Success, invalid-input, error, and side-effect cases are listed.
- [ ] Behaviour that cannot be represented is reported instead of dropped.

## 2. Interface mapping

| Python behaviour | Rust interface | Evidence or limitation |
| --- | --- | --- |
| Metadata | `Plugin::meta`, `PluginMeta` |  |
| Tool schema | `ToolSchema`, `JsonSchema` |  |
| Tool handler | `ToolHandler::execute` |  |
| Tool registration | `Plugin::register`, `PluginContext::register_tool` |  |
| Hooks | `PluginContext::on` |  |
| CLI command | `PluginContext::register_cli_command` |  |
| Context injection | `ContextEngine`, `PluginContext::inject_message` |  |
| Lifecycle | `Plugin::initialize`, `Plugin::shutdown` |  |

## 3. Implementation and registration

- [ ] The implementation uses the existing crate boundaries and dependencies.
- [ ] The implementation uses Tokio, structured errors, and `tracing`.
- [ ] The plugin is registered with `PluginManager`.
- [ ] Lifecycle initialisation and shutdown are wired.
- [ ] A production caller attaches the manager with `AgentLoop::with_plugins` where required.
- [ ] An install-level check confirms that the plugin is available.
- [ ] If production registration is missing, the report says the port is not yet usable.

## 4. Verification

- [ ] Focused regression tests pass and the test count is recorded.
- [ ] Valid input returns the expected result.
- [ ] Invalid input returns a structured error.
- [ ] Registration exposes the plugin and its tools.
- [ ] Failure and shutdown paths are tested where applicable.
- [ ] The affected crate suite passes.
- [ ] `cargo fmt --all --check` passes.
- [ ] Clippy passes with warnings denied.
- [ ] `bash scripts/check-runtime-placeholders.sh` passes.
- [ ] Crate-layer, Rust-only, and module-size gates pass when runtime code changes.
- [ ] The final report includes commands, totals, and remaining limitations.

## 5. Template check

Run `cargo test --locked -p hermes-agent --test skill_catalog_contracts plugin_template::` from the repository root. Confirm that the registration and invalid-input test runs and passes. Replace the example behaviour before using it for a real port.
