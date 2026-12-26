// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::Mutex;

use hermes_core::{AgentError, CommandOutput, TerminalBackend, ToolHandler};
use hermes_tools::gateway_approval::{self, GatewayApprovalBinding, Resolution};
use hermes_tools::tools::terminal::TerminalHandler;
use serde_json::json;

use super::*;

/// A terminal backend that records each command it runs.
#[derive(Default)]
struct RecordingTerminal {
    ran: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl TerminalBackend for RecordingTerminal {
    async fn execute_command(
        &self,
        command: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        self.ran.lock().unwrap().push(command.to_string());
        Ok(CommandOutput {
            exit_code: 0,
            stdout: format!("ran {command}"),
            stderr: String::new(),
        })
    }
    async fn read_file(
        &self,
        _path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        unreachable!()
    }
    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
        unreachable!()
    }
    async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
        unreachable!()
    }
    async fn poll_process(&self, _session_id: &str) -> Result<Value, AgentError> {
        Ok(json!({}))
    }
}

const CONFIRM: &str = "git reset --hard HEAD~1";

/// A registry holding only the stock terminal, which has no approval binding,
/// and the list of tools a turn offers the model.
fn registry(backend: &Arc<RecordingTerminal>) -> (ToolRegistry, Vec<ToolSchema>) {
    let tools = ToolRegistry::new();
    let terminal = TerminalHandler::new(backend.clone());
    let schema = terminal.schema();
    tools.register(
        "terminal",
        "terminal",
        schema.clone(),
        Arc::new(terminal),
        Arc::new(|| true),
        Vec::new(),
        true,
        "",
        "",
        None,
    );
    (tools, vec![schema])
}

/// A binding for `session_key` whose request always reaches the user.
fn binding(session_key: &str) -> GatewayApprovalBinding {
    GatewayApprovalBinding {
        session_key: session_key.to_string(),
        user_id: "4242".to_string(),
        generation: Default::default(),
        notify: gateway_approval::notify_with(|_text: String| async { true }),
    }
}

