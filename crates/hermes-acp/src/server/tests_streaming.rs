use std::sync::Arc;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;

use super::AcpServer;
use crate::events::AcpEvent;
use crate::events::EventSink;
use crate::handler::AcpHandler;
use crate::handler::AcpPromptExecutor;
use crate::handler::HermesAcpHandler;
use crate::handler::PromptExecutionOutput;
use crate::permissions::PermissionStore;
use crate::session::SessionManager;
use crate::session::SessionState;

/// Pushes a reply delta to the sink, then waits until released or
/// cancelled, as a streaming model call does.
struct GatedExecutor {
    event_sink: Arc<EventSink>,
    release: Arc<tokio::sync::Notify>,
    cancelled: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl AcpPromptExecutor for GatedExecutor {
    async fn execute_prompt(
        &self,
        session: &SessionState,
        _user_text: &str,
        _history: &[serde_json::Value],
    ) -> Result<PromptExecutionOutput, String> {
        self.event_sink
            .push(AcpEvent::message_delta(&session.session_id, "partial"));
        self.release.notified().await;
        Ok(PromptExecutionOutput {
            response_text: "partial".to_string(),
            streamed_text: true,
            ..Default::default()
        })
    }

    fn cancel_prompt(&self, _session: &SessionState) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.release.notify_one();
    }
}

pub(super) struct Client {
    pub(super) lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    pub(super) writer: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    pub(super) server: tokio::task::JoinHandle<()>,
}

impl Client {
    pub(super) async fn send(&mut self, request: serde_json::Value) {
        let line = format!("{request}\n");
        self.writer
            .write_all(line.as_bytes())
            .await
            .expect("write client request");
    }

    pub(super) async fn next(&mut self) -> serde_json::Value {
        let line = tokio::time::timeout(std::time::Duration::from_secs(3), self.lines.next_line())
            .await
            .expect("server wrote nothing for 3 s")
            .expect("read server output line")
            .expect("server closed its output");
        serde_json::from_str(&line).expect("parse server output json")
    }

    /// Read until the response to `id`, returning the lines before it
    /// and the response.
    pub(super) async fn until_response(
        &mut self,
        id: u64,
    ) -> (Vec<serde_json::Value>, serde_json::Value) {
        let mut before = Vec::new();
        loop {
            let line = self.next().await;
            if line.get("method").is_none() {
                assert_eq!(line["id"], id, "unexpected response {line}");
                return (before, line);
            }
            before.push(line);
        }
    }

    pub(super) async fn shutdown_and_drain(mut self) -> Vec<serde_json::Value> {
        self.writer.shutdown().await.expect("shutdown writer");
        let mut remaining = Vec::new();
        while let Ok(Some(line)) = self.lines.next_line().await {
            let parsed: serde_json::Value =
                serde_json::from_str(&line).expect("parse trailing server json");
            assert!(
                parsed.get("method").is_some(),
                "reply to a notification: {parsed}"
            );
            remaining.push(parsed);
        }
        self.server.await.expect("join server task");
        remaining
    }
}

pub(super) fn gated_client() -> (
    Client,
    Arc<tokio::sync::Notify>,
    Arc<std::sync::atomic::AtomicBool>,
) {
    let event_sink = Arc::new(EventSink::default());
    let release = Arc::new(tokio::sync::Notify::new());
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let executor = Arc::new(GatedExecutor {
        event_sink: event_sink.clone(),
        release: release.clone(),
        cancelled: cancelled.clone(),
    });
    (client_with(executor, event_sink), release, cancelled)
}

pub(super) fn client_with(
    executor: Arc<dyn AcpPromptExecutor>,
    event_sink: Arc<EventSink>,
) -> Client {
    let session_manager = Arc::new(SessionManager::new());
    let permission_store = Arc::new(PermissionStore::new());
    let handler = Arc::new(
        HermesAcpHandler::new(
            session_manager.clone(),
            event_sink.clone(),
            permission_store.clone(),
        )
        .with_prompt_executor(executor),
    );
    serve(handler, session_manager, event_sink, permission_store)
}

