use std::sync::Arc;
use tokio::sync::mpsc;

use super::generate_mcp_server_config;
use super::send;
use super::tests_streaming::cancel_request;
use super::tests_streaming::client_with;
use super::tests_streaming::gated_client;
use super::tests_streaming::is_reply_chunk;
use super::tests_streaming::new_session;
use super::tests_streaming::prompt_request;
use super::tests_streaming::prompt_with_id;
use super::tests_streaming::serve;
use super::tests_streaming::Client;
use super::AcpServer;
use crate::events::AcpEvent;
use crate::events::EventSink;
use crate::handler::AcpHandler;
use crate::handler::AcpPromptExecutor;
use crate::handler::HermesAcpHandler;
use crate::handler::PromptExecutionOutput;
use crate::permissions::build_permission_request;
use crate::permissions::PermissionOutcome;
use crate::permissions::PermissionStore;
use crate::protocol::AcpRequest;
use crate::protocol::AcpResponse;
use crate::session::SessionManager;
use crate::session::SessionState;

fn make_components() -> (
    Arc<HermesAcpHandler>,
    Arc<SessionManager>,
    Arc<EventSink>,
    Arc<PermissionStore>,
) {
    let session_manager = Arc::new(SessionManager::new());
    let event_sink = Arc::new(EventSink::default());
    let permission_store = Arc::new(PermissionStore::new());
    let handler = Arc::new(HermesAcpHandler::new(
        session_manager.clone(),
        event_sink.clone(),
        permission_store.clone(),
    ));
    (handler, session_manager, event_sink, permission_store)
}

fn make_server_bundle() -> (AcpServer, Arc<SessionManager>, Arc<EventSink>) {
    let (handler, session_manager, event_sink, permission_store) = make_components();
    let server = AcpServer::with_components(
        handler,
        session_manager.clone(),
        event_sink.clone(),
        permission_store,
    );
    (server, session_manager, event_sink)
}

async fn run_and_parse(server: &AcpServer, input: &[u8]) -> Vec<serde_json::Value> {
    let mut output = Vec::new();
    server.run_on(input, &mut output).await.expect("run_on");
    let text = String::from_utf8(output).expect("utf8 server output");
    text.lines()
        .map(|line| serde_json::from_str(line).expect("json output line"))
        .collect()
}

#[tokio::test]
async fn run_on_flushes_pending_events_after_each_response() {
    let (server, _, event_sink) = make_server_bundle();
    event_sink.push(AcpEvent::tool_call_start(
        "session-1",
        "tc-read",
        "read_file",
        Some(serde_json::json!({"path": "/tmp/a.txt"})),
    ));

    let lines = run_and_parse(
        &server,
        br#"{"jsonrpc":"2.0","id":1,"method":"status.get"}"#,
    )
    .await;
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["result"]["status"], "ready");
    assert_eq!(lines[1]["method"], "session/update");
    let params = &lines[1]["params"];
    assert_eq!(params["sessionId"], "session-1");
    assert_eq!(params["update"]["sessionUpdate"], "tool_call");
    assert_eq!(params["update"]["toolCallId"], "tc-read");
    assert_eq!(params["update"]["kind"], "read");
    assert_eq!(params["update"]["title"], "read: /tmp/a.txt");
    assert_eq!(params["update"]["rawInput"]["path"], "/tmp/a.txt");
}

#[tokio::test]
async fn run_on_advertises_available_commands_after_new_session() {
    let (server, _, _) = make_server_bundle();
    let lines = run_and_parse(
        &server,
        br#"{"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":"/tmp"}}"#,
    )
    .await;
    assert_eq!(lines.len(), 3);
    let session_id = lines[0]["result"]["sessionId"]
        .as_str()
        .expect("session id");
    assert_eq!(lines[1]["method"], "session/update");
    assert_eq!(lines[1]["params"]["sessionId"], session_id);
    let update = &lines[1]["params"]["update"];
    assert_eq!(update["sessionUpdate"], "available_commands_update");
    let commands = update["availableCommands"]
        .as_array()
        .expect("available commands");
    assert!(commands.iter().any(|command| command["name"] == "help"));
    let model = commands
        .iter()
        .find(|command| command["name"] == "model")
        .expect("model command");
    assert_eq!(model["inputHint"], "model name to switch to");
    assert_eq!(lines[2]["method"], "session/update");
    assert_eq!(lines[2]["params"]["sessionId"], session_id);
    let usage = &lines[2]["params"]["update"];
    assert_eq!(usage["sessionUpdate"], "usage_update");
    assert!(usage["size"].as_u64().expect("usage size") > 0);
    assert!(usage["used"].as_u64().is_some());
}

