// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Recorded-fixture unit and HTTP tests for the pure-Rust Google Chat adapter.
//!
//! Explicitly not live-tested against Google Chat production APIs; all REST calls
//! and event payloads run against recorded JSON fixtures and local mock servers.

use std::collections::HashMap;

use serde_json::json;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use hermes_config::PlatformConfig;
use hermes_core::traits::{ParseMode, PlatformAdapter};

use crate::gateway::IncomingMessage;

use super::auth::tests::{bearer, trust_fixture_key, AUDIENCE};
use super::delivery::{classify_transport_error, classify_transport_kind, TransportErrorKind};
use super::{GoogleChatAdapter, GoogleChatConfig};

#[path = "events_tests.rs"]
mod events_tests;

#[path = "format_tests.rs"]
mod format_tests;

#[test]
fn config_from_platform_config_populates_fields() {
    let env = GoogleChatConfig::with_env(&PlatformConfig::default(), |key| match key {
        "GOOGLE_CHAT_ACCESS_TOKEN" => Some(" fixture ".into()),
        "GOOGLE_CHAT_HOME_CHANNEL" => Some(" spaces/HOME ".into()),
        _ => None,
    });
    assert_eq!(env.access_token, "fixture");
    assert_eq!(env.home_space.as_deref(), Some("spaces/HOME"));
    let typed = PlatformConfig {
        home_channel: Some(" spaces/Typed ".into()),
        ..Default::default()
    };
    let configured = GoogleChatConfig::with_env(&typed, |_| Some("spaces/Fallback".into()));
    assert_eq!(configured.home_space.as_deref(), Some("spaces/Typed"));
    let mut extra = HashMap::new();
    extra.insert("api_base_url".into(), json!("http://127.0.0.1:9999/v1"));
    extra.insert("home_space".into(), json!("spaces/HOME"));
    extra.insert("allow_all_users".into(), json!(true));
    extra.insert("inbound_audience".into(), json!(AUDIENCE));
    extra.insert("inbound_service_account".into(), json!("push@example.test"));
    let platform = PlatformConfig {
        enabled: true,
        token: Some("gchat-tok".into()),
        allowed_users: vec!["alice@example.test".into()],
        extra,
        ..Default::default()
    };
    let cfg = GoogleChatConfig::from_platform_config(&platform);
    assert_eq!(cfg.access_token, "gchat-tok");
    assert_eq!(cfg.home_space.as_deref(), Some("spaces/HOME"));
    assert!(cfg.allow_all_users);
    assert_eq!(cfg.inbound_audience.as_deref(), Some(AUDIENCE));
    assert_eq!(
        cfg.inbound_service_account.as_deref(),
        Some("push@example.test")
    );
    let adapter = GoogleChatAdapter::new(cfg).expect("adapter");
    assert_eq!(adapter.config().allowed_users, vec!["alice@example.test"]);
}

/// Build an adapter that waits only briefly between writes.
pub(super) fn fixture_adapter(api_base_url: String) -> GoogleChatAdapter {
    let mut adapter = GoogleChatAdapter::new(GoogleChatConfig {
        access_token: "fixture-token".into(),
        api_base_url,
        home_space: Some("spaces/AAA".into()),
        allowed_users: vec!["alice@example.test".into()],
        allow_all_users: false,
        inbound_audience: Some(AUDIENCE.into()),
        inbound_service_account: None,
        proxy: Default::default(),
    })
    .expect("adapter");
    adapter.write_interval = std::time::Duration::from_millis(1);
    adapter
}

async fn mount_space_mocks(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/v1/spaces/AAA/messages"))
        .and(query_param(
            "messageReplyOption",
            "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD",
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"name": "spaces/AAA/messages/m1"})),
        )
        .mount(server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/v1/spaces/AAA/messages/m1"))
        .respond_with(ResponseTemplate::new(500))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/v1/spaces/AAA/messages/m1"))
        .respond_with(ResponseTemplate::new(403))
        .mount(server)
        .await;
}

#[tokio::test]
async fn edit_accepts_the_last_byte_and_rejects_the_next() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/v1/spaces/AAA/messages/m1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    let adapter = fixture_adapter(format!("{}/v1", server.uri()));
    let exact = "é".repeat(super::MAX_GOOGLE_CHAT_CHARS / 2);
    adapter
        .edit_message("spaces/AAA", "m1", &exact)
        .await
        .expect("at limit");
    assert!(adapter
        .edit_message("spaces/AAA", "m1", &format!("{exact}x"))
        .await
        .is_err());
}

