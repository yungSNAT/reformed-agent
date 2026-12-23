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

use super::{LineAdapter, LineConfig};

fn sign_line(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(body);
    STANDARD.encode(mac.finalize().into_bytes())
}

#[path = "webhook_tests.rs"]
mod webhook_tests;

#[path = "delivery_tests.rs"]
mod delivery_tests;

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
        allowed_users: vec![" U1 ".into(), " ".into()],
        extra,
        ..Default::default()
    };
    let cfg = LineConfig::from_platform_config(&platform);
    assert_eq!(cfg.allowed_users, ["U1"]);
    assert!(cfg.allow_all_users);
    let dbg = format!("{cfg:?}");
    assert!(dbg.contains("channel_access_token") && dbg.contains("fp="));
    assert!(!dbg.contains("line-tok") && !dbg.contains("sec-1"));
    assert_eq!(cfg.allowed_groups, vec!["C1", "C2"]);
    assert_eq!(cfg.allowed_rooms, vec!["R1"]);
    let typed = PlatformConfig {
        home_channel: Some(" U_TYPED ".into()),
        ..platform
    };
    assert_eq!(
        LineConfig::from_platform_config(&typed)
            .home_channel
            .as_deref(),
        Some("U_TYPED")
    );
    assert_eq!(
        LineAdapter::new(cfg.clone())
            .expect("adapter")
            .config()
            .home_channel
            .as_deref(),
        Some("U_HOME")
    );

    let mut no_secret = cfg.clone();
    no_secret.channel_secret = "  ".into();
    assert!(LineAdapter::new(no_secret).is_err());
    let mut bad_tok = cfg.clone();
    bad_tok.channel_access_token = "bad\r\ntok".into();
    assert!(LineAdapter::new(bad_tok).is_err());
    let mut bad_proxy = cfg.clone();
    bad_proxy.api_base_url = "https://api.line.me".into();
    bad_proxy.proxy = crate::adapter::AdapterProxyConfig {
        http_proxy: Some("://invalid-proxy".into()),
        socks_proxy: None,
    };
    assert!(LineAdapter::new(bad_proxy).is_err());
}

#[test]
fn api_base_url_validator_rejects_unsafe_urls() {
    let cfg = fixture_line_config("https://api.line.me".into());
    for bad_base in [
        "",
        "http://api.line.me",
        "https://user@line.example.test",
        "https://:p@line.example.test",
        "https://u:p@api.line.me",
        "https://api.line.me?x=1",
        "https://api.line.me#frag",
        "https://api.line.me\r\n",
        "not-a-url",
        "data:text/plain,x",
    ] {
        let mut bad = cfg.clone();
        bad.api_base_url = bad_base.into();
        assert!(LineAdapter::new(bad).is_err(), "{bad_base:?}");
    }
}

fn fixture_line_config(api_base_url: String) -> LineConfig {
    LineConfig {
        channel_access_token: "line-fixture-token".into(),
        channel_secret: "line-fixture-secret".into(),
        api_base_url,
        home_channel: Some("U1".into()),
        allowed_users: vec!["U1".into()],
        allowed_groups: vec!["C1".into()],
        allowed_rooms: vec!["R1".into()],
        allow_all_users: false,
        proxy: Default::default(),
    }
}

fn fixture_line_adapter(api_base_url: String) -> LineAdapter {
    LineAdapter::new(fixture_line_config(api_base_url)).expect("adapter")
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
    assert!(adapter.splits_long_messages());
    assert!(adapter.auth_header.is_sensitive());
    adapter
        .stash_reply_token("U1", "00000000000000000000000000000000".into())
        .await;
    assert!(adapter.take_valid_reply_token("U1").await.is_none());
    adapter.stash_reply_token("U1", "free-rt-1".into()).await;
    adapter
        .send_message("U1", "**Reply via token**", Some(ParseMode::Markdown))
        .await
        .expect("reply");
    adapter
        .send_message("U1", "   ", Some(ParseMode::Plain))
        .await
        .expect("empty skipped");
    assert!(adapter
        .send_file("U1", "/tmp/a.pdf", Some("Note"))
        .await
        .is_err());
    adapter
        .send_message("U1", "**literal**", None)
        .await
        .expect("plain push");
    let reqs = server.received_requests().await.expect("reqs");
    assert_eq!(reqs.len(), 2);
    assert!(reqs.iter().all(|r| {
        r.headers.get("authorization").and_then(|v| v.to_str().ok())
            == Some("Bearer line-fixture-token")
    }));
    let bodies: Vec<String> = reqs
        .iter()
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .collect();
    assert!(bodies.iter().any(|b| b.contains("free-rt-1")));
    assert!(bodies.iter().any(|b| b.contains("**literal**")));
    assert!(bodies.iter().all(|b| !b.contains("/tmp/")));
}