pub(super) fn serve(
    handler: Arc<dyn AcpHandler>,
    session_manager: Arc<SessionManager>,
    event_sink: Arc<EventSink>,
    permission_store: Arc<PermissionStore>,
) -> Client {
    let server = Arc::new(AcpServer::with_components(
        handler,
        session_manager,
        event_sink,
        permission_store,
    ));
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server_io);
    let (client_read, writer) = tokio::io::split(client_io);
    let server = tokio::spawn(async move {
        server
            .run_on(server_read, server_write)
            .await
            .expect("server run_on");
    });
    Client {
        lines: BufReader::new(client_read).lines(),
        writer,
        server,
    }
}

pub(super) async fn new_session(client: &mut Client) -> String {
    client
        .send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "/tmp"}}))
        .await;
    let (_, response) = client.until_response(1).await;
    response["result"]["sessionId"]
        .as_str()
        .expect("sessionId string")
        .to_string()
}

pub(super) fn prompt_request(session_id: &str) -> serde_json::Value {
    prompt_with_id(session_id, 2)
}

pub(super) fn prompt_with_id(session_id: &str, id: u64) -> serde_json::Value {
    text_prompt(session_id, id, "hello")
}

pub(super) fn is_reply_chunk(line: &serde_json::Value, text: &str) -> bool {
    line["method"] == "session/update"
        && line["params"]["update"]["sessionUpdate"] == "agent_message_chunk"
        && line["params"]["update"]["content"]["text"] == text
}

fn text_prompt(session_id: &str, id: u64, text: &str) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": {"sessionId": session_id, "prompt": [{"type": "text", "text": text}]},
    })
}

pub(super) fn cancel_request(session_id: &str) -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session_id}})
}

#[tokio::test]
async fn run_on_streams_prompt_updates_before_the_turn_ends() {
    let (mut client, release, _) = gated_client();
    let session_id = new_session(&mut client).await;
    client.send(prompt_request(&session_id)).await;

    // The prompt is still waiting for its release, so the update must
    // arrive whilst the turn runs, not with its response.
    loop {
        let line = client.next().await;
        assert!(
            line.get("method").is_some(),
            "response before release: {line}"
        );
        if is_reply_chunk(&line, "partial") {
            assert_eq!(line["params"]["sessionId"], session_id.as_str());
            break;
        }
    }

    release.notify_one();
    let (before, response) = client.until_response(2).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(
        !before.iter().any(|line| is_reply_chunk(line, "partial")),
        "a streamed reply must not be sent again"
    );

    client.shutdown_and_drain().await;
}

#[tokio::test]
async fn run_on_cancels_a_running_prompt() {
    let (mut client, _, cancelled) = gated_client();
    let session_id = new_session(&mut client).await;
    client.send(prompt_request(&session_id)).await;
    while !is_reply_chunk(&client.next().await, "partial") {}

    // session/cancel is a notification: it has no id and gets no reply.
    client.send(cancel_request(&session_id)).await;
    let (_, response) = client.until_response(2).await;
    assert_eq!(response["result"]["stopReason"], "cancelled");
    assert!(cancelled.load(std::sync::atomic::Ordering::SeqCst));

    client.shutdown_and_drain().await;
}

/// A session whose MCP server never answers must not hold off a cancel
/// for another session or later requests.
#[cfg(unix)]
#[tokio::test]
async fn run_on_serves_other_requests_whilst_a_session_starts_its_mcp_servers() {
    let (mut client, _, cancelled) = gated_client();
    let session_id = new_session(&mut client).await;
    client.send(prompt_request(&session_id)).await;
    while !is_reply_chunk(&client.next().await, "partial") {}

    // `sleep` starts and never answers the MCP handshake.
    client
        .send(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/new",
            "params": {"cwd": "/tmp", "mcpServers": [
                {"name": "silent", "command": "sleep", "args": ["30"], "env": []}
            ]},
        }))
        .await;
    client.send(cancel_request(&session_id)).await;
    let (_, response) = client.until_response(2).await;
    assert_eq!(response["result"]["stopReason"], "cancelled");
    assert!(cancelled.load(std::sync::atomic::Ordering::SeqCst));

    client
        .send(
            serde_json::json!({"jsonrpc": "2.0", "id": 4, "method": "session/list", "params": {}}),
        )
        .await;
    let (_, response) = client.until_response(4).await;
    assert!(response["result"]["sessions"].is_array(), "{response}");

    // Dropping the server kills the silent server.
    client.server.abort();
}

