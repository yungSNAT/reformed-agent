// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A reply that was already running when its chat opened shows from its first word.

use serde_json::Value;
use serde_json::json;

use crate::markdown::MAX_INPUT_BYTES;
use crate::rpc::GatewayNotification;
use crate::sessions::MessageStatus;
use crate::sessions::SessionHistory;
use crate::sessions::StreamAccumulator;
use crate::sessions::StreamEvent;
use crate::sessions::parse_session_history;

use super::RepliesSoFar;

const REPLY: &str = "adm-9";

/// A chat that has replied `text` so far, opened by this app.
fn opened(text: &str) -> (SessionHistory, StreamAccumulator, RepliesSoFar) {
    let started = json!({
        "status": "started", "admission_id": REPLY, "input_id": "i1", "text": "go",
        "prompt_message_id": 7, "streamed_text": text
    });
    let queued =
        json!({ "status": "queued", "admission_id": "a2", "text": "next", "streamed_text": "no" });
    let history = parse_session_history(
        "s1",
        json!({
            "running": true,
            "messages": [{ "id": 7, "role": "user", "content": "go" }],
            "pending": [started, queued]
        }),
    )
    .expect("a running chat");
    let so_far = RepliesSoFar::default();
    so_far.note(&history);
    let stream = StreamAccumulator::for_connection("epoch".to_owned(), so_far.clone());
    (history, stream, so_far)
}

fn event(kind: &str, payload: Value) -> GatewayNotification {
    serde_json::from_value(json!({
        "type": kind, "session_id": "s1", "admission_id": REPLY, "payload": payload
    }))
    .expect("a notification")
}

/// The text that the page draws after a piece of the reply, or nothing if it has that piece.
fn piece(stream: &mut StreamAccumulator, offset: Option<u64>, text: &str) -> Option<String> {
    let payload = json!({ "text": text, "offset": offset });
    match stream.translate(&event("message.delta", payload))? {
        StreamEvent::MessageDelta { blocks, .. } => Some(shown(&json!(blocks))),
        other => panic!("not a piece of a reply: {other:?}"),
    }
}

fn drawn(stream: &mut StreamAccumulator, offset: Option<u64>, text: &str) -> String {
    piece(stream, offset, text).expect("a new piece")
}

fn shown(blocks: &Value) -> String {
    match blocks {
        Value::Array(parts) => parts.iter().map(shown).collect(),
        Value::Object(parts) => parts
            .iter()
            .filter(|(name, _)| {
                matches!(name.as_str(), "text" | "content" | "children" | "inlines")
            })
            .map(|(_, part)| shown(part))
            .collect(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

fn finished(stream: &mut StreamAccumulator, text: &str) -> String {
    match stream.translate(&event("message.complete", json!({ "text": text }))) {
        Some(StreamEvent::MessageComplete { content, .. }) => content,
        other => panic!("not the end of a reply: {other:?}"),
    }
}

#[test]
fn a_chat_that_replies_opens_with_what_it_says_so_far() {
    let (history, ..) = opened("**One** two");
    let rows: Vec<_> = history
        .messages
        .iter()
        .map(|row| (row.id.as_str(), row.content.as_str(), row.status))
        .collect();
    assert_eq!(
        rows,
        [
            ("msg-0", "go", MessageStatus::Complete),
            (REPLY, "**One** two", MessageStatus::Streaming),
            ("user-a2", "next", MessageStatus::Queued),
        ]
    );
    assert_eq!(shown(&json!(history.messages[1].blocks)), "One two");
    assert_eq!(opened(" \n").0.messages.len(), 2, "nothing said yet");
}

#[test]
fn later_pieces_join_the_start_wherever_the_stream_picked_the_reply_up() {
    // The stream went on from the end of the start.
    let (_, mut stream, _) = opened("a😀b");
    assert_eq!(drawn(&mut stream, Some(4), "c"), "a😀bc");
    assert_eq!(drawn(&mut stream, Some(5), "d"), "a😀bcd");
    // Pieces that the start already holds arrive after it.
    let (_, mut stream, _) = opened("a😀b");
    assert_eq!(piece(&mut stream, Some(1), "😀"), None);
    assert_eq!(piece(&mut stream, Some(3), "b"), None);
    assert_eq!(drawn(&mut stream, Some(4), "c"), "a😀bc");
    // The start arrives after the first pieces.
    let (history, mut stream, so_far) = opened("a😀b");
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(4), "c"), "c");
    so_far.note(&history);
    assert_eq!(drawn(&mut stream, Some(5), "d"), "a😀bcd");
    // It holds only the first of them.
    let (history, mut stream, so_far) = opened("a😀b");
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(3), "b"), "b");
    assert_eq!(drawn(&mut stream, Some(4), "c"), "bc");
    so_far.note(&history);
    assert_eq!(drawn(&mut stream, Some(5), "d"), "a😀bcd");
    // It holds all of them, and one that is still on its way.
    let (history, mut stream, so_far) = opened("a😀bcd");
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(3), "b"), "b");
    so_far.note(&history);
    assert_eq!(piece(&mut stream, Some(4), "c"), None);
    assert_eq!(piece(&mut stream, Some(5), "d"), None);
    assert_eq!(drawn(&mut stream, Some(6), "e"), "a😀bcde");
}

#[test]
fn a_start_that_arrives_after_the_last_piece_still_counts() {
    let (history, mut stream, so_far) = opened("First part. ");
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(12), "Last part."), "Last part.");
    so_far.note(&history);
    assert_eq!(
        finished(&mut stream, "Last part."),
        "First part. Last part."
    );
}

#[test]
fn a_reply_past_the_limit_keeps_only_its_beginning() {
    let text = "a".repeat(MAX_INPUT_BYTES);
    let past = MAX_INPUT_BYTES as u64 + 9;
    // The stream has the reply from its first word, and the person opens the chat again.
    let (history, mut stream, so_far) = opened(&text);
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(0), &text).len(), text.len());
    so_far.note(&history);
    assert_eq!(drawn(&mut stream, Some(past), "z"), text);
    // The stream joined the reply only after the limit.
    let (history, mut stream, so_far) = opened(&text);
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(past), "z"), "z");
    so_far.note(&history);
    assert_eq!(finished(&mut stream, ""), text);
}

#[test]
fn a_stream_that_has_the_whole_reply_ignores_the_start() {
    let (history, mut stream, so_far) = opened("One");
    assert_ne!(so_far.finish(REPLY, None), "");
    assert_eq!(drawn(&mut stream, Some(0), "One"), "One");
    so_far.note(&history);
    assert_eq!(drawn(&mut stream, Some(3), " two"), "One two");
    let (_, mut stream, _) = opened("One");
    assert_eq!(
        drawn(&mut stream, None, "two"),
        "two",
        "nothing says where it goes"
    );
}

#[test]
fn a_reply_that_ends_without_another_piece_keeps_its_start() {
    let (_, mut stream, so_far) = opened("First part. Last part.");
    assert_eq!(
        finished(&mut stream, "Last part."),
        "First part. Last part."
    );
    assert_eq!(so_far.finish(REPLY, None), "", "used once");
}