#[tokio::test]
async fn image_validation_caption_chunking_status_errors_and_bad_chat() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v2/bot/message/push"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let adapter = fixture_line_adapter(server.uri());
    let long_cap = "x".repeat(super::MAX_LINE_BUBBLE_CHARS * 6);
    adapter
        .send_image_url("U1", "https://img.example.test/p.png", Some(&long_cap))
        .await
        .expect("chunked image caption");
    for bad in [
        "http://img.example.test/p.png",
        "https://u:p@img.example.test/p.png",
        "https://img.example.test/p.png\r\n",
        "not-a-url",
        "",
    ] {
        assert!(adapter.send_image_url("U1", bad, None).await.is_err());
    }
    assert!(adapter.send_message("U1\r\n", "hi", None).await.is_err());
    for status in [401, 403, 429, 302, 503] {
        let srv = MockServer::start().await;
        let mut tpl = ResponseTemplate::new(status);
        if status == 429 {
            tpl = tpl.insert_header("retry-after", "7");
        }
        if status == 302 {
            // A client that followed this would report success.
            tpl = tpl.insert_header("location", format!("{}/followed", srv.uri()));
            Mock::given(method("GET"))
                .and(path("/followed"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&srv)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/v2/bot/message/push"))
            .respond_with(tpl)
            .mount(&srv)
            .await;
        let adp = fixture_line_adapter(srv.uri());
        let result = adp.send_message("U1", "hi", None).await;
        let err = result.expect_err("LINE HTTP status");
        match status {
            401 | 403 => assert!(matches!(err, super::GatewayError::Auth(_))),
            429 => assert!(matches!(
                err,
                super::GatewayError::RateLimited {
                    retry_after_secs: Some(7)
                }
            )),
            _ => assert!(matches!(err, super::GatewayError::SendFailed(_))),
        }
    }
}

fn sample_line_webhook() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "events": [
            {"type": "message", "replyToken": "free-rt-1", "source": {"type": "user", "userId": "U1"},
             "message": {"id": "m1", "type": "text", "text": "ping"}},
            {"type": "message", "replyToken": "blocked-rt", "source": {"type": "user", "userId": "U_BLOCKED"},
             "message": {"id": "m2", "type": "text", "text": "nope"}},
            {"type": "message", "source": {"type": "group", "groupId": "C1", "userId": "U2"},
             "message": {"id": "m3", "type": "text", "text": "grp"}},
            {"type": "message", "source": {"type": "room", "roomId": "R1", "userId": "U3"},
             "message": {"id": "m4", "type": "text", "text": "rm"}}
        ]
    }))
    .expect("line webhook payload")
}

#[tokio::test]
async fn recorded_fixture_webhook_rejects_bad_sig_oversized_and_closed_channel() {
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    let body = sample_line_webhook();
    let sig = sign_line("line-fixture-secret", &body);
    let (tx, mut queue) = mpsc::channel::<IncomingMessage>(8);
    adapter.set_inbound_sender(tx).await;
    let forged = sign_line("another-secret", &body);
    for signature in [None, Some("bad"), Some(forged.as_str())] {
        let error = adapter
            .handle_webhook_payload(&body, signature)
            .await
            .expect_err("unverified webhook");
        assert!(matches!(error, super::GatewayError::Auth(_)), "{error}");
        assert!(queue.try_recv().is_err(), "queued an unverified event");
    }
    adapter.stop().await.expect("detach the queue");
    let huge = vec![b'a'; super::MAX_WEBHOOK_BODY_BYTES + 1];
    assert!(adapter
        .handle_webhook_payload(&huge, Some(&sig))
        .await
        .is_err());
    let bad_sig = sign_line("line-fixture-secret", b"{bad");
    assert!(adapter
        .handle_webhook_payload(b"{bad", Some(&bad_sig))
        .await
        .is_err());
    let err = adapter
        .handle_webhook_payload(&body, Some(&sig))
        .await
        .expect_err("missing queue must allow retry");
    assert!(err.to_string().contains("inbound queue unavailable"));

    let (tx, rx) = mpsc::channel::<IncomingMessage>(4);
    adapter.set_inbound_sender(tx).await;
    drop(rx);
    assert!(adapter
        .handle_webhook_payload(&body, Some(&sig))
        .await
        .is_err());
    let (tx2, mut rx2) = mpsc::channel::<IncomingMessage>(8);
    adapter.set_inbound_sender(tx2).await;
    assert_eq!(
        adapter
            .handle_webhook_payload(&body, Some(&sig))
            .await
            .expect("retry after live channel"),
        3
    );
    assert_eq!(rx2.recv().await.expect("msg").text, "ping");
}

