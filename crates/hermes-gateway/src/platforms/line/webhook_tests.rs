use serde_json::json;

use super::sign_line;
use crate::platforms::line::webhook::{
    parse_line_events, strip_markdown_preserving_urls, verify_line_signature,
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
fn line_event_parsing_covers_user_group_room_postback_and_rejects_unknown() {
    let payload = json!({
        "events": [
            {"type": "message", "replyToken": "rt-1", "source": {"type": "user", "userId": "U1"},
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
