// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A connection that drops part-way through a streamed reply, from a local server to each kind
//! of caller.

use std::sync::atomic::AtomicUsize;

use hermes_core::JsonSchema;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;

/// 1 connection of the server: the events it sends, and how the reply then ends.
struct Served {
    events: Vec<Value>,
    /// Sends `[DONE]`.
    done: bool,
    /// Ends the HTTP body properly.
    whole: bool,
}

fn text(content: &str) -> Value {
    json!({"choices": [{"delta": {"content": content}}]})
}

fn call(arguments: &str) -> Value {
    call_to("count", arguments)
}

fn call_to(tool: &str, arguments: &str) -> Value {
    json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call-1",
        "function": {"name": tool, "arguments": arguments}}]}}]})
}

fn finish(reason: &str) -> Value {
    json!({"choices": [{"delta": {}, "finish_reason": reason}]})
}

fn whole(mut events: Vec<Value>, reason: &str) -> Served {
    events.push(finish(reason));
    Served {
        events,
        done: true,
        whole: true,
    }
}

fn dropped(events: Vec<Value>) -> Served {
    Served {
        events,
        done: false,
        whole: false,
    }
}

/// A reply whose early end is no HTTP error, as when the server's body has no length.
fn cut_short(events: Vec<Value>) -> Served {
    Served {
        events,
        done: false,
        whole: true,
    }
}

/// Serves `script` in order and counts the requests.
async fn server(script: Vec<Served>) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    tokio::spawn(async move {
        for served in script {
            let (mut socket, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            let mut request = Vec::new();
            loop {
                let mut buffer = [0u8; 8192];
                let read = socket.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..read]);
                let seen = String::from_utf8_lossy(&request).to_lowercase();
                let whole = seen.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head.split_once("content-length: ").map(|(_, rest)| rest);
                    let length = length.and_then(|rest| rest.lines().next()?.parse().ok());
                    body.len() >= length.unwrap_or(0)
                });
                if whole || read == 0 {
                    break;
                }
            }
            let mut reply = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                 connection: close\r\ntransfer-encoding: chunked\r\n\r\n"
                .to_string();
            let mut events: Vec<_> = served.events.iter().map(Value::to_string).collect();
            if served.done {
                events.push("[DONE]".into());
            }
            for event in events {
                let event = format!("data: {event}\n\n");
                reply.push_str(&format!("{:x}\r\n{event}\r\n", event.len()));
            }
            if served.whole {
                reply.push_str("0\r\n\r\n");
            }
            // Without its last chunk the reply is cut off when the connection closes.
            socket.write_all(reply.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    (url, requests)
}

struct Ran {
    result: Result<AgentResult, AgentError>,
    /// The text on the caller's screen at the end.
    screen: String,
    requests: usize,
    tool_runs: usize,
    notices: Vec<String>,
}

impl Ran {
    fn reply(&self) -> Option<&str> {
        let result = self.result.as_ref().ok()?;
        result.messages.last()?.content.as_deref()
    }
}

async fn run(streamed_text: StreamedText, script: Vec<Served>) -> Ran {
    let (url, requests) = server(script).await;
    let home = tempfile::tempdir().unwrap();
    let config = AgentConfig {
        hermes_home: Some(home.path().to_string_lossy().into_owned()),
        isolated: true,
        stream_read_max_retries: 1,
        ..AgentConfig::default()
    };
    let tool_runs = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    for tool in ["count", "todo"] {
        let ran = tool_runs.clone();
        registry.register(
            tool,
            ToolSchema::new(tool, "Counts its runs", JsonSchema::new("object")),
            Arc::new(move |_| {
                ran.fetch_add(1, Ordering::SeqCst);
                Ok("counted".into())
            }),
        );
    }
    let notices = Arc::new(Mutex::new(Vec::new()));
    let heard = notices.clone();
    let provider = Arc::new(GenericProvider::new(url, "fixture-key", "fixture-model"));
    let agent =
        AgentLoop::new(config, Arc::new(registry), provider).with_callbacks(AgentCallbacks {
            streamed_text,
            status_callback: Some(Arc::new(move |_, message| {
                heard.lock().unwrap().push(message.to_string());
            })),
            ..AgentCallbacks::default()
        });
    let screen = Arc::new(Mutex::new(String::new()));
    let sink = screen.clone();
    let on_chunk = move |chunk: StreamChunk| {
        let Some(delta) = chunk.delta else { return };
        let mut screen = sink.lock().unwrap();
        if let Some(chars) = delta.extra.as_ref().and_then(|e| e["chars"].as_u64()) {
            assert_eq!(streamed_text, StreamedText::CanWithdraw);
            assert!(chars > 0, "nothing was shown");
            for _ in 0..chars {
                screen.pop().expect("only shown text is withdrawn");
            }
        }
        screen.push_str(&delta.content.unwrap_or_default());
    };
    let result = agent
        .run_stream(vec![Message::user("hi")], None, Some(Box::new(on_chunk)))
        .await;
    let screen = screen.lock().unwrap().clone();
    let notices = notices.lock().unwrap().clone();
    Ran {
        result,
        screen,
        requests: requests.load(Ordering::SeqCst),
        tool_runs: tool_runs.load(Ordering::SeqCst),
        notices,
    }
}

