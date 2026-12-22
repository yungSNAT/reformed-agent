//! Recorded-fixture unit and HTTP tests for the pure-Rust LINE Messaging API adapter.
//!
//! Explicitly not live-tested against LINE's production Messaging API.

use std::collections::HashMap;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use hermes_config::PlatformConfig;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::gateway::IncomingMessage;

use super::webhook::{parse_line_events, strip_markdown_preserving_urls, verify_line_signature};
use super::{LineAdapter, LineConfig};

fn sign_line(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    STANDARD.encode(mac.finalize().into_bytes())
}

#[test]
fn line_signature_and_markdown_stripping_match_protocol() {
    let body = br#"{"events":[]}"#;
    let sig = sign_line("line-secret", body);
    assert!(verify_line_signature(body, Some(&sig), "line-secret"));
    assert!(!verify_line_signature(body, Some("wrong"), "line-secret"));
    assert!(!verify_line_signature(body, None, "line-secret"));
    assert!(!verify_line_signature(body, Some(&sig), "   "));

    assert_eq!(strip_markdown_preserving_urls(""), "");
    let md = "## Title\n**bold** `code` [Docs](https://line.example.test)\n- item\n```rs\nlet x = 1;\n```";
    let plain = strip_markdown_preserving_urls(md);
    assert!(plain.contains("Title") && plain.contains("bold") && plain.contains("code"));
    assert!(plain.contains("Docs (https://line.example.test)") && plain.contains("• item"));
    assert!(plain.contains("let x = 1;") && !plain.contains("```"));
}

#[test]
fn line_event_parsing_covers_user_group_room_and_postback() {
    let payload = json!({
        "events": [
            {"type": "message", "replyToken": "rt-1", "source": {"type": "user", "userId": "U1"}, "message": {"id": "m1", "type": "text", "text": "hello"}},
            {"type": "message", "replyToken": "rt-2", "source": {"type": "group", "groupId": "C1", "userId": "U2"}, "message": {"id": "m2", "type": "text", "text": "group hi"}},
            {"type": "postback", "webhookEventId": "ev-3", "source": {"type": "room", "roomId": "R1"}, "postback": {"data": "action=fetch"}},
            {"type": "message", "source": {"type": "user", "userId": "U1"}, "message": {"id": "m4", "type": "sticker"}},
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
fn config_and_url_validation_cover_extra_fields_and_errors() {
    let mut extra = HashMap::new();
    extra.insert("channel_secret".into(), json!("sec-1"));
    extra.insert("api_base_url".into(), json!("http://127.0.0.1:8646"));
    extra.insert("home_channel".into(), json!("U_HOME"));
    extra.insert("allowed_groups".into(), json!("C1, C2"));
    extra.insert("allowed_rooms".into(), json!(["R1"]));
    extra.insert("allow_all_users".into(), json!(true));
    let platform = PlatformConfig {
        enabled: true,
        token: Some("line-tok".into()),
        allowed_users: vec!["U1".into()],
        extra,
        ..Default::default()
    };
    let cfg = LineConfig::from_platform_config(&platform);
    assert_eq!(cfg.allowed_groups, vec!["C1", "C2"]);
    assert_eq!(cfg.allowed_rooms, vec!["R1"]);
    assert_eq!(
        LineAdapter::new(cfg.clone())
            .unwrap()
            .config()
            .home_channel
            .as_deref(),
        Some("U_HOME")
    );

    let mut no_secret = cfg.clone();
    no_secret.channel_secret = "  ".into();
    assert!(LineAdapter::new(no_secret).is_err());

    for bad_base in [
        "",
        "http://api.line.me",
        "https://u:p@api.line.me",
        "https://api.line.me\r\n",
        "not-a-url",
        "data:text/plain,x",
    ] {
        let mut bad = cfg.clone();
        bad.api_base_url = bad_base.into();
        assert!(LineAdapter::new(bad).is_err(), "{bad_base}");
    }
}

fn fixture_line_adapter(api_base_url: String) -> LineAdapter {
    LineAdapter::new(LineConfig {
        channel_access_token: "line-fixture-token".into(),
        channel_secret: "line-fixture-secret".into(),
        api_base_url,
        home_channel: Some("U1".into()),
        allowed_users: vec!["U1".into()],
        allowed_groups: vec!["C1".into()],
        allowed_rooms: vec!["R1".into()],
        allow_all_users: false,
        proxy: Default::default(),
    })
    .expect("adapter")
}

#[tokio::test]
async fn recorded_fixture_reply_token_preference_and_push_fallback() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/bot/message/reply"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v2/bot/message/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let adapter = fixture_line_adapter(server.uri());
    adapter.stash_reply_token("U1", "free-rt-1".into()).await;
    adapter
        .send_message("U1", "**Reply via token**", Some(ParseMode::Markdown))
        .await
        .expect("reply");
    adapter
        .send_file("U1", "/tmp/a.pdf", Some("Note"))
        .await
        .expect("push file");
    adapter
        .send_file("U1", "/tmp/b.pdf", None)
        .await
        .expect("push file no caption");
}

fn sample_line_webhook() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "events": [
            {"type": "message", "replyToken": "free-rt-1", "source": {"type": "user", "userId": "U1"}, "message": {"id": "m1", "type": "text", "text": "ping"}},
            {"type": "message", "replyToken": "blocked-rt", "source": {"type": "user", "userId": "U_BLOCKED"}, "message": {"id": "m2", "type": "text", "text": "nope"}},
            {"type": "message", "source": {"type": "group", "groupId": "C1"}, "message": {"id": "m3", "type": "text", "text": "grp"}},
            {"type": "message", "source": {"type": "room", "roomId": "R1"}, "message": {"id": "m4", "type": "text", "text": "rm"}}
        ]
    }))
    .unwrap()
}