#[tokio::test]
async fn run_on_replays_load_history_before_response() {
    let (server, session_manager, _) = make_server_bundle();
    let state = session_manager.create_session("/tmp");
    let session_id = state.session_id;
    session_manager.set_history(
        &session_id,
        vec![
            serde_json::json!({"role": "user", "content": "restore this thread"}),
            serde_json::json!({"role": "assistant", "content": "thread restored"}),
        ],
    );

    let input = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"session/load","params":{{"sessionId":"{session_id}","cwd":"/tmp"}}}}"#
    );
    let lines = run_and_parse(&server, input.as_bytes()).await;
    assert_eq!(lines.len(), 5);
    let update = |n: usize| &lines[n]["params"]["update"];
    assert_eq!(lines[0]["method"], "session/update");
    assert_eq!(lines[0]["params"]["sessionId"], session_id.as_str());
    assert_eq!(update(0)["sessionUpdate"], "user_message_chunk");
    assert_eq!(update(0)["content"]["text"], "restore this thread");
    assert_eq!(lines[1]["method"], "session/update");
    assert_eq!(update(1)["sessionUpdate"], "agent_message_chunk");
    assert_eq!(update(1)["content"]["text"], "thread restored");
    assert_eq!(lines[2]["method"], "session/update");
    assert_eq!(update(2)["sessionUpdate"], "available_commands_update");
    assert_eq!(lines[3]["method"], "session/update");
    assert_eq!(update(3)["sessionUpdate"], "usage_update");
    assert!(update(3)["size"].as_u64().expect("usage size") > 0);
    assert!(update(3)["used"].as_u64().expect("usage used") > 0);
    assert_eq!(lines[4]["id"], 1);
    assert_eq!(lines[4]["result"], serde_json::json!({}));
}

/// Answers `session/list` at once and every other request once
/// `release` is notified.
struct GatedStartHandler {
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl AcpHandler for GatedStartHandler {
    async fn handle_request(&self, request: AcpRequest) -> AcpResponse {
        if request.method != "session/list" {
            self.release.notified().await;
        }
        AcpResponse::success(request.id, serde_json::json!({}))
    }
}

fn client_on(handler: Arc<dyn AcpHandler>) -> Client {
    serve(
        handler,
        Arc::new(SessionManager::new()),
        Arc::new(EventSink::default()),
        Arc::new(PermissionStore::new()),
    )
}

#[tokio::test]
async fn run_on_serves_other_requests_whilst_a_session_starts_or_closes() {
    for method in [
        "session/new",
        "new_session",
        "session/load",
        "load_session",
        "session/resume",
        "resume_session",
        "session/fork",
        "fork_session",
        "session/close",
        "close_session",
    ] {
        let release = Arc::new(tokio::sync::Notify::new());
        let mut client = client_on(Arc::new(GatedStartHandler {
            release: release.clone(),
        }));
        client
            .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": {}}))
            .await;
        client
            .send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "session/list", "params": {}}))
            .await;
        client.until_response(2).await;

        release.notify_one();
        client.until_response(1).await;
        client.shutdown_and_drain().await;
    }
}

struct PanickingHandler;

#[async_trait::async_trait]
impl AcpHandler for PanickingHandler {
    async fn handle_request(&self, _request: AcpRequest) -> AcpResponse {
        panic!("handler failed");
    }
}

#[tokio::test]
async fn run_on_answers_a_session_start_whose_task_panicked() {
    let mut client = client_on(Arc::new(PanickingHandler));
    client
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/tmp"}}))
        .await;
    let (_, response) = client.until_response(1).await;
    assert_eq!(response["error"]["code"], -32603, "{response}");
    assert_eq!(
        response["error"]["message"], "Internal error: the request failed",
        "{response}"
    );

    client.shutdown_and_drain().await;
}

