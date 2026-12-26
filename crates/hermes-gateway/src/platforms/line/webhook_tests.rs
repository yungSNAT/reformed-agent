// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use serde_json::json;

use super::sign_line;
use crate::platforms::line::webhook::{
    parse_line_events, strip_markdown_preserving_urls, validate_image_url, verify_line_signature,
};

#[test]
fn line_signature_and_markdown_stripping_match_protocol() {
    let body = br#"{"events":[]}"#;
    let sig = sign_line("line-secret", body);
    assert!(verify_line_signature(body, Some(&sig), "line-secret"));
    assert!(!verify_line_signature(body, Some("wrong"), "line-secret"));
    assert!(!verify_line_signature(
        body,
        Some(&"a".repeat(65)),
        "line-secret"
    ));
    assert!(!verify_line_signature(body, Some("!!!"), "line-secret"));
    assert!(!verify_line_signature(body, None, "line-secret"));
    assert!(!verify_line_signature(body, Some(&sig), "   "));

    assert_eq!(strip_markdown_preserving_urls(""), "");
    let md = "## Title\n**bold** `**code**` [Docs](https://line.example.test)\n- item\n```rs\n# keep\n- keep\n**keep**\n```";
    let plain = strip_markdown_preserving_urls(md);
    assert!(plain.contains("Title") && plain.contains("bold") && plain.contains("**code**"));
    assert!(plain.contains("Docs (https://line.example.test)") && plain.contains("• item"));
    assert!(plain.contains("# keep\n- keep\n**keep**"));
    assert!(!plain.contains("```") && !plain.contains('\x00'));
    let bomb = "`AAA` `\x00\x020;\x00\x020;` `\x00\x01`";
    let safe = strip_markdown_preserving_urls(bomb);
    assert_eq!(safe, "AAA \x00\x020;\x00\x020; \x00\x01");
}

#[test]
fn markdown_stripping_keeps_one_line_code_and_link_addresses() {
    for (markdown, plain) in [
        ("```hello```", "hello"),
        ("run ```ls -l``` now", "run ls -l now"),
        (
            "[**Search**](https://line.example.test/?q=**rust**)",
            "Search (https://line.example.test/?q=**rust**)",
        ),
    ] {
        assert_eq!(strip_markdown_preserving_urls(markdown), plain);
    }
}

#[test]
fn line_event_parsing_covers_user_group_room_postback_and_rejects_unknown() {
    let payload = json!({
        "events": [
            {"type": "message", "mode": "active", "replyToken": "rt-1", "source": {"type": "user", "userId": "U1"},
             "message": {"id": "m1", "type": "text", "text": "hello"}},
            {"type": "message", "replyToken": "rt-2", "source": {"type": "group", "groupId": "C1", "userId": "U2"},
             "message": {"id": "m2", "type": "text", "text": "group hi"}},
            {"type": "postback", "webhookEventId": "ev-3",
             "source": {"type": "room", "roomId": "R1", "userId": "U3"},
             "postback": {"data": "action=fetch"}},
            {"type": "message", "source": {"type": "group", "groupId": "C1"},
             "message": {"type": "text", "text": "missing sender"}},
            {"type": "message", "source": {"type": "bot", "userId": "U9"},
             "message": {"id": "m9", "type": "text", "text": "unknown source"}},
            {"type": "message", "source": {"type": "user", "userId": "U1"},
             "message": {"id": "m4", "type": "sticker"}},
            {"type": "message", "mode": "standby", "source": {"type": "user", "userId": "U1"},
             "message": {"id": "m5", "type": "text", "text": "standby"}},
            {"type": "follow", "source": {"type": "user", "userId": "U1"}}
        ]
    });
    let events = parse_line_events(&payload);
    assert_eq!(events.len(), 3);
    assert_eq!(
        (
            events[0].incoming.chat_id.as_str(),
            events[0].incoming.is_dm
        ),
        ("U1", true)
    );
    assert_eq!(events[0].reply_token.as_deref(), Some("rt-1"));
    assert_eq!(
        (
            events[1].incoming.chat_id.as_str(),
            events[1].incoming.is_dm
        ),
        ("C1", false)
    );
    assert_eq!(
        (
            events[2].incoming.chat_id.as_str(),
            events[2].incoming.text.as_str()
        ),
        ("R1", "action=fetch")
    );
    assert!(parse_line_events(&json!({})).is_empty());
}