#[tokio::test]
async fn recorded_fixture_webhook_rejects_bad_sig_json_and_closed_channel() {
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    let body = sample_line_webhook();
    let sig = sign_line("line-fixture-secret", &body);
    assert!(adapter
        .handle_webhook_payload(&body, Some("bad"))
        .await
        .is_err());
    let bad_sig = sign_line("line-fixture-secret", b"{bad");
    assert!(adapter
        .handle_webhook_payload(b"{bad", Some(&bad_sig))
        .await
        .is_err());
    assert_eq!(
        adapter
            .handle_webhook_payload(&body, Some(&sig))
            .await
            .expect("no channel"),
        0
    );

    let (tx, rx) = mpsc::channel::<IncomingMessage>(4);
    adapter.set_inbound_sender(tx).await;
    drop(rx);
    assert!(adapter
        .handle_webhook_payload(&body, Some(&sig))
        .await
        .is_err());
}

#[tokio::test]
async fn recorded_fixture_webhook_dispatches_allowed_and_deduplicates() {
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    let body = sample_line_webhook();
    let sig = sign_line("line-fixture-secret", &body);
    let (tx, mut rx) = mpsc::channel::<IncomingMessage>(8);
    adapter.set_inbound_sender(tx).await;
    assert_eq!(
        adapter
            .handle_webhook_payload(&body, Some(&sig))
            .await
            .expect("delivered"),
        3
    );
    assert_eq!(
        adapter
            .handle_webhook_payload(&body, Some(&sig))
            .await
            .expect("dedup"),
        0
    );
    assert_eq!(rx.recv().await.expect("msg").text, "ping");
    assert_eq!(rx.recv().await.expect("grp").chat_id, "C1");
    assert_eq!(rx.recv().await.expect("rm").chat_id, "R1");
}

#[tokio::test]
async fn default_config_timeout_flag_and_dedup_eviction_are_covered() {
    let defaults = LineConfig::from_platform_config(&PlatformConfig::default());
    assert_eq!(defaults.api_base_url, super::DEFAULT_LINE_API_BASE);
    assert!(super::classify_transport_flags("LINE", true, false)
        .to_string()
        .contains("timed out"));
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    for i in 0..=super::MAX_DEDUP_IDS {
        assert!(!adapter.is_duplicate(&format!("ev-{i}")).await);
    }
    assert!(!adapter.is_duplicate("ev-0").await);
}