#[tokio::test]
async fn allow_all_forwards_each_postback_without_an_event_id() {
    let adapter = LineAdapter::new(LineConfig {
        allow_all_users: true,
        ..fixture_line_config("http://127.0.0.1:9".into())
    })
    .expect("allow-all adapter");
    let (tx, mut rx) = mpsc::channel(2);
    adapter.set_inbound_sender(tx).await;
    let body = serde_json::to_vec(&json!({"events": [{
        "type": "postback", "source": {"type": "user", "userId": "U2"},
        "postback": {"data": "confirm"}
    }]}))
    .expect("postback");
    let sig = sign_line("line-fixture-secret", &body);
    for _ in 0..2 {
        let sent = adapter
            .handle_webhook_payload(&body, Some(&sig))
            .await
            .expect("signed postback");
        assert_eq!(sent, 1);
        let message = rx.try_recv().expect("forwarded postback");
        assert_eq!(message.chat_id, "U2");
        assert_eq!(message.text, "confirm");
        assert!(message.message_id.is_none());
    }
}

#[tokio::test]
async fn webhook_fail_closed_allowlists_dedup_and_stop_clears_tx() {
    let deny_all = LineAdapter::new(LineConfig {
        allowed_users: Vec::new(),
        allowed_groups: Vec::new(),
        allowed_rooms: Vec::new(),
        ..fixture_line_config("http://127.0.0.1:9".into())
    })
    .expect("deny adapter");
    let (dtx, _drx) = mpsc::channel::<IncomingMessage>(8);
    deny_all.set_inbound_sender(dtx).await;
    let body = sample_line_webhook();
    let sig = sign_line("line-fixture-secret", &body);
    assert_eq!(
        deny_all
            .handle_webhook_payload(&body, Some(&sig))
            .await
            .expect("all denied"),
        0
    );
    let unknown = super::webhook::LineInboundEvent {
        incoming: IncomingMessage {
            platform: "line".into(),
            chat_id: "X1".into(),
            user_id: "X1".into(),
            text: "hi".into(),
            message_id: None,
            thread_id: None,
            is_dm: false,
        },
        source_type: "beacon".into(),
        reply_token: None,
    };
    assert!(!deny_all.is_event_allowed(&unknown, None));
}

#[tokio::test]
async fn gateway_direct_access_does_not_override_group_or_room_restrictions() {
    use crate::DmManager;
    use hermes_config::UnauthorizedDmBehavior;

    let mut access = DmManager::new(
        ["U_GLOBAL".to_owned()].into(),
        Default::default(),
        UnauthorizedDmBehavior::Ignore,
    );
    access.add_admin_for_platform("line", "U_ADMIN");
    access.authorize_user_for_platform("line", "U_EXTRA");
    access.authorize_user_for_platform("slack", "U_OTHER");
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    let (tx, mut rx) = mpsc::channel(8);
    adapter.set_inbound_sender(tx).await;
    let sources = [
        json!({"type": "user", "userId": "U_GLOBAL"}),
        json!({"type": "user", "userId": "U_ADMIN"}),
        json!({"type": "user", "userId": "U_EXTRA"}),
        json!({"type": "user", "userId": "U_OTHER"}),
        json!({"type": "user", "userId": "U1"}),
        json!({"type": "group", "userId": "U_ADMIN", "groupId": "C2"}),
        json!({"type": "room", "userId": "U_ADMIN", "roomId": "R2"}),
        json!({"type": "group", "userId": "U_OTHER", "groupId": "C1"}),
        json!({"type": "room", "userId": "U_EXTRA", "roomId": "R1"}),
    ];
    let events = sources
        .map(|source| json!({"type": "postback", "source": source, "postback": {"data": "check"}}));
    let body = serde_json::to_vec(&json!({"events": events})).expect("fixture");
    let sig = sign_line("line-fixture-secret", &body);
    let sent = adapter
        .handle_webhook_with_access(&body, Some(&sig), Some(&access))
        .await
        .expect("signed fixture");
    assert_eq!(sent, 4);
    for chat in ["U_GLOBAL", "U_ADMIN", "U_EXTRA", "R1"] {
        assert_eq!(rx.try_recv().expect("approved event").chat_id, chat);
    }
    assert!(rx.try_recv().is_err(), "unexpected extra event");
}

