// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Tools in desktop turns: a turn runs a safe command and reports it with `tool.start` and
//! `tool.complete`, and keeps the tools' data in the gateway's home; a stop keeps what the turn's
//! tools already did, ends a running command, or closes a call that has not finished. Command
//! approval is in `tools_approval_tests.rs` and which tools a turn is offered in
//! `tools_offered_tests.rs`; both share this scripted model.
// Elsewhere the scripted model's command helpers go unused.
#![cfg_attr(not(unix), allow(dead_code))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Mutex;

use hermes_core::ToolHandler;
use tokio::sync::mpsc::UnboundedReceiver;

use super::admissions_tests::{canonical, create, gateway, next_event, submit, CLOSED, EVENT_WAIT};
use super::*;

/// One scripted model reply.
#[derive(Clone)]
pub(super) enum Reply {
    /// A call to `tool` with these JSON arguments.
    Tool(&'static str, String),
    ToolWithText(&'static str, &'static str, String),
    /// One reply that calls each of these tools, with these JSON arguments.
    Batch(Vec<(String, String)>),
    Text(&'static str),
    Reject,
    /// Streams the text, then waits.
    Stall(&'static str),
}

/// A scripted OpenAI-compatible model: connection `n` gets `script[n]` (text `done` after the
/// script ends); every request body is kept.
pub(super) struct Model {
    pub(super) api: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    /// The messages of request `n`.
    pub(super) fn messages(&self, n: usize) -> Vec<Value> {
        let requests = self.requests.lock().unwrap();
        requests[n]["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// The text of every `tool` message in request `n`.
    pub(super) fn tool_results(&self, n: usize) -> Vec<String> {
        self.messages(n)
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].to_string())
            .collect()
    }

    /// The tool names request `n` offered.
    pub(super) fn offered(&self, n: usize) -> Vec<String> {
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

    pub(super) fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn chunk(delta: Value, finish: Option<&str>) -> String {
    let chunk = json!({"id": "c", "object": "chat.completion.chunk", "model": "m",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    format!("data: {chunk}\n\n")
}

/// A streamed reply that calls each of `calls`, as name and JSON arguments.
fn tool_calls(round: usize, calls: &[(String, String)]) -> String {
    let calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(n, (name, arguments))| {
            json!({"index": n, "id": format!("call_{round}_{}", n + 1), "type": "function",
                "function": {"name": name, "arguments": arguments}})
        })
        .collect();
    let call = json!({ "tool_calls": calls });
    chunk(call, None) + &chunk(json!({}), Some("tool_calls")) + "data: [DONE]\n\n"
}

fn answer(mut stream: TcpStream, reply: Reply, requests: Arc<Mutex<Vec<Value>>>, round: usize) {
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
        Reply::Tool(name, arguments) => tool_calls(round, &[(name.to_string(), arguments.clone())]),
        Reply::ToolWithText(text, name, arguments) => {
            chunk(json!({"content": text}), None)
                + &tool_calls(round, &[(name.to_string(), arguments.clone())])
        }
        Reply::Batch(calls) => tool_calls(round, calls),
        Reply::Text(text) => {
            chunk(json!({"content": text}), None)
                + &chunk(json!({}), Some("stop"))
                + "data: [DONE]\n\n"
        }
        Reply::Stall(text) => chunk(json!({"content": text}), None),
        Reply::Reject => {
            let _ = stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n\
                  {\"error\":{\"message\":\"request rejected\"}}",
            );
            return;
        }
    };
    let _ = stream.write_all(format!("{head}{body}").as_bytes());
    if matches!(reply, Reply::Stall(_)) {
        std::thread::sleep(Duration::from_secs(120));
    }
}

pub(super) fn model(script: Vec<Reply>) -> Model {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&requests);
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().flatten().enumerate() {
            let reply = script.get(n).cloned().unwrap_or(Reply::Text("done"));
            let kept = Arc::clone(&kept);
            std::thread::spawn(move || answer(stream, reply, kept, n));
        }
    });
    Model { api, requests }
}

pub(super) fn terminal(command: &str) -> Reply {
    Reply::Tool("terminal", json!({ "command": command }).to_string())
}

/// The last `tool` message the model was sent in request `n`.
pub(super) fn last_tool_result(model: &Model, n: usize) -> String {
    model.tool_results(n).pop().unwrap_or_default()
}

/// The events up to the turn's `message.complete`, that one included.
pub(super) async fn turn_events(events: &mut UnboundedReceiver<Outgoing>) -> Vec<Value> {
    let mut seen = Vec::new();
    while seen
        .last()
        .is_none_or(|e: &Value| e["type"] != "message.complete")
    {
        let frame = tokio::time::timeout(EVENT_WAIT, events.recv())
            .await
            .unwrap_or_else(|_| panic!("an event within {EVENT_WAIT:?}"))
            .expect("the session streams");
        seen.push(serde_json::from_str::<Value>(&frame.text).unwrap()["params"].clone());
    }
    seen
}

#[cfg(unix)]
/// Waits until `done` holds, for up to [`EVENT_WAIT`].
pub(super) async fn until(what: &str, done: impl Fn() -> bool) {
    let started = std::time::Instant::now();
    while started.elapsed() < EVENT_WAIT {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{what} within {EVENT_WAIT:?}");
}

/// The rows saved for `session`, tool results included.
fn saved(home: &std::path::Path, session: &str) -> Vec<Message> {
    SessionPersistence::new(home).load_session(session).unwrap()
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

/// Returns the text that the call asks for, and offers `todo`'s name.
struct Says;

#[async_trait::async_trait]
impl ToolHandler for Says {
    async fn execute(&self, params: Value) -> Result<String, hermes_core::ToolError> {
        Ok(params["text"].as_str().unwrap_or_default().to_string())
    }

    fn schema(&self) -> hermes_core::ToolSchema {
        Slow.schema()
    }
}

/// The agent knows whether a call failed, and the text a client gets need not show it.
#[tokio::test(flavor = "multi_thread")]
async fn tool_complete_says_whether_the_call_failed() {
    let home = tempfile::tempdir().expect("tempdir");
    let long = json!({"content": "word ".repeat(100), "error": "the disk is full"}).to_string();
    let results = [
        (r#"{"success":false}"#, true),
        (long.as_str(), true),
        (r#"{"result":"3 lines"}"#, false),
    ];
    let calls = results.map(|(text, _)| ("todo".to_string(), json!({"text": text}).to_string()));
    let model = model(vec![Reply::Batch(calls.to_vec()), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    let registry = &chat.gateway_tools().registry;
    let toolset = registry.get_tool("todo").expect("todo").toolset;
    registry.register(
        "todo",
        toolset,
        Says.schema(),
        Arc::new(Says),
        Arc::new(|| true),
        Vec::new(),
        false,
        "says what it is told",
        "",
        None,
    );
    submit(&chat, &conn, &session, "U1", "s-1")
        .await
        .expect("submitted");

    let seen = turn_events(&mut events).await;
    let finished: Vec<_> = seen
        .iter()
        .filter(|e| e["type"] == "tool.complete")
        .map(|e| &e["payload"])
        .collect();
    assert_eq!(finished.len(), results.len(), "{seen:?}");
    for (text, failed) in results {
        let start: String = text.chars().take(17).collect();
        let call = finished
            .iter()
            .find(|call| {
                call["summary"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(&start))
            })
            .unwrap_or_else(|| panic!("no call returned {start}: {finished:?}"));
        assert_eq!(call["is_error"], failed, "{call}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_error_keeps_the_completed_tool_call_for_the_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let todo = json!({"action": "create", "title": "keep this task"}).to_string();
    let model = model(vec![
        Reply::Tool("todo", json!({"action": "list"}).to_string()),
        Reply::ToolWithText("Saving a task.", "todo", todo),
        Reply::Reject,
        Reply::Text("ok"),
    ]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let seen = turn_events(&mut events).await;
    assert_eq!(seen.last().unwrap()["payload"]["status"], "error");
    let results = model.tool_results(2);
    assert_eq!(results.len(), 2);
    let mut rows = saved(home.path(), &session);
    rows.retain(|row| row.role != MessageRole::System);
    let [prompt, first, first_result, second, second_result] = rows.as_slice() else {
        panic!("expected a prompt and 2 completed tool pairs, got {rows:?}");
    };
    assert_eq!(prompt.role, MessageRole::User);
    assert_eq!(prompt.content.as_deref(), Some("U1"));
    assert_eq!(second.content.as_deref(), Some("Saving a task."));
    assert_ne!(first_result.tool_call_id, second_result.tool_call_id);
    for ((call, result), expected) in [(first, first_result), (second, second_result)]
        .into_iter()
        .zip(&results)
    {
        assert_eq!(call.role, MessageRole::Assistant);
        let calls = call.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.name, "todo");
        assert_eq!(result.role, MessageRole::Tool);
        assert_eq!(result.tool_call_id.as_ref(), Some(&calls[0].id));
        assert_eq!(&json!(result.content).to_string(), expected);
    }

    submit(&chat, &conn, &session, "U2", "s-2").await.unwrap();
    let seen = turn_events(&mut events).await;
    assert_eq!(seen.last().unwrap()["payload"]["status"], "complete");
    assert_eq!(model.tool_results(3), results);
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

/// Starting a session opens no sessions database: building the tools would otherwise create its
/// tables and index on the request's worker, waiting up to 30 s on another writer's lock.
#[tokio::test]
async fn a_session_starts_without_opening_the_sessions_database() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    create(&chat, &conn).await;

    assert!(!home.path().join("sessions.db").exists());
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

/// The terminal is offered without `background`, and a background command the model asks for
/// anyway is refused before it runs: nothing in the desktop could list or end it.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_background_command_is_refused_and_not_offered() {
    let home = tempfile::tempdir().unwrap();
    let marker = home.path().join("background-ran");
    let command = format!("sleep 2; touch {}", marker.display());
    let call = json!({"command": command, "background": true}).to_string();
    let model = model(vec![Reply::Tool("terminal", call), Reply::Text("done")]);
    let chat = gateway(home.path(), &model.api);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    turn_events(&mut events).await;

    let result = last_tool_result(&model, 1);
    assert!(result.contains(super::tools::NO_BACKGROUND), "{result}");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!marker.exists(), "the background command ran");
    let requests = model.requests.lock().unwrap();
    let tools = requests[0]["tools"].as_array().unwrap();
    let terminal = tools
        .iter()
        .find(|t| t["function"]["name"] == "terminal")
        .unwrap();
    let parameters = &terminal["function"]["parameters"]["properties"];
    assert!(parameters.get("command").is_some(), "{terminal}");
    assert!(parameters.get("background").is_none(), "{terminal}");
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
    let rows = stop_during_a_call(false).await;
    assert!(!rows.iter().any(|m| m.role == MessageRole::Tool));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forced_stop_keeps_only_the_finished_tool_call() {
    let rows = stop_during_a_call(true).await;
    let calls: Vec<_> = rows
        .iter()
        .flat_map(|row| row.tool_calls.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].function.arguments.contains("first"));
    let results: Vec<_> = rows
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].tool_call_id.as_ref(), Some(&calls[0].id));
    assert_eq!(results[0].content.as_deref(), Some(r#"{"result":"late"}"#));
    let partial = rows.last().unwrap();
    assert_eq!(partial.role, MessageRole::Assistant);
    assert_eq!(partial.content.as_deref(), Some("Next task."));
}

async fn stop_during_a_call(after_completed_call: bool) -> Vec<Message> {
    let home = tempfile::tempdir().unwrap();
    let mut script = Vec::new();
    if after_completed_call {
        script.push(Reply::Tool("todo", r#"{"step":"first"}"#.to_string()));
        script.push(Reply::ToolWithText("Next task.", "todo", "{}".to_string()));
    } else {
        script.push(Reply::Tool("todo", "{}".to_string()));
    }
    script.push(Reply::Text("done"));
    let model = model(script);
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
    if after_completed_call {
        next_event(&mut events, "tool.complete").await;
    }
    let start = next_event(&mut events, "tool.start").await;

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
    saved(home.path(), &session)
}

/// The stoppable terminal offers the schema of the terminal it wraps.
#[test]
fn a_stoppable_tool_offers_its_inner_schema() {
    let stoppable = super::tools::Stoppable {
        inner: Arc::new(Slow),
        stop: InterruptController::new(),
        on_done: None,
    };
    assert_eq!(stoppable.schema().name, Slow.schema().name);
    assert_eq!(stoppable.schema().description, "takes 3 seconds");
}

#[cfg(unix)]
struct SearchGate {
    entered: Arc<std::sync::atomic::AtomicUsize>,
    exited: Arc<std::sync::atomic::AtomicUsize>,
    release: tokio::sync::watch::Sender<bool>,
    done: Arc<tokio::sync::Notify>,
}

#[cfg(unix)]
impl SearchGate {
    async fn wait_entered(&self, expected: usize) {
        let started = Instant::now();
        while self.entered.load(std::sync::atomic::Ordering::Acquire) < expected {
            assert!(started.elapsed() < EVENT_WAIT, "search calls entered");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn release_and_wait(&self) {
        let _ = self.release.send(true);
        let target = self.entered.load(std::sync::atomic::Ordering::Acquire);
        while self.exited.load(std::sync::atomic::Ordering::Acquire) < target {
            let notified = self.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.exited.load(std::sync::atomic::Ordering::Acquire) >= target {
                break;
            }
            tokio::time::timeout(EVENT_WAIT, notified)
                .await
                .expect("slow search exited");
        }
    }
}

#[cfg(unix)]
struct SlowSearch {
    entered: Arc<std::sync::atomic::AtomicUsize>,
    exited: Arc<std::sync::atomic::AtomicUsize>,
    release: tokio::sync::watch::Receiver<bool>,
    done: Arc<tokio::sync::Notify>,
}

#[cfg(unix)]
struct SearchExitGuard {
    exited: Arc<std::sync::atomic::AtomicUsize>,
    done: Arc<tokio::sync::Notify>,
}

#[cfg(unix)]
impl Drop for SearchExitGuard {
    fn drop(&mut self) {
        self.exited
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.done.notify_waiters();
    }
}

#[cfg(unix)]
#[async_trait::async_trait]
impl ToolHandler for SlowSearch {
    async fn execute(&self, _: Value) -> Result<String, hermes_core::ToolError> {
        self.entered
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let _exit = SearchExitGuard {
            exited: Arc::clone(&self.exited),
            done: Arc::clone(&self.done),
        };
        let mut release = self.release.clone();
        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(4)) => {}
            _ = release.wait_for(|done| *done) => {}
        }
        Ok("late-search".to_string())
    }

    fn schema(&self) -> hermes_core::ToolSchema {
        let parameters = hermes_core::JsonSchema::object(Default::default(), Vec::new());
        hermes_core::ToolSchema::new("web_search", "takes 4 seconds", parameters)
    }
}

#[cfg(unix)]
fn install_slow_search(chat: &Chat) -> SearchGate {
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let gate = SearchGate {
        entered: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        exited: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        release: release_tx,
        done: Arc::new(tokio::sync::Notify::new()),
    };
    let handler = SlowSearch {
        entered: Arc::clone(&gate.entered),
        exited: Arc::clone(&gate.exited),
        release: release_rx,
        done: Arc::clone(&gate.done),
    };
    let registry = &chat.gateway_tools().registry;
    let toolset = registry.get_tool("web_search").expect("web_search").toolset;
    registry.register(
        "web_search",
        toolset,
        handler.schema(),
        Arc::new(handler),
        Arc::new(|| true),
        Vec::new(),
        false,
        "takes 4 seconds",
        "",
        None,
    );
    gate
}

#[cfg(unix)]
async fn wait_marker_equals(marker: &std::path::Path, expected: &str) {
    let started = Instant::now();
    loop {
        if tokio::fs::read_to_string(marker)
            .await
            .is_ok_and(|text| text.trim() == expected)
        {
            return;
        }
        assert!(started.elapsed() < EVENT_WAIT, "marker {expected}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
fn active_search_batch(workdir: &std::path::Path, search_count: usize) -> Vec<(String, String)> {
    let command = "printf 'ok\\n' > marker.tmp && mv marker.tmp marker.txt";
    let mut batch = vec![(
        "terminal".to_string(),
        json!({"command": command, "workdir": workdir}).to_string(),
    )];
    for idx in 0..search_count {
        batch.push((
            "web_search".to_string(),
            json!({"query": format!("q-{idx}")}).to_string(),
        ));
    }
    batch
}

#[cfg(unix)]
async fn assert_active_search_stop(search_count: usize) {
    let home = tempfile::tempdir().unwrap();
    let marker = home.path().join("marker.txt");
    let first = model(vec![
        Reply::Batch(active_search_batch(home.path(), search_count)),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &first.api);
    let gate = install_slow_search(&chat);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();

    let mut seen: Vec<Value> = Vec::new();
    while seen.iter().filter(|e| e["type"] == "tool.start").count() < search_count + 1 {
        let frame = tokio::time::timeout(EVENT_WAIT, events.recv())
            .await
            .expect("tool.start events")
            .expect("stream open");
        seen.push(serde_json::from_str::<Value>(&frame.text).unwrap()["params"].clone());
    }
    wait_marker_equals(&marker, "ok").await;
    gate.wait_entered(search_count).await;
    tokio::time::timeout(EVENT_WAIT, chat.gateway_tools().terminal_done.notified())
        .await
        .expect("terminal returned");
    let started = Instant::now();
    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    seen.extend(turn_events(&mut events).await);
    let elapsed = started.elapsed();

    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    assert_eq!(seen.last().unwrap()["payload"]["status"], "interrupted");
    assert_eq!(
        gate.exited.load(std::sync::atomic::Ordering::Acquire),
        gate.entered.load(std::sync::atomic::Ordering::Acquire),
        "web_search must exit before Stop returns"
    );
    assert_paired_active_search_events(&seen, search_count);
    assert_active_search_persisted(home.path(), &session, &marker).await;
    gate.release_and_wait().await;
}

#[cfg(unix)]
fn assert_paired_active_search_events(seen: &[Value], search_count: usize) {
    assert_eq!(
        seen.iter().filter(|e| e["type"] == "tool.start").count(),
        search_count + 1
    );
    let completes: Vec<_> = seen
        .iter()
        .filter(|e| e["type"] == "tool.complete")
        .collect();
    assert_eq!(completes.len(), search_count + 1, "{completes:?}");
    let term_done = completes
        .iter()
        .find(|e| e["payload"]["name"] == "terminal")
        .expect("terminal tool.complete");
    assert_eq!(term_done["payload"]["is_error"], false, "{term_done}");
    let abandoned: Vec<_> = completes
        .iter()
        .filter(|e| e["payload"]["name"] == "web_search")
        .collect();
    assert_eq!(abandoned.len(), search_count);
    assert!(abandoned
        .iter()
        .all(|e| e["payload"]["error"] == "stopped before it finished"));
}

#[cfg(unix)]
async fn assert_active_search_persisted(
    home: &std::path::Path,
    session: &str,
    marker: &std::path::Path,
) {
    let history = saved(home, session);
    let assistant_calls: Vec<_> = history
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .collect();
    assert_eq!(assistant_calls.len(), 1, "{history:?}");
    assert_eq!(assistant_calls[0].id, "call_0_1");
    let tool_rows: Vec<_> = history
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .collect();
    assert_eq!(tool_rows.len(), 1, "{history:?}");
    assert_eq!(tool_rows[0].tool_call_id.as_deref(), Some("call_0_1"));
    assert!(tool_rows[0]
        .content
        .as_deref()
        .unwrap_or_default()
        .contains("[exit code: 0]"));
    let marker_text = tokio::fs::read_to_string(marker).await.unwrap();
    assert_eq!(marker_text.lines().count(), 1, "{marker_text:?}");
    assert_active_search_follow_up(home, session, marker).await;
}

async fn replay_follow_up(home: &std::path::Path, session: &str, reply: &'static str) -> Model {
    let follow_up = model(vec![Reply::Text(reply)]);
    let restarted = gateway(home, &follow_up.api);
    let (conn, mut events) = canonical(2);
    restarted
        .call(&conn, "session.resume", json!({"session_id": session}))
        .await
        .unwrap();
    submit(&restarted, &conn, session, "U2", "s-2")
        .await
        .unwrap();
    turn_events(&mut events).await;
    follow_up
}

fn sent_tool_call_ids(follow_up: &Model) -> Vec<String> {
    follow_up
        .messages(0)
        .into_iter()
        .filter_map(|m| m["tool_calls"].as_array().cloned())
        .flatten()
        .map(|c| c["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[cfg(unix)]
async fn assert_active_search_follow_up(
    home: &std::path::Path,
    session: &str,
    marker: &std::path::Path,
) {
    let follow_up = replay_follow_up(home, session, "after-restart").await;
    assert_eq!(sent_tool_call_ids(&follow_up), ["call_0_1"]);
    let results = follow_up.tool_results(0);
    assert_eq!(results.len(), 1, "{results:?}");
    assert!(results[0].contains("[exit code: 0]"), "{results:?}");
    let marker_after = tokio::fs::read_to_string(marker).await.unwrap();
    assert_eq!(marker_after.lines().count(), 1, "{marker_after:?}");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_active_search_keeps_completed_terminal_call() {
    assert_active_search_stop(1).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_during_many_active_searches_keeps_completed_terminal_call() {
    assert_active_search_stop(8).await;
}

#[cfg(unix)]
async fn assert_both_approval_rows_replayed(home: &std::path::Path, session: &str) {
    let history = saved(home, session);
    let rows: Vec<_> = history
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .collect();
    assert_eq!(rows.len(), 2, "{history:?}");
    let contents: Vec<_> = rows.iter().filter_map(|m| m.content.as_deref()).collect();
    assert!(
        contents.iter().any(|c| c.contains("[exit code: 0]")),
        "{contents:?}"
    );
    assert!(
        contents
            .iter()
            .any(|c| c.contains("ended without a valid answer")
                || *c == super::tools::STOPPED_COMMAND),
        "{contents:?}"
    );
    let follow_up = replay_follow_up(home, session, "after-stop").await;
    assert_eq!(follow_up.tool_results(0).len(), 2);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_at_second_approval_card_keeps_both_calls_and_results() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let guarded = home.path().join("guarded");
    let done_marker = home.path().join("card_marker.txt");
    tokio::fs::write(&guarded, "").await.unwrap();
    tokio::fs::set_permissions(&guarded, std::fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    let cmd1 = "printf 'card-ok\\n' > card_marker.tmp && mv card_marker.tmp card_marker.txt";
    let cmd2 = format!("chmod 777 {} ", guarded.display());
    let batch = vec![
        (
            "terminal".to_string(),
            json!({"command": cmd1, "workdir": home.path()}).to_string(),
        ),
        ("terminal".to_string(), json!({"command": cmd2}).to_string()),
    ];
    let first = model(vec![Reply::Batch(batch), Reply::Text("done")]);
    let chat = gateway(home.path(), &first.api);
    let (mut conn, mut events) = canonical(1);
    conn.origin = Origin::Local;
    conn.host_read = true;
    let session = create(&chat, &conn).await;
    let prompt = json!({
        "session_id": session, "submission_id": "s-1", "text": "U1", "approval_cards": true
    });
    chat.call(&conn, "prompt.submit", prompt).await.unwrap();
    next_event(&mut events, "approval.request").await;
    wait_marker_equals(&done_marker, "card-ok").await;
    tokio::time::timeout(EVENT_WAIT, chat.gateway_tools().terminal_done.notified())
        .await
        .expect("first terminal returned");
    let started = Instant::now();
    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    let end = next_event(&mut events, "message.complete").await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(end["payload"]["status"], "interrupted", "{end}");
    assert_both_approval_rows_replayed(home.path(), &session).await;
}

#[cfg(unix)]
struct MixedSearch {
    slow: SlowSearch,
    fast_done: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl ToolHandler for MixedSearch {
    async fn execute(&self, params: Value) -> Result<String, hermes_core::ToolError> {
        if params.get("query").and_then(Value::as_str) == Some("q-fast") {
            self.fast_done
                .store(true, std::sync::atomic::Ordering::Release);
            return Ok("fast-search-result".to_string());
        }
        self.slow.execute(params).await
    }

    fn schema(&self) -> hermes_core::ToolSchema {
        self.slow.schema()
    }
}

#[cfg(unix)]
fn install_mixed_search(chat: &Chat) -> (SearchGate, Arc<std::sync::atomic::AtomicBool>) {
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let gate = SearchGate {
        entered: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        exited: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        release: release_tx,
        done: Arc::new(tokio::sync::Notify::new()),
    };
    let fast_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handler = MixedSearch {
        slow: SlowSearch {
            entered: Arc::clone(&gate.entered),
            exited: Arc::clone(&gate.exited),
            release: release_rx,
            done: Arc::clone(&gate.done),
        },
        fast_done: Arc::clone(&fast_done),
    };
    let registry = &chat.gateway_tools().registry;
    let toolset = registry.get_tool("web_search").expect("web_search").toolset;
    registry.register(
        "web_search",
        toolset,
        handler.schema(),
        Arc::new(handler),
        Arc::new(|| true),
        Vec::new(),
        false,
        "mixed slow and fast search",
        "",
        None,
    );
    (gate, fast_done)
}

#[cfg(unix)]
fn assert_mixed_search_events(seen: &[Value]) {
    let starts: Vec<_> = seen.iter().filter(|e| e["type"] == "tool.start").collect();
    let completes: Vec<_> = seen
        .iter()
        .filter(|e| e["type"] == "tool.complete")
        .collect();
    assert_eq!((starts.len(), completes.len()), (3, 3), "{seen:?}");
    let id_for = |i: usize| starts[i]["payload"]["tool_id"].as_str().unwrap();
    let prefix = id_for(0).rsplit_once('-').unwrap().0;
    for (idx, suffix) in ["1", "2", "3"].into_iter().enumerate() {
        let id = id_for(idx);
        assert_eq!(id, format!("{prefix}-{suffix}"));
        assert!(!id.contains("call_"), "{id}");
    }
    let complete_for = |id: &str| {
        completes
            .iter()
            .find(|e| e["payload"]["tool_id"] == id)
            .unwrap_or_else(|| panic!("missing tool.complete for {id}: {seen:?}"))
    };
    let term = complete_for(id_for(0));
    assert_eq!(term["payload"]["is_error"], false, "{term}");
    let slow = complete_for(id_for(1));
    assert_eq!(
        slow["payload"]["error"], "stopped before it finished",
        "{slow}"
    );
    let fast = complete_for(id_for(2));
    assert_eq!(fast["payload"]["is_error"], false, "{fast}");
    assert!(
        fast["payload"]["summary"]
            .as_str()
            .unwrap_or_default()
            .contains("fast-search-result"),
        "{fast}"
    );
}

#[cfg(unix)]
async fn assert_mixed_search_persisted(
    home: &std::path::Path,
    session: &str,
    marker: &std::path::Path,
) {
    let history = saved(home, session);
    let ids: Vec<_> = history
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .map(|tc| tc.id.as_str())
        .collect();
    assert_eq!(ids, ["call_0_1", "call_0_3"], "{history:?}");
    let tool_rows: Vec<_> = history
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .collect();
    assert_eq!(tool_rows.len(), 2, "{history:?}");
    let row_for = |id: &str| {
        tool_rows
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some(id))
            .unwrap_or_else(|| panic!("missing tool row for {id}: {tool_rows:?}"))
    };
    assert!(row_for("call_0_1")
        .content
        .as_deref()
        .unwrap_or_default()
        .contains("[exit code: 0]"));
    assert!(row_for("call_0_3")
        .content
        .as_deref()
        .unwrap_or_default()
        .contains("fast-search-result"));
    assert_mixed_search_follow_up(home, session, marker).await;
}

#[cfg(unix)]
async fn assert_mixed_search_follow_up(
    home: &std::path::Path,
    session: &str,
    marker: &std::path::Path,
) {
    let follow_up = replay_follow_up(home, session, "after-mixed-stop").await;
    assert_eq!(sent_tool_call_ids(&follow_up), ["call_0_1", "call_0_3"]);
    assert_eq!(follow_up.tool_results(0).len(), 2);
    assert_eq!(
        tokio::fs::read_to_string(marker)
            .await
            .unwrap()
            .lines()
            .count(),
        1
    );
}

#[cfg(unix)]
fn mixed_search_batch(workdir: &std::path::Path) -> Vec<(String, String)> {
    let cmd = "printf 'ok\\n' > marker.tmp && mv marker.tmp marker.txt";
    vec![
        (
            "terminal".to_string(),
            json!({"command": cmd, "workdir": workdir}).to_string(),
        ),
        (
            "web_search".to_string(),
            json!({"query": "q-slow"}).to_string(),
        ),
        (
            "web_search".to_string(),
            json!({"query": "q-fast"}).to_string(),
        ),
    ]
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_whilst_a_second_search_finishes_first_keeps_each_tool_id() {
    let home = tempfile::tempdir().unwrap();
    let marker = home.path().join("marker.txt");
    let first = model(vec![
        Reply::Batch(mixed_search_batch(home.path())),
        Reply::Text("done"),
    ]);
    let chat = gateway(home.path(), &first.api);
    let (gate, fast_done) = install_mixed_search(&chat);
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let mut seen: Vec<Value> = Vec::new();
    while seen.iter().filter(|e| e["type"] == "tool.start").count() < 3 {
        let frame = tokio::time::timeout(EVENT_WAIT, events.recv())
            .await
            .expect("tool.start")
            .expect("stream open");
        seen.push(serde_json::from_str::<Value>(&frame.text).unwrap()["params"].clone());
    }
    wait_marker_equals(&marker, "ok").await;
    gate.wait_entered(1).await;
    tokio::time::timeout(EVENT_WAIT, chat.gateway_tools().terminal_done.notified())
        .await
        .expect("terminal returned");
    until("fast search finished", || {
        fast_done.load(std::sync::atomic::Ordering::Acquire)
    })
    .await;
    let started = Instant::now();
    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    seen.extend(turn_events(&mut events).await);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(seen.last().unwrap()["payload"]["status"], "interrupted");
    assert_eq!(
        gate.exited.load(std::sync::atomic::Ordering::Acquire),
        gate.entered.load(std::sync::atomic::Ordering::Acquire),
        "web_search must exit before Stop returns"
    );
    assert_mixed_search_events(&seen);
    assert_mixed_search_persisted(home.path(), &session, &marker).await;
    gate.release_and_wait().await;
}

#[tokio::test]
async fn save_failed_turn_keeps_unmatched_leading_break_and_trailing_text() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    let id = create(&chat, &conn).await;
    let turn = Turn {
        chat: Arc::clone(&chat),
        id: id.clone(),
        turn_id: "turn".to_string(),
        slot: None,
        owner: conn.id,
        allow_workspace_instructions: false,
        admission: None,
        receipt: String::new(),
        turn_config: defaults::TurnModelConfig::default(),
    };
    let tools = vec![Message::assistant("Checking."), Message::assistant("")];
    let err = turn
        .save_failed_turn(
            Arc::new(vec![Message::user("hi")]),
            "m".to_string(),
            tools,
            "\n\nTrailing.",
            "interrupted".to_string(),
        )
        .await;
    assert_eq!(err, "interrupted");
    let rows = SessionPersistence::new(home.path())
        .load_session(&id)
        .unwrap();
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[1].content.as_deref(), Some("Checking."));
    assert_eq!(rows[2].role, MessageRole::Assistant);
    assert_eq!(rows[2].content.as_deref().unwrap_or_default(), "");
    assert_eq!(rows[3].content.as_deref(), Some("\n\nTrailing."));
}

struct NotifyTodo {
    entered: Arc<tokio::sync::Notify>,
    inner: hermes_tools::tools::todo::TodoHandler,
}

#[async_trait::async_trait]
impl ToolHandler for NotifyTodo {
    async fn execute(&self, params: Value) -> Result<String, hermes_core::ToolError> {
        self.entered.notify_one();
        self.inner.execute(params).await
    }

    fn schema(&self) -> hermes_core::ToolSchema {
        self.inner.schema()
    }
}

fn install_notify_todo(chat: &Chat, todos_path: std::path::PathBuf) -> Arc<tokio::sync::Notify> {
    let entered = Arc::new(tokio::sync::Notify::new());
    let backend = Arc::new(hermes_tools::backends::todo::FileTodoBackend::new(
        todos_path,
    ));
    let handler = NotifyTodo {
        entered: Arc::clone(&entered),
        inner: hermes_tools::tools::todo::TodoHandler::new(backend),
    };
    let registry = &chat.gateway_tools().registry;
    let toolset = registry.get_tool("todo").expect("todo").toolset;
    registry.register(
        "todo",
        toolset,
        handler.schema(),
        Arc::new(handler),
        Arc::new(|| true),
        Vec::new(),
        false,
        "real todo with entry signal",
        "",
        None,
    );
    entered
}

async fn assert_todo_kept_and_replayed(
    home: &std::path::Path,
    todos_path: &std::path::Path,
    session: &str,
) {
    let text = tokio::fs::read_to_string(todos_path).await.unwrap();
    let items: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(items.as_array().unwrap().len(), 1, "{text}");
    assert_eq!(items[0]["title"], "kept-item");
    let history = saved(home, session);
    assert!(history
        .iter()
        .any(|m| m.role == MessageRole::Tool && m.tool_call_id.as_deref() == Some("call_0_1")));
    let follow_up = replay_follow_up(home, session, "after-todo-stop").await;
    assert_eq!(sent_tool_call_ids(&follow_up), ["call_0_1"]);
    assert_eq!(follow_up.tool_results(0).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_whilst_a_real_todo_holds_the_lock_waits_and_keeps_the_item() {
    let home = tempfile::tempdir().unwrap();
    let todos_path = home.path().join("todos.json");
    let lock_target = hermes_config::resolve_symlink_target(&todos_path);
    let guard = tokio::task::spawn_blocking(move || {
        hermes_config::loader::lock_for_update(&lock_target).unwrap()
    })
    .await
    .unwrap();
    let todo_call = vec![(
        "todo".to_string(),
        r#"{"action":"create","title":"kept-item"}"#.to_string(),
    )];
    let first = model(vec![Reply::Batch(todo_call), Reply::Text("done")]);
    let chat = gateway(home.path(), &first.api);
    let entered = install_notify_todo(&chat, todos_path.clone());
    let (conn, mut events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-todo")
        .await
        .unwrap();
    tokio::time::timeout(EVENT_WAIT, entered.notified())
        .await
        .expect("todo handler entered");
    tokio::time::sleep(Duration::from_millis(80)).await;
    let started = Instant::now();
    chat.call(&conn, "session.interrupt", json!({"session_id": session}))
        .await
        .unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1300)).await;
        drop(guard);
    });
    let seen = turn_events(&mut events).await;
    let elapsed = started.elapsed();
    release.await.unwrap();
    assert!(elapsed >= Duration::from_millis(1200), "{elapsed:?}");
    assert_eq!(seen.last().unwrap()["payload"]["status"], "interrupted");
    assert_todo_kept_and_replayed(home.path(), &todos_path, &session).await;
}

fn db_message_rows(home: &std::path::Path) -> Vec<(i64, String, String, Option<String>)> {
    let conn = rusqlite::Connection::open(home.join("sessions.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT id, session_id, role, content FROM messages ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn local_canonical(id: u64) -> (Conn, UnboundedReceiver<Outgoing>) {
    let (mut conn, events) = canonical(id);
    conn.origin = Origin::Local;
    conn.host_read = true;
    (conn, events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_upgrade_desktop_session_keeps_original_rows_across_turns_and_stop() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let seed = hermes_agent::AgentResult {
        messages: vec![
            Message::system("v0.25.11 prompt"),
            Message::user("upgrade101"),
            Message::assistant("Checked upgrade101"),
        ],
        ..Default::default()
    };
    store
        .persist_agent_result("desk-1", &seed, Some("local:m"), Some("desktop"))
        .unwrap();
    let saved = db_message_rows(home.path());
    let script = model(vec![
        Reply::Text("Checked return102"),
        Reply::Stall("Working cancel104"),
        Reply::Text("Checked health108"),
    ]);
    let chat = gateway(home.path(), &script.api);
    let (conn, mut events) = local_canonical(1);
    chat.call(&conn, "session.resume", json!({"session_id": "desk-1"}))
        .await
        .unwrap();
    submit(&chat, &conn, "desk-1", "return102", "s-102")
        .await
        .unwrap();
    turn_events(&mut events).await;
    submit(&chat, &conn, "desk-1", "cancel104", "s-104")
        .await
        .unwrap();
    next_event(&mut events, "message.delta").await;
    chat.call(&conn, "session.interrupt", json!({"session_id": "desk-1"}))
        .await
        .unwrap();
    turn_events(&mut events).await;
    submit(&chat, &conn, "desk-1", "health108", "s-108")
        .await
        .unwrap();
    turn_events(&mut events).await;
    let after = db_message_rows(home.path());
    assert_eq!(&after[..saved.len()], saved.as_slice());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restricted_caller_does_not_hydrate_pinned_desktop_prompt() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let seed = hermes_agent::AgentResult {
        messages: vec![
            Message::system("secret workspace prompt"),
            Message::user("upgrade101"),
            Message::assistant("Checked upgrade101"),
        ],
        ..Default::default()
    };
    store
        .persist_agent_result("desk-1", &seed, Some("local:m"), Some("desktop"))
        .unwrap();
    let script = model(vec![Reply::Text("ok")]);
    let chat = gateway(home.path(), &script.api);
    let (conn, mut events) = canonical(1);
    chat.call(&conn, "session.resume", json!({"session_id": "desk-1"}))
        .await
        .unwrap();
    submit(&chat, &conn, "desk-1", "check", "s-rest")
        .await
        .unwrap();
    turn_events(&mut events).await;
    let sent = script.messages(0);
    assert_ne!(sent[0]["content"], "secret workspace prompt");
    assert_eq!(
        store.get_system_prompt("desk-1").unwrap().as_deref(),
        Some("secret workspace prompt")
    );
}