struct PanickingExecutor;

#[async_trait::async_trait]
impl AcpPromptExecutor for PanickingExecutor {
    async fn execute_prompt(
        &self,
        _session: &SessionState,
        _user_text: &str,
        _history: &[serde_json::Value],
    ) -> Result<PromptExecutionOutput, String> {
        panic!("executor failed");
    }
}

#[tokio::test]
async fn run_on_answers_a_prompt_whose_task_panicked_and_keeps_serving() {
    let mut client = client_with(Arc::new(PanickingExecutor), Arc::new(EventSink::default()));
    let session_id = new_session(&mut client).await;
    client.send(prompt_request(&session_id)).await;
    let (_, response) = client.until_response(2).await;
    assert_eq!(response["error"]["code"], -32603, "{response}");

    // The session is not left running: the next prompt is tried, not
    // queued, and the server still answers other requests.
    client.send(prompt_with_id(&session_id, 3)).await;
    let (_, response) = client.until_response(3).await;
    assert_eq!(response["error"]["code"], -32603, "{response}");
    client
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "session/new", "params": {"cwd": "/tmp"}}))
        .await;
    let (_, response) = client.until_response(4).await;
    assert!(response["result"]["sessionId"].is_string(), "{response}");

    client.shutdown_and_drain().await;
}