#[tokio::test]
async fn replies_and_edits_preserve_emoji_and_respect_explicit_plain_text() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/spaces/AAA/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/v1/spaces/AAA/messages/m1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let adapter = fixture_adapter(format!("{}/v1", server.uri()));
    let raw = "**Hello** 👩‍💻 ❤️";
    let rendered = "*Hello* 👩‍💻 ❤️";
    adapter.send_message("", raw, None).await.expect("reply");
    adapter
        .edit_message("spaces/AAA", "m1", raw)
        .await
        .expect("edit");
    adapter
        .send_message("", raw, Some(ParseMode::Plain))
        .await
        .expect("plain");
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 3);
    for (request, expected) in requests.iter().zip([rendered, rendered, raw]) {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("body");
        assert_eq!(body["text"], expected);
    }
}

#[tokio::test]
async fn long_thread_replies_balance_bold_spans_and_keep_the_thread() {
    let server = MockServer::start().await;
    mount_space_mocks(&server).await;
    let adapter = fixture_adapter(format!("{}/v1", server.uri()));
    let content = "é".repeat(2500);
    let thread = "spaces/AAA/threads/T1";
    adapter
        .send_message_threaded("spaces/AAA", &format!("**{content}**"), None, Some(thread))
        .await
        .expect("threaded reply");
    let requests = server.received_requests().await.expect("recorded requests");
    assert_eq!(requests.len(), 2);
    let mut joined = String::new();
    for request in requests {
        let body: serde_json::Value = serde_json::from_slice(&request.body).expect("message");
        assert_eq!(body["thread"]["name"], thread);
        let text = body["text"].as_str().expect("message text");
        assert!(
            text.len() <= super::MAX_GOOGLE_CHAT_CHARS,
            "oversized chunk"
        );
        let inner = text
            .strip_prefix('*')
            .and_then(|s| s.strip_suffix('*'))
            .expect("each part must preserve bold formatting");
        joined.push_str(inner);
    }
    assert_eq!(joined, content);
}

#[tokio::test]
async fn recorded_fixture_threaded_send_file_and_error_paths() {
    let server = MockServer::start().await;
    mount_space_mocks(&server).await;
    let adapter = fixture_adapter(format!("{}/v1", server.uri()));
    assert!(adapter.splits_long_messages());
    adapter
        .send_message_threaded(
            "spaces/AAA",
            "**hello**",
            Some(ParseMode::Markdown),
            Some("spaces/AAA/threads/T1"),
        )
        .await
        .expect("threaded");
    assert!(adapter
        .send_file("spaces/AAA", "/tmp/report.pdf", Some("Quarterly"))
        .await
        .is_err());
    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).expect("message");
    assert_eq!(body["thread"]["name"], "spaces/AAA/threads/T1");
    assert_eq!(body["text"], "*hello*");
    assert!(adapter
        .send_message_threaded(
            "spaces/AAA",
            "wrong space",
            None,
            Some("spaces/BBB/threads/T1"),
        )
        .await
        .is_err());
    let oversized = "x".repeat(super::MAX_GOOGLE_CHAT_CHARS + 1);
    assert!(adapter
        .edit_message("spaces/AAA", "m1", &oversized)
        .await
        .is_err());
    assert!(adapter
        .edit_message("spaces/AAA", "m1", "**updated**")
        .await
        .is_err());
    assert!(adapter.delete_message("spaces/AAA", "m1").await.is_err());
    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(requests.len(), 3);
    let edit: serde_json::Value = serde_json::from_slice(&requests[1].body).expect("edit");
    assert_eq!(edit["text"], "*updated*");
}

#[tokio::test]
async fn http_errors_are_classified_for_the_home_space() {
    use hermes_core::errors::{GatewayError, SendErrorKind};

    for status in [401, 403, 404, 503] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/spaces/AAA/messages"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let adapter = fixture_adapter(format!("{}/v1", server.uri()));
        let result = adapter.send_message("", "test", None).await;
        let err = result.expect_err("chat error");
        match status {
            401 | 403 => assert!(matches!(err, GatewayError::Auth(_))),
            404 => assert_eq!(err.send_error_kind(), SendErrorKind::NotFound),
            _ => assert!(matches!(err, GatewayError::SendFailed(_))),
        }
    }
}