/// Runs `command` through the bridged terminal. In the background, so a
/// command that runs writes no verification evidence to the user's home.
fn run(tools: &AgentToolRegistry, command: &str) -> Result<String, String> {
    let output = (tools.get("terminal").expect("terminal offered").handler)(json!({
        "command": command,
        "background": true,
    }))
    .map_err(|e| e.to_string())?;
    match serde_json::from_str::<Value>(&output) {
        Ok(Value::Object(map)) if map.contains_key("error") => Err(output),
        _ => Ok(output),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_confirm_command_is_refused_without_an_approval_binding() {
    let backend = Arc::new(RecordingTerminal::default());
    let (tools, offered) = registry(&backend);
    let bridged = bridge_offered_tools_with(&tools, &offered, ToolOverrides::new());

    let err = run(&bridged, CONFIRM).unwrap_err();
    assert!(err.contains("Silence is not consent"), "{err}");
    assert!(backend.ran.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bound_terminal_makes_a_confirm_command_the_pending_request() {
    let session_key = "app-runtime-test:pending";
    let backend = Arc::new(RecordingTerminal::default());
    let (tools, offered) = registry(&backend);
    let mut overrides = ToolOverrides::new();
    bind_terminal_approval(&mut overrides, backend.clone(), binding(session_key));
    let bridged = bridge_offered_tools_with(&tools, &offered, overrides);

    let err = run(&bridged, CONFIRM).unwrap_err();
    assert!(err.contains("can reply /approve or /deny"), "{err}");
    assert!(backend.ran.lock().unwrap().is_empty());
    assert_eq!(
        gateway_approval::approve(session_key, "4242"),
        Resolution::Resolved
    );
    gateway_approval::clear(session_key);
}

#[tokio::test]
async fn every_bound_command_tool_asks_the_same_user() {
    let session_key = "app-runtime-test:command-tools";
    let backend = Arc::new(RecordingTerminal::default());
    let mut overrides = ToolOverrides::new();
    bind_terminal_approval(&mut overrides, backend.clone(), binding(session_key));
    assert_eq!(overrides.len(), 2);
    for (tool, params) in [
        ("terminal", json!({"command": CONFIRM})),
        (
            "process",
            json!({"action": "submit", "session_id": "p1", "data": CONFIRM}),
        ),
    ] {
        let err = overrides[tool].execute(params).await.unwrap_err();
        assert!(
            err.to_string().contains("can reply /approve or /deny"),
            "{tool}: {err}"
        );
        assert_eq!(
            gateway_approval::deny(session_key, "4242"),
            Resolution::Resolved,
            "{tool}"
        );
    }
    assert!(backend.ran.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bound_terminal_runs_a_safe_command() {
    let session_key = "app-runtime-test:safe";
    let backend = Arc::new(RecordingTerminal::default());
    let (tools, offered) = registry(&backend);
    let mut overrides = ToolOverrides::new();
    bind_terminal_approval(&mut overrides, backend.clone(), binding(session_key));
    let bridged = bridge_offered_tools_with(&tools, &offered, overrides);

    let output = run(&bridged, "echo hello").unwrap();
    assert!(output.contains("ran echo hello"), "{output}");
    assert_eq!(*backend.ran.lock().unwrap(), ["echo hello"]);
    assert_eq!(
        gateway_approval::approve(session_key, "4242"),
        Resolution::NothingPending
    );
}

#[test]
fn the_bridge_offers_only_the_offered_tools() {
    let backend = Arc::new(RecordingTerminal::default());
    let (tools, _) = registry(&backend);
    let bridged = bridge_offered_tools_with(&tools, &[], ToolOverrides::new());
    assert!(bridged.get("terminal").is_none());
}

#[test]
fn bridge_offered_schemas_skips_availability_checks_for_unoffered_tools() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let backend = Arc::new(RecordingTerminal::default());
    let (tools, offered) = registry(&backend);
    let unoffered_checks = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&unoffered_checks);
    let extra = TerminalHandler::new(backend);
    let mut extra_schema = extra.schema();
    extra_schema.name = "computer_use".to_string();
    tools.register(
        "computer_use",
        "computer_use",
        extra_schema.clone(),
        Arc::new(extra),
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }),
        Vec::new(),
        true,
        "",
        "",
        None,
    );

    let bridged = bridge_offered_tools_with(&tools, &offered, ToolOverrides::new());
    assert!(bridged.get("terminal").is_some());
    assert!(bridged.get("computer_use").is_none());
    assert_eq!(unoffered_checks.load(Ordering::SeqCst), 0);

    let opt_in = bridge_offered_tools_with(&tools, &[extra_schema], ToolOverrides::new());
    assert!(opt_in.get("computer_use").is_some());
    assert_eq!(unoffered_checks.load(Ordering::SeqCst), 1);

    let all_bridged = bridge_tool_registry_with(&tools, ToolOverrides::new());
    assert!(all_bridged.get("terminal").is_some());
    assert!(all_bridged.get("computer_use").is_some());
    assert_eq!(unoffered_checks.load(Ordering::SeqCst), 2);
}

#[test]
fn only_the_gateway_keeps_mcp_server_tools_from_the_agent() {
    use hermes_tools::mcp_gateway::{register_mcp_gateway, MCP_GATEWAY_TOOL};

    let backend = Arc::new(RecordingTerminal::default());
    let (tools, _) = registry(&backend);
    let server_tool = TerminalHandler::new(backend);
    let mut schema = server_tool.schema();
    schema.name = "mcp_docs_search".to_string();
    tools.register(
        "mcp_docs_search",
        "mcp-docs",
        schema,
        Arc::new(server_tool),
        Arc::new(|| true),
        Vec::new(),
        true,
        "",
        "",
        None,
    );
    let direct = bridge_tool_registry_with(&tools, ToolOverrides::new());
    assert!(direct.get("mcp_docs_search").is_some());

    register_mcp_gateway(
        &tools,
        &["docs".to_string()],
        Arc::new(|_: &ToolRegistry| HashSet::new()),
    );
    let gateway = bridge_tool_registry_with(&tools, ToolOverrides::new());
    assert!(gateway.get("mcp_docs_search").is_none());
    assert!(gateway.get(MCP_GATEWAY_TOOL).is_some());
    assert!(gateway.get("terminal").is_some());
}