fn sample_tool_call_events() -> Vec<AcpEvent> {
    vec![
        AcpEvent::tool_call_start(
            "s1",
            "tc1",
            "read_file",
            Some(serde_json::json!({"path": "src/main.rs"})),
        ),
        AcpEvent::tool_call_start(
            "s1",
            "tc2",
            "terminal",
            Some(serde_json::json!({"command": "cargo test"})),
        ),
        AcpEvent::tool_call_start(
            "s1",
            "tc3",
            "patch",
            Some(serde_json::json!({"path": "a.rs", "old_string": "a", "new_string": "b"})),
        ),
        AcpEvent::tool_call_complete("s1", "tc1", "read_file", Some("fn main() {}".into())),
        AcpEvent::tool_call_complete(
            "s1",
            "tc2",
            "terminal",
            Some(r#"{"error":"exit 1"}"#.into()),
        ),
        AcpEvent::tool_call_complete("s1", "tc3", "patch", None),
    ]
}

fn sample_session_update_events() -> Vec<AcpEvent> {
    let plan = crate::events::plan_entries_from_todo_result(Some(
        r#"{"todos":[{"id":"1","content":"Write the test","status":"in_progress"},{"id":"2","content":"Ship it","status":"pending"}]}"#,
    ))
    .expect("plan entries");
    let mut events = vec![
        AcpEvent::agent_thought_chunk("s1", "weighing it"),
        AcpEvent::user_message_chunk("s1", "hello"),
        AcpEvent::message_delta("s1", "Hel"),
        AcpEvent::message_complete("s1", "Hello."),
    ];
    events.extend(sample_tool_call_events());
    events.extend([
        AcpEvent::plan_update("s1", plan),
        AcpEvent::usage_update("s1", 200_000, 1_234),
        AcpEvent::available_commands_update(
            "s1",
            vec![crate::protocol::AvailableCommand {
                name: "queue".into(),
                description: "Queue a prompt for the next turn".into(),
                input_hint: Some("prompt".into()),
            }],
        ),
        AcpEvent::session_info_update(
            "s1",
            Some("Fix the build".into()),
            "2026-11-17T00:00:00Z".into(),
            None,
        ),
    ]);
    events
}

/// Prints each `session/update` kind this server sends, one per line
/// after `ACP-UPDATE `, for a check against the ACP SDK's schema.
#[test]
fn every_session_update_kind_has_its_protocol_form() {
    for event in &sample_session_update_events() {
        let params = event.session_update_params().expect("protocol form");
        assert_eq!(params["sessionId"], "s1");
        assert!(params["update"]["sessionUpdate"].is_string(), "{params}");
        println!("ACP-UPDATE {params}");
    }
}

#[test]
fn session_update_params_follow_the_protocol() {
    let thought = AcpEvent::agent_thought_chunk("s1", "weighing it");
    assert_eq!(
        thought.session_update_params().expect("thought params"),
        serde_json::json!({
            "sessionId": "s1",
            "update": {
                "sessionUpdate": "agent_thought_chunk",
                "content": {"type": "text", "text": "weighing it"},
            },
        })
    );
    let done = AcpEvent::tool_call_complete(
        "s1",
        "tc1",
        "read_file",
        Some(r#"{"error":"missing"}"#.into()),
    );
    let update = &done.session_update_params().expect("done params")["update"];
    assert_eq!(update["sessionUpdate"], "tool_call_update");
    assert_eq!(update["toolCallId"], "tc1");
    assert_eq!(update["status"], "failed");
    assert_eq!(
        update["content"][0]["content"]["text"],
        "Read failed: missing"
    );
    assert!(AcpEvent::thinking("s1", "Processing prompt...")
        .session_update_params()
        .is_none());
    assert!(AcpEvent::step_complete("s1", 1)
        .session_update_params()
        .is_none());
}

#[test]
fn server_permission_stores_are_instance_scoped() {
    let handler_a = Arc::new(HermesAcpHandler::new(
        Arc::new(SessionManager::new()),
        Arc::new(EventSink::default()),
        Arc::new(PermissionStore::new()),
    ));
    let handler_b = Arc::new(HermesAcpHandler::new(
        Arc::new(SessionManager::new()),
        Arc::new(EventSink::default()),
        Arc::new(PermissionStore::new()),
    ));
    let server_a = AcpServer::new(handler_a);
    let server_b = AcpServer::new(handler_b);

    let mut request = build_permission_request(
        "acp-session-A",
        "rm -rf /tmp/a",
        "dangerous command",
        true,
        0,
    );
    request.id = "req-a".to_string();
    server_a.permission_store().add_pending(request);

    assert_eq!(server_a.permission_store().list_pending().len(), 1);
    assert!(server_b.permission_store().list_pending().is_empty());
    assert!(server_a
        .permission_store()
        .resolve("req-a", PermissionOutcome::Denied));
    assert!(!server_b
        .permission_store()
        .resolve("req-a", PermissionOutcome::Denied));
}

#[tokio::test]
async fn run_on_drains_queued_events_on_eof() {
    let (handler, session_manager, event_sink, permission_store) = make_components();
    let client = serve(
        handler,
        session_manager,
        event_sink.clone(),
        permission_store,
    );
    event_sink.push(AcpEvent::message_delta("s-eof", "flushed"));
    let remaining = client.shutdown_and_drain().await;
    assert_eq!(remaining.len(), 1);
    assert!(is_reply_chunk(&remaining[0], "flushed"));
}

#[tokio::test]
async fn run_on_cancels_a_prompt_whose_turn_has_not_started() {
    let (mut client, release, _) = gated_client();
    let session_id = new_session(&mut client).await;
    client.send(prompt_request(&session_id)).await;
    client.send(cancel_request(&session_id)).await;
    let (_, response) = client.until_response(2).await;
    assert_eq!(response["result"]["stopReason"], "cancelled");

    client.send(prompt_with_id(&session_id, 3)).await;
    while !is_reply_chunk(&client.next().await, "partial") {}
    release.notify_one();
    let (_, response) = client.until_response(3).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");

    client.shutdown_and_drain().await;
}

#[tokio::test]
async fn server_accessors_mcp_config_parse_error_and_unserialisable_output() {
    let (server, session_manager, event_sink) = make_server_bundle();
    assert!(Arc::ptr_eq(server.event_sink(), &event_sink));
    assert!(Arc::ptr_eq(server.session_manager(), &session_manager));

    let mcp_cfg = generate_mcp_server_config("/usr/bin/hermes");
    assert_eq!(mcp_cfg["hermes"]["command"], "/usr/bin/hermes");
    assert_eq!(
        mcp_cfg["hermes"]["args"],
        serde_json::json!(["mcp", "serve"])
    );

    let lines = run_and_parse(&server, b"   \nnot-json\n").await;
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["error"]["code"], -32700);

    struct FailingSerialize;
    impl serde::Serialize for FailingSerialize {
        fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("unserialisable"))
        }
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    send(&tx, &FailingSerialize);
    assert!(rx.try_recv().is_err());
}