#[tokio::test]
async fn recorded_fixture_inbound_dedup_allowlist_and_closed_channel() {
    let adapter = fixture_adapter("http://127.0.0.1:9/v1".into());
    let dm_event = |id: &str, email: &str, text: &str| {
        json!({
            "type": "MESSAGE",
            "space": {"name": "spaces/AAA", "spaceType": "DM"},
            "message": {"name": id, "sender": {"email": email}, "text": text}
        })
    };
    let event = dm_event("spaces/AAA/messages/in1", "alice@example.test", "ping");
    trust_fixture_key(&adapter).await;
    let error = adapter
        .handle_event(Some(&bearer()), &event)
        .await
        .expect_err("no channel yet");
    assert!(error.to_string().contains("inbound queue unavailable"));
    let (tx, mut rx) = mpsc::channel::<IncomingMessage>(1);
    adapter.set_inbound_sender(tx).await;
    assert!(adapter
        .handle_event(Some(&bearer()), &event)
        .await
        .expect("first delivery"));
    assert!(!adapter
        .handle_event(Some(&bearer()), &event)
        .await
        .expect("duplicate dropped"));
    assert_eq!(rx.recv().await.expect("msg").text, "ping");
    let unauth = dm_event("spaces/AAA/messages/in2", "mallory@example.test", "nope");
    assert!(!adapter
        .handle_event(Some(&bearer()), &unauth)
        .await
        .expect("unauthorised dropped"));
    assert!(!adapter
        .handle_event(Some(&bearer()), &json!({"type": "REMOVED_FROM_SPACE"}))
        .await
        .expect("non-message"));
    drop(rx);
    let fresh = dm_event("spaces/AAA/messages/in3", "alice@example.test", "closed");
    assert!(adapter.handle_event(Some(&bearer()), &fresh).await.is_err());
}

#[tokio::test]
async fn default_config_transport_kinds_and_client_guards_are_covered() {
    let mut extra = HashMap::new();
    extra.insert("access_token".into(), json!("extra-fallback-token"));
    let blank_tok = PlatformConfig {
        token: Some("   ".into()),
        extra,
        ..Default::default()
    };
    let defaults = GoogleChatConfig::from_platform_config(&blank_tok);
    assert_eq!(defaults.access_token, "extra-fallback-token");
    assert_eq!(defaults.api_base_url, super::DEFAULT_GOOGLE_CHAT_API_BASE);
    let dbg = format!("{defaults:?}");
    assert!(dbg.contains("access_token") && dbg.contains("fp="));
    assert!(!dbg.contains("extra-fallback-token"));

    assert!(classify_transport_kind("G", TransportErrorKind::Timeout)
        .to_string()
        .contains("may have been delivered"));
    assert!(classify_transport_kind("G", TransportErrorKind::Connect)
        .to_string()
        .contains("connection failed"));
    assert!(classify_transport_kind("G", TransportErrorKind::Other)
        .to_string()
        .contains("request failed before replying"));

    let bad_hdr = GoogleChatAdapter::new(GoogleChatConfig {
        access_token: "bad\r\ntoken".into(),
        ..defaults.clone()
    });
    assert!(bad_hdr.is_err());

    let bad_proxy = GoogleChatAdapter::new(GoogleChatConfig {
        access_token: "valid-token".into(),
        api_base_url: "https://chat.googleapis.com/v1".into(),
        proxy: crate::adapter::AdapterProxyConfig {
            http_proxy: Some("://invalid-proxy".into()),
            socks_proxy: None,
        },
        ..defaults.clone()
    });
    assert!(bad_proxy.is_err());
}

#[tokio::test]
async fn transport_errors_and_dedup_eviction_are_covered() {
    use tokio::io::AsyncWriteExt;
    let slow = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let slow_addr = slow.local_addr().expect("addr");
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let _c = slow.accept().await;
        let _ = done_rx.await;
    });
    let short = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(25))
        .no_proxy()
        .build()
        .expect("client");
    let to_err = short
        .get(format!("http://{slow_addr}"))
        .send()
        .await
        .expect_err("timeout");
    drop(done_tx);
    assert!(classify_transport_error("G", to_err)
        .to_string()
        .contains("may have been delivered"));
    let garbled = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind2");
    let garbled_addr = garbled.local_addr().expect("addr2");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = garbled.accept().await {
            let _ = sock.write_all(b"NOTHTTP\r\n\r\n").await;
        }
    });
    let normal = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .no_proxy()
        .build()
        .expect("normal client");
    let other_err = normal
        .get(format!("http://{garbled_addr}"))
        .send()
        .await
        .expect_err("protocol");
    assert!(classify_transport_error("G", other_err)
        .to_string()
        .contains("request failed before replying"));
}