#[tokio::test]
async fn a_dropped_reply_is_withdrawn_and_started_again() {
    for (streamed_text, screen) in [
        (StreamedText::CanWithdraw, "Whole reply"),
        // The preview stops where it was, and the caller sends the finished reply.
        (StreamedText::RepeatedAtEnd, "Half é"),
    ] {
        let ran = run(
            streamed_text,
            vec![
                dropped(vec![text("Half"), text(" é")]),
                whole(vec![text("Whole"), text(" reply")], "stop"),
            ],
        )
        .await;
        assert_eq!(ran.reply(), Some("Whole reply"), "{:?}", ran.result);
        assert_eq!(ran.screen, screen);
        assert_eq!(ran.requests, 2);
        let notice =
            "Connection dropped part-way through the reply; starting it again (attempt 2/2)";
        assert!(ran.notices.iter().any(|n| n == notice), "{:?}", ran.notices);
    }
}

#[tokio::test]
async fn text_that_cannot_be_taken_back_is_not_followed_by_another_reply() {
    for shown in [vec![text("Half")], vec![text("Half"), call("{\"a\"")]] {
        let script = vec![dropped(shown), whole(vec![text("Whole")], "stop")];
        let ran = run(StreamedText::default(), script).await;
        assert!(ran.result.is_err());
        assert_eq!(ran.screen, "Half");
        assert_eq!(ran.requests, 1);
    }
}

#[tokio::test]
async fn a_reply_that_keeps_dropping_ends_at_the_retry_allowance() {
    let script = vec![
        dropped(vec![text("One")]),
        dropped(vec![text("Two")]),
        whole(vec![text("Three")], "stop"),
    ];
    let ran = run(StreamedText::CanWithdraw, script).await;
    assert!(ran.result.is_err());
    assert_eq!(ran.requests, 2);
    assert_eq!(ran.screen, "Two");
}

#[tokio::test]
async fn a_tool_call_from_a_dropped_reply_runs_only_when_the_reply_is_whole() {
    let script = vec![
        dropped(vec![text("Counting."), call("{}")]),
        whole(vec![text("Counting."), call("{}")], "tool_calls"),
        // The tool has run by now. Only the reply after it is sent again.
        dropped(vec![text("Do")]),
        whole(vec![text("Done.")], "stop"),
    ];
    let ran = run(StreamedText::CanWithdraw, script).await;
    assert_eq!(ran.reply(), Some("Done."), "{:?}", ran.result);
    assert_eq!(ran.tool_runs, 1);
    assert_eq!(ran.requests, 4);
    assert_eq!(ran.screen, "Counting.\n\nDone.");
}

#[tokio::test]
async fn a_drop_after_the_reply_ended_is_not_paid_for_twice() {
    let script = vec![
        dropped(vec![text("Counting."), call("{}"), finish("tool_calls")]),
        dropped(vec![text("Done."), finish("stop")]),
        whole(vec![text("Again")], "stop"),
    ];
    let ran = run(StreamedText::CanWithdraw, script).await;
    assert_eq!(ran.reply(), Some("Done."), "{:?}", ran.result);
    assert_eq!(ran.tool_runs, 1);
    assert_eq!(ran.requests, 2);
    assert_eq!(ran.screen, "Counting.\n\nDone.");
}

#[tokio::test]
async fn a_tool_never_runs_on_arguments_that_were_cut_off() {
    let script = vec![
        cut_short(vec![text("Counting."), call("{\"a\": \"tru")]),
        whole(
            vec![text("Counting."), call("{\"a\": \"true\"}")],
            "tool_calls",
        ),
        whole(vec![text("Done.")], "stop"),
    ];
    let ran = run(StreamedText::CanWithdraw, script).await;
    assert_eq!(ran.reply(), Some("Done."), "{:?}", ran.result);
    assert_eq!(ran.tool_runs, 1);
    assert_eq!(ran.requests, 3);
    assert_eq!(ran.screen, "Counting.\n\nDone.");
}

