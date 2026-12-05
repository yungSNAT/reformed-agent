//! Tools in desktop turns (step G4b): a turn offers the gateway's tools, runs a safe command and
//! reports it with `tool.start` and `tool.complete`; a command that needs confirmation is refused
//! and waits for approval only when a listening connection was shown it; and a stop keeps what
//! the turn's tools already did, or ends a running command.
//!
//! The command tests run on Unix only: they use `chmod`, and a Windows path holds backslashes,
//! which an approval prompt refuses to show.
// Elsewhere the scripted model's command helpers go unused.
#![cfg_attr(not(unix), allow(dead_code))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::Mutex;

use hermes_core::ToolHandler;
use hermes_tools::gateway_approval::{self, Resolution};
use tokio::sync::mpsc::UnboundedReceiver;

#[cfg(unix)]
use super::admissions_tests::next_event;
use super::admissions_tests::{canonical, create, gateway, submit};
use super::*;

/// One scripted model reply.
#[derive(Clone)]
enum Reply {
    /// A call to `tool` with these JSON arguments.
    Tool(&'static str, String),
    Text(&'static str),
    /// Streams the text, then waits.
    Stall(&'static str),
}

/// A scripted OpenAI-compatible model: connection `n` gets `script[n]` (text `done` after the
/// script ends); every request body is kept.
struct Model {
    api: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    /// The messages of request `n`.
    fn messages(&self, n: usize) -> Vec<Value> {
        let requests = self.requests.lock().unwrap();
        requests[n]["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// The text of every `tool` message in request `n`.
    fn tool_results(&self, n: usize) -> Vec<String> {
        self.messages(n)
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].to_string())
            .collect()
    }

    /// The tool names request `n` offered.
    fn offered(&self, n: usize) -> Vec<String> {
        let requests = self.requests.lock().unwrap();
        requests[n]["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    let chunk = json!({"id": "c", "object": "chat.completion.chunk", "model": "m",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    format!("data: {chunk}\n\n")
}

fn answer(mut stream: TcpStream, reply: Reply, requests: Arc<Mutex<Vec<Value>>>) {
    let mut reader = BufReader::new(&stream);
    let (mut line, mut length) = (String::new(), 0);
    while reader.read_line(&mut line).unwrap() > 2 {
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
        line.clear();
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    requests
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    let body = match &reply {
        Reply::Tool(name, arguments) => {
            let call = json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": name, "arguments": arguments}}]});
            chunk(call, None) + &chunk(json!({}), Some("tool_calls")) + "data: [DONE]\n\n"
        }
        Reply::Text(text) => {
            chunk(json!({"content": text}), None)
                + &chunk(json!({}), Some("stop"))
                + "data: [DONE]\n\n"
        }
        Reply::Stall(text) => chunk(json!({"content": text}), None),
    };
    let _ = stream.write_all(format!("{head}{body}").as_bytes());
    if matches!(reply, Reply::Stall(_)) {
        std::thread::sleep(Duration::from_secs(120));
    }
}

fn model(script: Vec<Reply>) -> Model {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&requests);
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().flatten().enumerate() {
            let reply = script.get(n).cloned().unwrap_or(Reply::Text("done"));
            let kept = Arc::clone(&kept);
            std::thread::spawn(move || answer(stream, reply, kept));
        }
    });
    Model { api, requests }
}

fn terminal(command: &str) -> Reply {
    Reply::Tool("terminal", json!({ "command": command }).to_string())
}

#[cfg(unix)]
/// The key `session`'s command approvals are kept under.
fn approval_key(chat: &Chat, session: &str) -> String {
    chat.lock_sessions()
        .get(session)
        .expect("a live session")
        .approval_key()
        .to_string()
}

#[cfg(unix)]
/// Approves `session`'s pending request, as its one user (`desktop`).
fn approve(chat: &Chat, session: &str) -> Resolution {
    gateway_approval::approve(&approval_key(chat, session), "desktop")
}

/// The last `tool` message the model was sent in request `n`.
fn last_tool_result(model: &Model, n: usize) -> String {
    model.tool_results(n).pop().unwrap_or_default()
}

#[cfg(unix)]
/// What `gateway_approval` tells the model about a command it refused.
const REFUSED: &str = "requires explicit user approval";

/// The events up to the turn's `message.complete`, that one included.
async fn turn_events(events: &mut UnboundedReceiver<Outgoing>) -> Vec<Value> {
    let mut seen = Vec::new();
    while seen
        .last()
        .is_none_or(|e: &Value| e["type"] != "message.complete")
    {
        let frame = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("an event within 10 s")
            .expect("the session streams");
        seen.push(serde_json::from_str::<Value>(&frame.text).unwrap()["params"].clone());
    }
    seen
}

#[cfg(unix)]
/// Waits until `done` holds, for up to 10 seconds.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what} within 10 s");
}

#[cfg(unix)]
/// The rows saved for `session`, tool results included.
fn saved(home: &std::path::Path, session: &str) -> Vec<Message> {
    SessionPersistence::new(home).load_session(session).unwrap()
}

#[cfg(unix)]
/// A file the tests ask to make world-writable, and whether it still is not.
struct Guarded(std::path::PathBuf);

#[cfg(unix)]
impl Guarded {
    fn new(home: &std::path::Path) -> Self {
        let path = home.join("guarded");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        Self(path)
    }

    /// A command that needs confirmation (the default tool policy refuses any `rm` outright).
    fn command(&self) -> String {
        format!("chmod 777 {} ", self.0.display())
    }

    fn untouched(&self) -> bool {
        let mode = std::fs::metadata(&self.0).unwrap().permissions().mode();
        mode & 0o777 == 0o600
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_safe_command_runs_and_is_reported_by_tool_start_and_tool_complete() {
    let home = tempfile::tempdir().unwrap();
    let model = model(vec![terminal("echo g4b-ran"), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();

    let seen = turn_events(&mut events).await;
    let of = |kind: &str| {
        seen.iter()
            .filter(|e| e["type"] == kind)
            .collect::<Vec<_>>()
    };
    let (starts, completes) = (of("tool.start"), of("tool.complete"));
    assert_eq!((starts.len(), completes.len()), (1, 1), "{seen:?}");
    let (start, complete) = (starts[0], completes[0]);
    assert_eq!(start["payload"]["name"], "terminal", "{start}");
    assert_eq!(start["payload"]["context"], "echo g4b-ran", "{start}");
    let id = start["payload"]["tool_id"].as_str().unwrap().to_string();
    assert_eq!(complete["payload"]["tool_id"], id.as_str(), "{complete}");
    assert_eq!(complete["payload"]["name"], "terminal", "{complete}");
    assert!(complete["payload"].get("error").is_none(), "{complete}");
    let summary = complete["payload"]["summary"].as_str().unwrap();
    assert!(summary.contains("g4b-ran"), "{complete}");
    let end = seen.last().unwrap();
    assert_eq!(end["payload"]["status"], "complete", "{end}");
    assert_eq!(end["payload"]["text"], "done", "{end}");

    // The model was offered the terminal, and saw the command's output.
    assert!(model.offered(0).contains(&"terminal".to_string()));
    assert!(model.tool_results(1).iter().any(|r| r.contains("g4b-ran")));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_needs_confirmation_is_refused_and_waits_for_approval() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![terminal(&command), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();

    let request = next_event(&mut events, "approval.request").await;
    assert_eq!(request["payload"]["command"], command.trim(), "{request}");
    let end = next_event(&mut events, "message.complete").await;
    assert_eq!(end["payload"]["status"], "complete", "{end}");
    assert!(guarded.untouched(), "the command did not run");
    let results = model.tool_results(1);
    assert!(
        results
            .iter()
            .any(|r| r.contains("requires explicit user approval")),
        "{results:?}"
    );
    // It waits for this session's user: approving it now makes a grant for the retry.
    assert_eq!(approve(&chat, &session), Resolution::Resolved);
    gateway_approval::clear(&approval_key(&chat, &session));
}

/// A grant runs the command it was made for once, with exactly the parameters approved.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_runs_its_command_once_and_only_with_the_same_parameters() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let changed = json!({"command": command, "timeout": 30}).to_string();
    let model = model(vec![
        terminal(&command),
        Reply::Text("asked"),
        Reply::Tool("terminal", changed),
        terminal(&command),
        terminal(&command),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;
    assert_eq!(approve(&chat, &session), Resolution::Resolved);

    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;
    // Changed parameters do not use the grant.
    let changed = last_tool_result(&model, 3);
    assert!(changed.contains(REFUSED), "{changed}");
    // The same parameters do, once.
    let ran = last_tool_result(&model, 4);
    assert!(!ran.contains(REFUSED), "{ran}");
    assert!(!guarded.untouched(), "the approved command ran");
    let again = last_tool_result(&model, 5);
    assert!(again.contains(REFUSED), "{again}");
    // The repeat waits for approval of its own.
    assert_eq!(approve(&chat, &session), Resolution::Resolved);
    gateway_approval::clear(&approval_key(&chat, &session));
}

#[cfg(unix)]
/// A grant made before a turn began lapses when that turn ends, even unused.
#[tokio::test(flavor = "multi_thread")]
async fn a_grant_lapses_when_a_turn_that_began_after_it_ends() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![
        terminal(&command),
        Reply::Text("asked"),
        Reply::Text("chatted"),
        terminal(&command),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;
    assert_eq!(approve(&chat, &session), Resolution::Resolved);
    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;

    submit(&chat, &conn, &session, "U3", "s-3").await.unwrap();
    turn_events(&mut events).await;
    assert!(guarded.untouched(), "the lapsed grant did not run it");
    let refused = last_tool_result(&model, 4);
    assert!(refused.contains(REFUSED), "{refused}");
    gateway_approval::clear(&approval_key(&chat, &session));
}

#[cfg(unix)]
/// One session's grant is never used by another session's turn.
#[tokio::test(flavor = "multi_thread")]
async fn one_sessions_grant_is_not_used_by_another_session() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![
        terminal(&command),
        Reply::Text("asked"),
        terminal(&command),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let first = create(&chat, &conn).await;
    let second = create(&chat, &conn).await;
    submit(&chat, &conn, &first, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;
    assert_eq!(approve(&chat, &first), Resolution::Resolved);

    submit(&chat, &conn, &second, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;
    assert!(
        guarded.untouched(),
        "the other session's grant did not run it"
    );
    let refused = last_tool_result(&model, 3);
    assert!(refused.contains(REFUSED), "{refused}");
    assert_ne!(approval_key(&chat, &first), approval_key(&chat, &second));
    for session in [first, second] {
        gateway_approval::clear(&approval_key(&chat, &session));
    }
}

/// A session's drop retires its scope (a call still bound to it is refused) and clears its
/// grant (nothing else under its key can use it).
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_session_retires_and_clears_its_approvals() {
    let session = LiveSession::new(Arc::default());
    let key = session.approval_key().to_string();
    let binding = |generation| gateway_approval::GatewayApprovalBinding {
        session_key: key.clone(),
        user_id: "desktop".to_string(),
        generation,
        notify: gateway_approval::notify_with(|_| async { true }),
    };
    let held = binding(session.approvals().clone());
    let params = json!({"command": "chmod 777 /nonexistent-g4b"});
    let command = "chmod 777 /nonexistent-g4b";
    assert!(gateway_approval::authorise(&held, command, &params)
        .await
        .is_err());
    assert_eq!(
        gateway_approval::approve(&key, "desktop"),
        Resolution::Resolved
    );

    drop(session);
    let ended = gateway_approval::authorise(&held, command, &params)
        .await
        .unwrap_err();
    assert!(ended.contains("the conversation has ended"), "{ended}");
    let fresh = binding(Default::default());
    let refused = gateway_approval::authorise(&fresh, command, &params).await;
    assert!(refused.is_err(), "the grant was cleared with the session");
    gateway_approval::clear(&key);
}

/// The tools' own data (here the todo list) lands in the gateway's home.
#[tokio::test(flavor = "multi_thread")]
async fn the_tools_keep_their_data_in_the_gateways_home() {
    let home = tempfile::tempdir().unwrap();
    let todo = json!({"action": "create", "title": "g4b-todo"}).to_string();
    let model = model(vec![Reply::Tool("todo", todo), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;

    let kept = std::fs::read_to_string(home.path().join("todos.json")).unwrap_or_default();
    assert!(
        kept.contains("g4b-todo"),
        "{kept:?}; {:?}",
        model.tool_results(1)
    );
}

/// The browser tools are offered and refuse: no session browser is bound.
#[tokio::test(flavor = "multi_thread")]
async fn the_browser_tools_refuse() {
    let home = tempfile::tempdir().unwrap();
    let navigate = json!({"url": "https://example.com/"}).to_string();
    let model = model(vec![
        Reply::Tool("browser_navigate", navigate),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;

    assert!(model.offered(0).contains(&"browser_navigate".to_string()));
    let refused = last_tool_result(&model, 1);
    assert!(
        refused.contains("need a chat session of their own"),
        "{refused}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_with_no_listening_connection_refuses_the_command_outright() {
    let home = tempfile::tempdir().unwrap();
    let guarded = Guarded::new(home.path());
    let command = guarded.command();
    let model = model(vec![terminal(&command), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, events) = canonical(1);
    let session = create(&chat, &conn).await;
    // Nobody is listening when the command needs approval.
    drop(events);
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();

    until("the model's second request", || model.count() == 2).await;
    let results = model.tool_results(1);
    assert!(
        results
            .iter()
            .any(|r| r.contains("could not be sent to the user")),
        "{results:?}"
    );
    assert!(guarded.untouched(), "the command did not run");
    assert_eq!(approve(&chat, &session), Resolution::NothingPending);
}

/// A stop between the model's chunks lets the agent end where it can keep what it did: the
/// command's call and output are saved with the prompt.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_after_a_command_ran_keeps_the_command_in_the_session() {
    let home = tempfile::tempdir().unwrap();
    let model = model(vec![terminal("echo g4b-kept"), Reply::Stall("par")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    next_event(&mut events, "tool.complete").await;
    next_event(&mut events, "message.delta").await;

    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    let end = next_event(&mut events, "message.complete").await;
    assert_eq!(end["payload"]["status"], "interrupted", "{end}");
    let history = saved(home.path(), &session);
    let kept = |m: &Message| {
        m.content
            .as_deref()
            .unwrap_or_default()
            .contains("g4b-kept")
    };
    assert!(
        history
            .iter()
            .any(|m| m.role == MessageRole::Tool && kept(m)),
        "{history:?}"
    );
}

/// A stop whilst a command runs ends the turn within about a second, and the command with it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_whilst_a_command_runs_ends_the_command_with_the_turn() {
    let home = tempfile::tempdir().unwrap();
    let marker = home.path().join("finished");
    let command = format!("sleep 3 && touch {}", marker.display());
    let model = model(vec![terminal(&command), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    next_event(&mut events, "tool.start").await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = Instant::now();
    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    let end = next_event(&mut events, "message.complete").await;
    assert_eq!(end["payload"]["status"], "interrupted", "{end}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(!marker.exists(), "the stopped command ran on");
    // The call is kept, with a result that says it was stopped.
    let history = saved(home.path(), &session);
    let stopped = |m: &Message| m.content.as_deref() == Some(super::tools::STOPPED_COMMAND);
    assert!(
        history
            .iter()
            .any(|m| m.role == MessageRole::Tool && stopped(m)),
        "{history:?}"
    );
}

/// A tool that takes 3 seconds and cannot be stopped, offered in place of `todo`.
struct Slow;

#[async_trait::async_trait]
impl ToolHandler for Slow {
    async fn execute(&self, _: Value) -> Result<String, hermes_core::ToolError> {
        tokio::time::sleep(Duration::from_secs(3)).await;
        Ok("late".to_string())
    }

    fn schema(&self) -> hermes_core::ToolSchema {
        let parameters = hermes_core::JsonSchema::object(Default::default(), Vec::new());
        hermes_core::ToolSchema::new("todo", "takes 3 seconds", parameters)
    }
}

/// A stop whilst a tool that cannot be stopped runs ends the turn after the grace, and that
/// call gets a closing `tool.complete` with an error.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_closes_a_call_that_has_not_finished() {
    let home = tempfile::tempdir().unwrap();
    let model = model(vec![
        Reply::Tool("todo", "{}".to_string()),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    let registry = &chat.gateway_tools().registry;
    let toolset = registry.get_tool("todo").unwrap().toolset;
    registry.register(
        "todo",
        toolset,
        Slow.schema(),
        Arc::new(Slow),
        Arc::new(|| true),
        Vec::new(),
        false,
        "takes 3 seconds",
        "",
        None,
    );
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let start = super::admissions_tests::next_event(&mut events, "tool.start").await;

    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    let seen = turn_events(&mut events).await;
    let closed = seen
        .iter()
        .find(|e| e["type"] == "tool.complete")
        .expect("a closing tool.complete");
    assert_eq!(closed["payload"]["tool_id"], start["payload"]["tool_id"]);
    assert_eq!(closed["payload"]["error"], "stopped before it finished");
    let end = seen.last().unwrap();
    assert_eq!(end["payload"]["status"], "interrupted", "{end}");
}

/// The stoppable terminal offers the schema of the terminal it wraps.
#[test]
fn a_stoppable_tool_offers_its_inner_schema() {
    let stoppable = super::tools::Stoppable {
        inner: Arc::new(Slow),
        stop: InterruptController::new(),
    };
    assert_eq!(stoppable.schema().name, Slow.schema().name);
    assert_eq!(stoppable.schema().description, "takes 3 seconds");
}