#[tokio::test]
async fn connect_errors_and_dedup_eviction_are_covered() {
    let adapter = fixture_adapter("http://127.0.0.1:9/v1".into());
    assert!(adapter.edit_message("spaces/AAA", "m1", "x").await.is_err());
    assert!(adapter.delete_message("spaces/AAA", "m1").await.is_err());
    let mut seen = std::collections::VecDeque::new();
    for i in 0..=super::MAX_DEDUP_IDS {
        GoogleChatAdapter::remember_id(&mut seen, format!("id-{i}"));
    }
    assert_eq!(seen.len(), super::MAX_DEDUP_IDS);
    assert_eq!(seen.front().map(String::as_str), Some("id-1"));
}

#[tokio::test]
async fn fail_closed_allowlist_closed_channel_and_stop_clear_tx() {
    let default_adapter = GoogleChatAdapter::new(GoogleChatConfig {
        access_token: "fixture-token".into(),
        api_base_url: "http://127.0.0.1:9/v1".into(),
        home_space: None,
        allowed_users: Vec::new(),
        allow_all_users: false,
        inbound_audience: Some(AUDIENCE.into()),
        inbound_service_account: None,
        proxy: Default::default(),
    })
    .expect("default adapter");
    let (tx, _rx) = mpsc::channel::<IncomingMessage>(2);
    default_adapter.set_inbound_sender(tx).await;
    trust_fixture_key(&default_adapter).await;
    let ev = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/AAA", "spaceType": "DM"},
        "message": {"name": "spaces/AAA/messages/m0", "sender": {"email": "a@b.test"}, "text": "hi"}
    });
    assert!(!default_adapter
        .handle_event(Some(&bearer()), &ev)
        .await
        .expect("denied"));

    let adapter = fixture_adapter("http://127.0.0.1:9/v1".into());
    let (tx_closed, rx_closed) = mpsc::channel::<IncomingMessage>(2);
    drop(rx_closed);
    adapter.set_inbound_sender(tx_closed).await;
    trust_fixture_key(&adapter).await;
    let msg = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/AAA", "spaceType": "DM"},
        "message": {"name": "spaces/AAA/messages/m9", "sender": {"email": "alice@example.test"}, "text": "ok"}
    });
    assert!(adapter.handle_event(Some(&bearer()), &msg).await.is_err());
    let (tx_live, mut rx_live) = mpsc::channel::<IncomingMessage>(2);
    adapter.set_inbound_sender(tx_live).await;
    assert!(adapter
        .handle_event(Some(&bearer()), &msg)
        .await
        .expect("not poisoned"));
    assert_eq!(rx_live.recv().await.expect("msg").text, "ok");

    let idless = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/AAA", "spaceType": "DM"},
        "message": {"sender": {"email": "alice@example.test"}, "text": "no-id"}
    });
    assert!(adapter
        .handle_event(Some(&bearer()), &idless)
        .await
        .expect("idless"));
    adapter.stop().await.expect("stop");
    adapter
        .handle_event(Some(&bearer()), &idless)
        .await
        .expect_err("tx cleared");
}

#[tokio::test]
async fn events_without_proof_that_google_sent_them_are_refused() {
    use hermes_core::errors::GatewayError;

    let event = json!({
        "type": "MESSAGE",
        "space": {"name": "spaces/AAA", "spaceType": "DM"},
        "message": {
            "name": "spaces/AAA/messages/m1",
            "sender": {"email": "alice@example.test"},
            "text": "hi"
        }
    });
    let (tx, mut rx) = mpsc::channel::<IncomingMessage>(2);
    let adapter = fixture_adapter("http://127.0.0.1:9/v1".into());
    adapter.set_inbound_sender(tx.clone()).await;
    trust_fixture_key(&adapter).await;
    for authorization in [None, Some("Bearer forged")] {
        let result = adapter.handle_event(authorization, &event).await;
        assert!(matches!(result, Err(GatewayError::Auth(_))), "{result:?}");
    }

    for audience in [None, Some("  ".to_owned())] {
        let unconfigured = GoogleChatAdapter::new(GoogleChatConfig {
            inbound_audience: audience,
            ..adapter.config().clone()
        })
        .expect("send-only adapter");
        unconfigured.set_inbound_sender(tx.clone()).await;
        let result = unconfigured.handle_event(Some(&bearer()), &event).await;
        assert!(matches!(result, Err(GatewayError::Auth(_))), "{result:?}");
    }
    assert!(rx.try_recv().is_err(), "a refused event was queued");

    assert!(adapter
        .handle_event(Some(&bearer()), &event)
        .await
        .expect("genuine event"));
    assert_eq!(rx.recv().await.expect("message").text, "hi");
}