/// A session start whose MCP server never answers must not hold off
/// another session's start, which shares the MCP manager.
#[cfg(unix)]
#[tokio::test]
async fn run_on_starts_a_session_whilst_another_waits_on_its_mcp_server() {
    let (mut client, _, _) = gated_client();
    client
        .send(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "session/new",
            "params": {"cwd": "/tmp", "mcpServers": [
                {"name": "silent", "command": "sleep", "args": ["30"], "env": []}
            ]},
        }))
        .await;
    // Long enough for the first start to reach its MCP servers.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    client
        .send(serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"cwd": "/tmp", "mcpServers": [
                {"name": "missing", "command": "/nonexistent/hermes-mcp-server", "args": [], "env": []}
            ]},
        }))
        .await;
    let (_, response) = client.until_response(2).await;
    assert!(response["result"]["sessionId"].is_string(), "{response}");

    // Dropping the server kills the silent server.
    client.server.abort();
}

/// Records each prompt and holds its turn until released; a cancel does
/// not release it, as a model call that ignores the interrupt would not.
struct HoldingExecutor {
    event_sink: Arc<EventSink>,
    release: Arc<tokio::sync::Notify>,
    runs: Arc<std::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl AcpPromptExecutor for HoldingExecutor {
    async fn execute_prompt(
        &self,
        session: &SessionState,
        user_text: &str,
        _history: &[serde_json::Value],
    ) -> Result<PromptExecutionOutput, String> {
        self.runs
            .lock()
            .expect("runs lock")
            .push(user_text.to_string());
        self.event_sink
            .push(AcpEvent::message_delta(&session.session_id, "partial"));
        self.release.notified().await;
        Ok(PromptExecutionOutput {
            response_text: "partial".to_string(),
            streamed_text: true,
            ..Default::default()
        })
    }
}

fn holding_client() -> (
    Client,
    Arc<tokio::sync::Notify>,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let event_sink = Arc::new(EventSink::default());
    let release = Arc::new(tokio::sync::Notify::new());
    let runs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = client_with(
        Arc::new(HoldingExecutor {
            event_sink: event_sink.clone(),
            release: release.clone(),
            runs: runs.clone(),
        }),
        event_sink,
    );
    (client, release, runs)
}

/// Read until the responses to `ids` and the start of the next held run,
/// which may come in any order; returns the responses in `ids` order.
async fn responses_and_next_run(client: &mut Client, ids: &[u64]) -> Vec<serde_json::Value> {
    let mut responses = vec![serde_json::Value::Null; ids.len()];
    let mut started = false;
    while responses.contains(&serde_json::Value::Null) || !started {
        let line = client.next().await;
        if line.get("method").is_none() {
            let at = ids
                .iter()
                .position(|id| line["id"] == *id)
                .expect("expected response id");
            responses[at] = line;
        } else {
            started |= is_reply_chunk(&line, "partial");
        }
    }
    responses
}

async fn wait_partial(client: &mut Client) {
    while !is_reply_chunk(&client.next().await, "partial") {}
}

async fn start_held_turn() -> (
    Client,
    Arc<tokio::sync::Notify>,
    Arc<std::sync::Mutex<Vec<String>>>,
    String,
) {
    let (mut client, release, runs) = holding_client();
    let session_id = new_session(&mut client).await;
    client.send(text_prompt(&session_id, 2, "first")).await;
    wait_partial(&mut client).await;
    (client, release, runs, session_id)
}

#[tokio::test]
async fn run_on_keeps_a_cancelled_turn_its_own_and_runs_no_follow_up() {
    let (mut client, release, runs, session_id) = start_held_turn().await;

    client
        .send(text_prompt(&session_id, 3, "/queue follow up"))
        .await;
    let (_, queued) = client.until_response(3).await;
    assert_eq!(queued["result"]["stopReason"], "end_turn");

    client.send(cancel_request(&session_id)).await;
    client
        .send(text_prompt(&session_id, 4, "/queue later"))
        .await;
    let (_, queue) = client.until_response(4).await;
    assert_eq!(queue["result"]["stopReason"], "end_turn", "{queue}");
    release.notify_one();
    let (_, first) = client.until_response(2).await;
    assert_eq!(first["result"]["stopReason"], "cancelled", "{first}");
    assert_eq!(runs.lock().expect("runs lock").as_slice(), ["first"]);

    client.send(text_prompt(&session_id, 5, "second")).await;
    wait_partial(&mut client).await;
    release.notify_one();
    wait_partial(&mut client).await;
    release.notify_one();
    let (_, second) = client.until_response(5).await;
    assert_eq!(second["result"]["stopReason"], "end_turn", "{second}");
    assert_eq!(
        runs.lock().expect("runs lock").as_slice(),
        ["first", "second", "later"]
    );

    client.shutdown_and_drain().await;
}

/// Prompts sent after a cancel whilst the cancelled turn still runs each
/// run once, in order, in a turn of their own once that turn has ended.
#[tokio::test]
async fn run_on_runs_prompts_sent_after_a_cancel_once_the_cancelled_turn_ends() {
    let (mut client, release, runs, session_id) = start_held_turn().await;

    client.send(cancel_request(&session_id)).await;
    client.send(text_prompt(&session_id, 3, "second")).await;
    client
        .send(text_prompt(&session_id, 4, "/steer do it differently"))
        .await;
    let (_, steer) = client.until_response(4).await;
    assert_eq!(steer["result"]["stopReason"], "end_turn", "{steer}");
    client.send(text_prompt(&session_id, 5, "third")).await;
    let (_, third) = client.until_response(5).await;
    assert_eq!(third["result"]["stopReason"], "end_turn", "{third}");
    assert_eq!(runs.lock().expect("runs lock").as_slice(), ["first"]);

    release.notify_one();
    let first = responses_and_next_run(&mut client, &[2]).await.remove(0);
    assert_eq!(first["result"]["stopReason"], "cancelled", "{first}");
    release.notify_one();
    wait_partial(&mut client).await;
    release.notify_one();
    wait_partial(&mut client).await;
    release.notify_one();
    let (_, second) = client.until_response(3).await;
    assert_eq!(second["result"]["stopReason"], "end_turn", "{second}");

    let runs = runs.lock().expect("runs lock").clone();
    assert_eq!(runs.len(), 4, "{runs:?}");
    assert_eq!(runs[..2], ["first", "second"]);
    assert!(runs[2].ends_with("do it differently"), "{runs:?}");
    assert_eq!(runs[3], "third");

    client.shutdown_and_drain().await;
}

/// A second cancel covers a prompt still waiting out the first, and the
/// prompt sent after it takes that prompt's place.
#[tokio::test]
async fn run_on_a_second_cancel_covers_a_prompt_waiting_out_the_first() {
    let (mut client, release, runs, session_id) = start_held_turn().await;

    client.send(cancel_request(&session_id)).await;
    client.send(text_prompt(&session_id, 3, "second")).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    client.send(cancel_request(&session_id)).await;
    client.send(text_prompt(&session_id, 4, "third")).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    release.notify_one();
    let responses = responses_and_next_run(&mut client, &[2, 3]).await;
    for response in &responses {
        assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    }
    release.notify_one();
    let (_, third) = client.until_response(4).await;
    assert_eq!(third["result"]["stopReason"], "end_turn", "{third}");
    assert_eq!(
        runs.lock().expect("runs lock").as_slice(),
        ["first", "third"]
    );

    client.shutdown_and_drain().await;
}
