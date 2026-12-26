// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Instant;

use serde_json::json;

use super::*;

const DELAY: Duration = Duration::from_millis(50);

fn message(
    user: Option<i64>,
    sender_chat: Option<i64>,
    thread: Option<i64>,
    text: &str,
) -> IncomingMessage {
    let update = serde_json::from_value(json!({
        "update_id": 1,
        "message": {
            "message_id": 1,
            "message_thread_id": thread,
            "chat": {"id": -100500, "type": "supergroup"},
            "from": user.map(|id| json!({"id": id, "is_bot": false})),
            "sender_chat": sender_chat.map(|id| json!({"id": id, "type": "channel"})),
            "text": text
        }
    }))
    .expect("valid update");
    TelegramAdapter::parse_update(&update).expect("parsed message")
}

fn texts(messages: Vec<IncomingMessage>) -> Vec<String> {
    messages.into_iter().filter_map(|msg| msg.text).collect()
}

fn batched(messages: impl IntoIterator<Item = IncomingMessage>) -> Vec<String> {
    let now = Instant::now();
    let mut batcher = TelegramTextBatcher::new(DELAY);
    for message in messages {
        batcher.enqueue_at(message, now);
    }
    texts(batcher.drain_ready_at(now + DELAY))
}

#[test]
fn sender_chats_are_batched_apart_with_or_without_a_shared_user() {
    for user in [None, Some(136817688)] {
        assert_eq!(
            batched([
                message(user, Some(-100111), None, "a1"),
                message(user, Some(-100222), None, "b1"),
                message(user, Some(-100111), None, "a2"),
            ]),
            ["a1\na2", "b1"]
        );
    }
}

#[test]
fn a_user_and_a_sender_chat_with_the_same_id_are_batched_apart() {
    assert_eq!(
        batched([
            message(Some(42), None, None, "user"),
            message(None, Some(42), None, "chat"),
            message(Some(42), Some(42), None, "both"),
        ]),
        ["user", "chat", "both"]
    );
}

#[test]
fn threads_of_one_sender_are_batched_apart() {
    assert_eq!(
        batched([
            message(Some(42), None, Some(8), "part one"),
            message(Some(42), None, Some(9), "other topic"),
            message(Some(42), None, None, "no topic"),
            message(Some(42), None, Some(8), "part two"),
        ]),
        ["part one\npart two", "other topic", "no topic"]
    );
}

#[test]
fn batches_ready_together_keep_the_order_of_their_first_messages() {
    let now = Instant::now();
    let mut batcher = TelegramTextBatcher::new(DELAY);
    for (user, text, after) in [
        (5, "5", 0),
        (1, "1", 0),
        (9, "9", 0),
        (3, "3", 0),
        (5, "5 again", 10),
    ] {
        batcher.enqueue_at(
            message(Some(user), None, None, text),
            now + Duration::from_millis(after),
        );
    }
    assert_eq!(
        texts(batcher.drain_ready_at(now + Duration::from_millis(60))),
        ["5\n5 again", "1", "9", "3"]
    );
}

#[test]
fn a_later_part_keeps_only_its_own_batch_waiting() {
    let now = Instant::now();
    let later = now + Duration::from_millis(10);
    let mut batcher = TelegramTextBatcher::new(DELAY);
    batcher.enqueue_at(message(Some(42), None, None, "part one"), now);
    batcher.enqueue_at(message(Some(7), None, None, "other user"), now);
    batcher.enqueue_at(message(Some(42), None, None, "part two"), later);

    assert_eq!(texts(batcher.drain_ready_at(now + DELAY)), ["other user"]);
    assert_eq!(batcher.pending_len(), 1);
    assert_eq!(
        texts(batcher.drain_ready_at(later + DELAY)),
        ["part one\npart two"]
    );
    assert_eq!(batcher.pending_len(), 0);
}

#[test]
fn only_messages_with_a_known_sender_are_batched() {
    let batches =
        |user, sender_chat| telegram_should_batch_text(&message(user, sender_chat, None, "text"));
    assert!(batches(Some(42), None));
    assert!(batches(None, Some(-100111)));
    assert!(!batches(None, None));
    assert!(!batches(None, Some(0)));
}
