# How a turn runs

A turn is one user prompt and the agent's answer. This page follows it from intake to storage and names the file that owns each step. Paths are relative to the repository root.

1. **Intake.** The command line parses its arguments in [`crates/hermes-cli/src/cli.rs`](../../crates/hermes-cli/src/cli.rs) and dispatches from [`main.rs`](../../crates/hermes-cli/src/main.rs); the interactive screen is [`tui.rs`](../../crates/hermes-cli/src/tui.rs). A chat platform message arrives at the gateway instead: [`crates/hermes-gateway/src/gateway.rs`](../../crates/hermes-gateway/src/gateway.rs) receives it from a platform adapter, checks direct-message authorisation, invokes the agent loop and sends the reply back through the adapter.

2. **Session.** The gateway finds or creates the session with the manager in [`crates/hermes-gateway/src/session.rs`](../../crates/hermes-gateway/src/session.rs). Where sessions live and who owns them is in [`docs/session-lifecycle.md`](../session-lifecycle.md).

3. **The loop.** [`crates/hermes-agent/src/agent_loop.rs`](../../crates/hermes-agent/src/agent_loop.rs) sends the messages and tool schemas to the model, runs any tool calls it returns, appends the results and repeats until the model finishes or the turn budget runs out. The run methods are in [`agent_loop/methods_run.rs`](../../crates/hermes-agent/src/agent_loop/methods_run.rs).

4. **Provider call.** The loop calls a model through the provider implementations in [`crates/hermes-agent/src/provider.rs`](../../crates/hermes-agent/src/provider.rs). Local and self-hosted endpoints are described in [`docs/local-backends.md`](../local-backends.md).

5. **Approval.** A terminal command is checked against dangerous patterns in [`crates/hermes-tools/src/approval.rs`](../../crates/hermes-tools/src/approval.rs). In a chat, a command that needs confirmation is refused and kept as a pending request until the same user sends `/approve`; see [`gateway_approval.rs`](../../crates/hermes-tools/src/gateway_approval.rs).

6. **Tool guard.** When the profile sets `security.tool_guard`, every local `terminal` command, `write_file` and `patch` asks that program first and runs only on a clean allow. The check is [`crates/hermes-config/src/tool_guard.rs`](../../crates/hermes-config/src/tool_guard.rs); the user guide is [`website/docs/user-guide/security.md`](../../website/docs/user-guide/security.md).

7. **Tool execution.** [`run_core/tool_step.rs`](../../crates/hermes-agent/src/agent_loop/run_core/tool_step.rs) passes a batch to `execute_tool_calls` in [`methods_tools_background.rs`](../../crates/hermes-agent/src/agent_loop/methods_tools_background.rs). It waits for orchestrated `delegate_task` calls one at a time, then runs ordinary calls through the [registry](../../crates/hermes-tools/src/registry.rs) in parallel up to the concurrency limit. The batch functions in [`dispatch.rs`](../../crates/hermes-tools/src/dispatch.rs) have no production caller. See [MCP servers](../mcp.md).

8. **Persistence.** [`crates/hermes-agent/src/session_persistence.rs`](../../crates/hermes-agent/src/session_persistence.rs) saves and loads the conversation in SQLite, with optional full-text search, a readable Markdown log and a trajectory format. The transcript is saved when the turn ends, so a process killed during a turn leaves no record of its tool calls or results; [roadmap](../roadmap.md#milestone-2-no-lost-work) item 2.1 changes that.

The model then gets the tool results back in step 3, so steps 3 to 7 repeat within one turn. The answer goes to the terminal or, for a chat, back through the adapter in step 1.

See also: [target architecture](target-architecture.md), [security policy](../../SECURITY.md) and [decision records](../decisions/README.md).
