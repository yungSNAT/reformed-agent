# Reformed Agent Development Guide

This repository contains **Reformed Agent**, a pure-Rust implementation of the Hermes Agent CLI, agent loop, tool runtime, gateway, MCP server/client, skills engine, cron scheduler, and native desktop application.

See [`docs/decisions/0002-rust-runtime-no-python.md`](docs/decisions/0002-rust-runtime-no-python.md) for the runtime boundary: the installed runtime has **zero Python or Node.js dependencies**.

## Workspace Layout

- `crates/hermes-core`: shared message, tool-call, budget, and secret-value types.
- `crates/hermes-config`: typed YAML/JSON configuration loader, managed policy, and file-safety helpers.
- `crates/hermes-intelligence`: model metadata, context engine, redaction, routing, and usage/pricing.
- `crates/hermes-skills`: `SKILL.md` parser, `SkillGuard` security scanner, and skill proposals.
- `crates/hermes-tools`: built-in tools, command approval engine, and URL/SSRF safety.
- `crates/hermes-agent`: agent loop, session persistence (SQLite + FTS5), compaction, and subagent orchestration.
- `crates/hermes-gateway` & `crates/hermes-desktop-gateway`: messaging platform adapters and local desktop JSON-RPC/WebSocket gateway.
- `crates/hermes-mcp`: Model Context Protocol client and `mcp serve` server.
- `crates/hermes-cron`: scheduled job runner and lifecycle guards.
- `crates/hermes-cli`, `crates/hermes-cli-ui`, `crates/reformed-desktop`: CLI, terminal UI, and native Rust desktop app.
- `crates/hermes-parity-tools`, `crates/hermes-parity-tests`, `crates/hermes-source-parity-tests`, `crates/hermes-protocol-parity-tests`: parity governance, fixture replay, and architecture checks.

## Engineering Conventions

1. **Pure Rust runtime**: implement all runtime behaviour in Rust crates; never introduce Python or Node.js runtime dependencies into the installed binaries.
2. **Error handling**: reuse crate error types (`AgentError`, `ToolError`, `std::io::Error`) and return structured errors rather than panicking in production paths.
3. **Logging**: use `tracing::{debug, info, warn, error}`; reserve `println!` for intentional CLI user output.
4. **Async runtime**: use **Tokio** consistently across all crates.
5. **Module size & quality gates**:
   - Keep source files focused (`<= 500` NLOC/file and `<= 50` NLOC/function for Codacy A).
   - Hard module-size policy gate: `docs/architecture/rust-module-size-policy.md`, checked by `cargo test -p hermes-source-parity-tests --test rust_module_size_policy -- --nocapture`.
   - Maintain 100% `codecov/patch` coverage on changed executable lines, zero Clippy warnings (`cargo clippy --workspace --all-targets -- -D warnings`), clean `cargo fmt --all --check`, and green mutation testing (`cargo-mutants`).
6. **Workspace hygiene**:
   - Do not add or split workspace crates without a clear boundary reason and root `Cargo.toml` update.
   - Keep top-level dependencies aligned with root `Cargo.toml` pins and `deny.toml`.
   - Keep commits, PRs, and public documentation free of private local paths or internal tracking IDs.

## Verification & Parity Commands

```bash
# Format, lint, and workspace tests
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Parity fixture and governance suites
cargo test -p hermes-parity-tests
cargo test -p hermes-source-parity-tests

# Full repository-local CI contract (Linux, macOS, and Windows with Git Bash + Python 3)
cargo run --locked -q -p hermes-parity-tools -- run-repo-ci
```

## Evaluation Harness

`hermes-eval` writes [`RunRecord`](crates/hermes-eval/src/result.rs) results to JSON via [`JsonReporter`](crates/hermes-eval/src/reporter.rs). To run real agent rollouts with `hermes_agent::AgentLoop`, build with the `agent-loop` feature:

```bash
cargo build -p hermes-eval --features agent-loop
```