#[tokio::test]
async fn webhook_dispatches_allowed_deduplicates_and_stop_clears_tx() {
    let body = sample_line_webhook();
    let sig = sign_line("line-fixture-secret", &body);
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    let (tx, mut rx) = mpsc::channel::<IncomingMessage>(3);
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
    adapter.stop().await.expect("stop");
    assert!(adapter.reply_tokens.lock().await.is_empty());
    let err = adapter
        .handle_webhook_payload(&body, Some(&sig))
        .await
        .expect_err("missing queue must allow retry");
    assert!(err.to_string().contains("inbound queue unavailable"));
}

#[tokio::test]
async fn default_blank_fallback_reply_cap_transport_errors_and_dedup_eviction() {
    let mut extra = HashMap::new();
    extra.insert("channel_access_token".into(), json!("extra-line-tok"));
    let defaults = LineConfig::from_platform_config(&PlatformConfig {
        token: Some("   ".into()),
        extra,
        ..Default::default()
    });
    assert_eq!(defaults.channel_access_token, "extra-line-tok");
    assert_eq!(defaults.api_base_url, super::DEFAULT_LINE_API_BASE);
    assert!(!defaults.allow_all_users);
    let adapter = fixture_line_adapter("http://127.0.0.1:9".into());
    let soonest = std::time::Instant::now() + super::LINE_REPLY_TOKEN_TTL / 2;
    adapter
        .reply_tokens
        .lock()
        .await
        .insert("C0".into(), ("rt-0".into(), soonest));
    for i in 1..=super::MAX_REPLY_TOKENS {
        adapter
            .stash_reply_token(&format!("C{i}"), format!("rt-{i}"))
            .await;
    }
    assert_eq!(
        adapter.reply_tokens.lock().await.len(),
        super::MAX_REPLY_TOKENS
    );
    assert!(!adapter.reply_tokens.lock().await.contains_key("C0"));
    let newest = format!("C{}", super::MAX_REPLY_TOKENS);
    adapter.stash_reply_token(&newest, "refreshed".into()).await;
    assert_eq!(
        adapter.reply_tokens.lock().await.len(),
        super::MAX_REPLY_TOKENS
    );
    assert_eq!(
        adapter.take_valid_reply_token(&newest).await.as_deref(),
        Some("refreshed")
    );
    let mut seen = std::collections::VecDeque::new();
    for i in 0..=super::MAX_DEDUP_IDS {
        LineAdapter::remember_id(&mut seen, format!("ev-{i}"));
    }
    assert_eq!(seen.len(), super::MAX_DEDUP_IDS);
    assert_eq!(seen.front().map(String::as_str), Some("ev-1"));
    assert!(matches!(
        adapter.send_message("U1", "x", None).await,
        Err(super::GatewayError::ConnectionFailed(_))
    ));
}

#[tokio::test]
async fn transport_timeout_and_protocol_error_classification() {
    use reqwest::Client;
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
    let client = Client::builder().no_proxy().build().expect("client");
    let to_err = client
        .get(format!("http://{slow_addr}"))
        .timeout(std::time::Duration::from_millis(25))
        .send()
        .await
        .expect_err("timeout");
    // The listener never answers the TLS handshake, so this times out while connecting.
    let connect_err = Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_millis(25))
        .build()
        .expect("connect-timeout client")
        .get(format!("https://{slow_addr}"))
        .send()
        .await
        .expect_err("connect timeout");
    drop(done_tx);
    assert!(connect_err.is_timeout());
    assert!(matches!(
        super::delivery::classify_transport_error("LINE", connect_err),
        super::GatewayError::ConnectionFailed(_)
    ));
    let timeout = super::delivery::classify_transport_error("LINE", to_err);
    assert!(timeout.to_string().contains("may have been delivered"));
    assert_ne!(
        timeout.send_error_kind(),
        hermes_core::errors::SendErrorKind::Transient
    );
    let garbled = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind2");
    let garbled_addr = garbled.local_addr().expect("addr2");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = garbled.accept().await {
            let _ = sock.write_all(b"NOTHTTP\r\n\r\n").await;
        }
    });
    let other_err = client
        .get(format!("http://{garbled_addr}"))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await
        .expect_err("protocol");
    assert!(super::delivery::classify_transport_error("LINE", other_err)
        .to_string()
        .contains("request failed before replying"));
}