#[test]
fn signed_payload_accepts_one_mib_and_rejects_one_extra_byte() {
    let adapter = super::fixture_line_adapter("http://127.0.0.1:9".into());
    let mut body = b"{}".to_vec();
    body.resize(1 << 20, b' ');
    let sig = sign_line("line-fixture-secret", &body);
    adapter
        .verify_and_parse_webhook(&body, Some(&sig))
        .expect("one MiB");
    body.push(b' ');
    let error = adapter
        .verify_and_parse_webhook(&body, Some(&sig))
        .expect_err("over limit");
    assert!(error.to_string().contains("exceeds maximum size"));
}

#[test]
fn images_require_https_and_reject_user_information() {
    for url in [
        "https://user@media.example.test/photo.jpg",
        "https://:p@media.example.test/photo.jpg",
        "https://media.example.test/a\tb",
        "http://media.example.test/photo.jpg",
    ] {
        assert!(validate_image_url(url).is_err(), "{url:?}");
    }
}

#[tokio::test]
async fn adding_a_reply_discards_expired_tokens_and_preserves_other_chats() {
    let adapter = super::fixture_line_adapter("http://127.0.0.1:9".into());
    adapter
        .stash_reply_token("first", "first-token".into())
        .await;
    adapter
        .reply_tokens
        .lock()
        .await
        .insert("expired".into(), ("old".into(), std::time::Instant::now()));
    adapter
        .stash_reply_token("second", "second-token".into())
        .await;
    assert!(!adapter.reply_tokens.lock().await.contains_key("expired"));
    assert_eq!(
        adapter.take_valid_reply_token("first").await.as_deref(),
        Some("first-token")
    );
    assert!(adapter.take_valid_reply_token("first").await.is_none());
}

#[tokio::test]
async fn full_queue_rejects_the_entire_batch_before_storing_reply_tokens() {
    let adapter = super::fixture_line_adapter("http://127.0.0.1:9".into());
    let group = json!({"type": "message", "source": {"type": "group", "groupId": "C1", "userId": "U2"},
        "message": {"type": "text", "id": "m2", "text": "group"}});
    let payload = json!({"events": [
        {"type": "message", "replyToken": "fixture-reply", "source": {"type": "user", "userId": "U1"},
            "message": {"type": "text", "text": "no id"}},
        group, group
    ]});
    let body = serde_json::to_vec(&payload).expect("payload");
    let sig = sign_line("line-fixture-secret", &body);
    let (tx, mut full) = tokio::sync::mpsc::channel(1);
    adapter.set_inbound_sender(tx).await;
    adapter
        .handle_webhook_payload(&body, Some(&sig))
        .await
        .expect_err("batch cannot fit");
    assert!(full.try_recv().is_err(), "admitted a partial batch");
    assert!(adapter.take_valid_reply_token("U1").await.is_none());

    let (tx, mut open) = tokio::sync::mpsc::channel(2);
    adapter.set_inbound_sender(tx).await;
    let count = adapter
        .handle_webhook_payload(&body, Some(&sig))
        .await
        .expect("retry");
    assert_eq!(count, 2);
    assert_eq!(open.try_recv().expect("direct").text, "no id");
    assert_eq!(open.try_recv().expect("group").text, "group");
    assert_eq!(
        adapter.take_valid_reply_token("U1").await.as_deref(),
        Some("fixture-reply")
    );
}

#[test]
fn blank_or_invalid_message_ids_use_the_event_id() {
    for (id, expected) in [
        (json!(" m1 "), "m1"),
        (json!("  "), "ev"),
        (json!(null), "ev"),
    ] {
        let payload = json!({"events": [{
            "type": "message", "webhookEventId": " ev ", "source": {"type": "user", "userId": "U1"},
            "message": {"type": "text", "text": "hi", "id": id}
        }]});
        let event = parse_line_events(&payload).pop().expect("message");
        assert_eq!(event.incoming.message_id.as_deref(), Some(expected));
    }
}
