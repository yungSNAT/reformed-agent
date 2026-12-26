// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Event parsing tests on recorded webhook and Pub/Sub payloads.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::json;

use crate::platforms::google_chat::events::{parse_chat_event, unwrap_pubsub_envelope};

#[test]
fn event_parser_handles_direct_http_pubsub_and_slash_commands() {
    let direct = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/AAA", "spaceType": "DIRECT_MESSAGE"},
        "message": {
            "name": "spaces/AAA/messages/M1",
            "sender": {"email": "alice@example.test", "name": "users/1"},
            "argumentText": "  hello chat  ",
            "thread": {"name": "spaces/AAA/threads/T1"}
        }
    });
    let parsed = parse_chat_event(&direct).expect("direct message");
    assert_eq!(parsed.platform, "google_chat");
    assert_eq!(parsed.chat_id, "spaces/AAA");
    assert_eq!(parsed.user_id, "alice@example.test");
    assert_eq!(parsed.text, "hello chat");
    assert_eq!(parsed.message_id.as_deref(), Some("spaces/AAA/messages/M1"));
    assert_eq!(parsed.thread_id.as_deref(), Some("spaces/AAA/threads/T1"));
    assert!(parsed.is_dm);

    let encoded = STANDARD.encode(
        serde_json::to_vec(&json!({
            "type": "MESSAGE",
            "space": {"name": "spaces/ROOM1", "type": "ROOM"},
            "message": {
                "name": "spaces/ROOM1/messages/M2",
                "sender": {"name": "users/2"},
                "text": "run report",
                "slashCommand": {"commandId": "42"}
            }
        }))
        .expect("encode pubsub payload"),
    );
    let pubsub = json!({"message": {"data": encoded}});
    assert!(unwrap_pubsub_envelope(&pubsub).is_some());
    let from_pubsub = parse_chat_event(&pubsub).expect("pubsub event");
    assert_eq!(from_pubsub.text, "/cmd_42 run report");
    assert!(!from_pubsub.is_dm);
    for (text, expected) in [("help", "/cmd_42 help"), ("/help", "/help")] {
        let slash = json!({
            "space": {"name": "spaces/ROOM1"},
            "message": {"sender": {"name": "users/2"}, "text": text, "slashCommand": {"commandId": 42}}
        });
        assert_eq!(
            parse_chat_event(&slash).expect("slash event").text,
            expected
        );
    }
}

#[test]
fn event_parser_handles_null_empty_fallbacks_and_non_messages() {
    let fallbacks = parse_chat_event(&json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/A", "spaceType": null, "type": "DM"},
        "message": {
            "sender": {"email": "", "name": "users/2"},
            "argumentText": null,
            "text": "fallback text"
        }
    }))
    .expect("null and empty fallbacks");
    assert_eq!(fallbacks.user_id, "users/2");
    assert_eq!(fallbacks.text, "fallback text");
    assert!(fallbacks.is_dm);

    let nested = parse_chat_event(&json!({
        "user": {"name": "users/3"},
        "message": {"space": {"name": "spaces/B"}, "text": "hi"}
    }))
    .expect("space in the message and user in the event");
    assert_eq!(nested.chat_id, "spaces/B");
    assert_eq!(nested.user_id, "users/3");

    assert!(parse_chat_event(&json!({"type": "ADDED_TO_SPACE"})).is_none());
    let empty_msg = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/A"},
        "message": {"sender": {"email": "a@b"}, "text": "   "}
    });
    assert!(parse_chat_event(&empty_msg).is_none());
}
