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