/// Some providers send neither a finish reason nor `[DONE]`.
#[tokio::test]
async fn a_reply_without_any_end_marker_stands_when_its_calls_are_whole() {
    let script = vec![
        cut_short(vec![text("Counting."), call("{}")]),
        cut_short(vec![text("Done.")]),
    ];
    let ran = run(StreamedText::CanWithdraw, script).await;
    assert_eq!(ran.reply(), Some("Done."), "{:?}", ran.result);
    assert_eq!(ran.tool_runs, 1);
    assert_eq!(ran.requests, 2);
}

/// Replies after a housekeeping call are muted, so a drop in one takes nothing back.
#[tokio::test]
async fn a_drop_in_a_muted_reply_withdraws_nothing() {
    for streamed_text in [StreamedText::CanWithdraw, StreamedText::RepeatedAtEnd] {
        let script = vec![
            whole(vec![text("Noting."), call_to("todo", "{}")], "tool_calls"),
            dropped(vec![text("Coun")]),
            whole(vec![text("Counting."), call("{}")], "tool_calls"),
            whole(vec![text("Done.")], "stop"),
        ];
        let ran = run(streamed_text, script).await;
        assert_eq!(ran.reply(), Some("Done."), "{:?}", ran.result);
        assert_eq!(ran.requests, 4);
        assert_eq!(ran.screen, "Noting.\n\nDone.");
    }
}

/// The caller's own scrubber still holds the tag's text when the connection drops, and would take
/// it for the start of the next reply.
#[tokio::test]
async fn text_held_back_from_a_dropped_reply_does_not_reach_the_next_one() {
    let script = vec![
        dropped(vec![text("The tag `<memory-context>"), text("<")]),
        whole(vec![text("\nWhole reply")], "stop"),
    ];
    let ran = run(StreamedText::CanWithdraw, script).await;
    assert_eq!(ran.requests, 2);
    assert_eq!(ran.screen, "\nWhole reply");
}

/// What a session with a spending limit is charged for 1 run, and how much of it is an estimate.
async fn spent(script: Vec<Served>) -> (f64, f64) {
    let (url, _) = server(script).await;
    let home = tempfile::tempdir().unwrap();
    let config = AgentConfig {
        hermes_home: Some(home.path().to_string_lossy().into_owned()),
        isolated: true,
        model: "anthropic:claude-haiku-5-5".into(),
        session_id: Some("fixture".into()),
        max_cost_usd: Some(1.0),
        ..AgentConfig::default()
    };
    let provider = Arc::new(GenericProvider::new(url, "fixture-key", "claude-haiku-5-5"));
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider)
        .with_session_budget_root(home.path().into());
    let messages = vec![Message::user("word ".repeat(4_000))];
    let result = agent.run_stream(messages, None, Some(Box::new(|_| {})));
    assert!(result.await.is_ok());
    let saved = crate::SessionPersistence::new(home.path())
        .session_spend_usd("fixture")
        .unwrap();
    // The run counts reported usage itself, so only an estimate is added here.
    (saved, agent.session_spent_usd())
}

#[tokio::test]
async fn a_reply_cut_off_before_its_usage_is_charged_an_estimate() {
    let done = || vec![text("Done."), finish("stop")];
    let usage = |prompt: u64| {
        json!({"choices": [], "usage": {"prompt_tokens": prompt, "completion_tokens": 1,
            "total_tokens": prompt + 1}})
    };
    // About 5,000 tokens were sent.
    let (estimate, estimated) = spent(vec![dropped(done())]).await;
    assert!(
        (estimate - estimated).abs() < 1e-9,
        "{estimate} {estimated}"
    );
    let (few, few_estimated) = spent(vec![dropped([done(), vec![usage(10)]].concat())]).await;
    let (many, many_estimated) =
        spent(vec![dropped([done(), vec![usage(100_000)]].concat())]).await;
    assert!(
        0.0 < few && few < estimate && estimate < many,
        "{few} {estimate} {many}"
    );
    assert_eq!((few_estimated, many_estimated), (0.0, 0.0));
    // A provider that reports no usage is charged as before.
    let unreported = spent(vec![whole(vec![text("Done.")], "stop")]).await;
    assert_eq!(unreported, (0.0, 0.0));
}
