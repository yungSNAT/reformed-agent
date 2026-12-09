//! Targeted coverage tests for Webhook V2 header edge cases, clock/store fail-closed paths and oversized heads.

#![cfg(feature = "webhook")]

use std::sync::Arc;

use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use hermes_core::traits::PlatformAdapter;
use hermes_gateway::platforms::webhook::{
    WebhookAdapter, WebhookConfig, WebhookReplayStore, WebhookSignatureScheme,
};
use hermes_gateway::platforms::webhook_auth::{verify_pinned_auth, ParsedHeaders};

const NOW: i64 = 1_760_000_000;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn sign_v2(secret: &str, ts: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(ts.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn strict_headers_reject_empty_and_bare_lf_lines_and_svix_accepts_raw_secret() {
    assert!(
        ParsedHeaders::parse_strict(b"POST /webhook HTTP/1.1\r\nHost: a\r\n\r\nHost: b").is_err()
    );
    assert!(ParsedHeaders::parse_strict(b"POST /webhook HTTP/1.1\r\nHost: a\nX-Foo: b").is_err());

    let raw_secret = "plain-non-whsec-secret-value-1234";
    let body = br#"{"event":"ping"}"#;
    let id = "msg_raw_1";
    let ts = NOW.to_string();
    let mut mac = Hmac::<Sha256>::new_from_slice(raw_secret.as_bytes()).unwrap();
    mac.update(format!("{id}.{ts}.").as_bytes());
    mac.update(body);
    let sig = format!(
        "v1,{}",
        base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
    );
    let raw_head = format!(
        "POST /webhook HTTP/1.1\r\nHost: localhost\r\nsvix-id: {id}\r\nsvix-timestamp: {ts}\r\nsvix-signature: {sig}"
    );
    let (_, _, hdrs) = ParsedHeaders::parse_strict(raw_head.as_bytes()).unwrap();
    assert!(
        verify_pinned_auth(WebhookSignatureScheme::Svix, &hdrs, body, raw_secret, NOW).is_some()
    );
}

async fn send_raw(port: u16, req: &[u8]) -> String {
    let mut stream = None;
    for _ in 0..10 {
        match TcpStream::connect(("127.0.0.1", port)).await {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
        }
    }
    let mut stream = stream.expect("connect to webhook adapter");
    stream.write_all(req).await.unwrap();
    let _ = stream.shutdown().await;
    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp).await;
    String::from_utf8_lossy(&resp).into_owned()
}

fn make_cfg(port: u16, secret: &str, db_path: std::path::PathBuf) -> WebhookConfig {
    WebhookConfig {
        host: "127.0.0.1".into(),
        port,
        path: "/webhook".into(),
        secret: secret.into(),
        signature_scheme: WebhookSignatureScheme::Generic,
        profile: "cov".into(),
        replay_store_path: Some(db_path),
        invalid_config_error: None,
        rate_limit: 60,
        max_body_bytes: 1024,
        routes: std::collections::BTreeMap::new(),
    }
}

#[tokio::test]
async fn webhook_adapter_covers_oversized_head_duplicate_headers_clock_and_replay_store() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("replay.sqlite3");
    let store = Arc::new(WebhookReplayStore::open(db_path.clone()).unwrap());
    let secret = "fixture-secret-v2-coverage-123456";

    let port_nc = free_port();
    let cfg_nc = make_cfg(port_nc, secret, db_path.clone());

    // 1. Clock unavailable fails closed with 404; with_replay_store builder exercised.
    let adapter_no_clock = WebhookAdapter::new(cfg_nc)
        .with_replay_store(Arc::clone(&store))
        .with_clock(Arc::new(|| None));
    adapter_no_clock.start().await.unwrap();
    let body = br#"{"ok":true}"#;
    let sig = sign_v2(secret, &NOW.to_string(), body);
    let req = format!(
        "POST /webhook HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nX-Webhook-Timestamp: {NOW}\r\nX-Webhook-Signature-V2: sha256={sig}\r\n\r\n",
        body.len()
    );
    let mut full_req = req.into_bytes();
    full_req.extend_from_slice(body);
    let resp_nc = send_raw(port_nc, &full_req).await;
    assert!(resp_nc.starts_with("HTTP/1.1 404"), "{resp_nc}");
    adapter_no_clock.stop().await.unwrap();

    // 2. Oversized request head (both with and without CRLFCRLF) & duplicate delivery/event headers.
    let port = free_port();
    let cfg = make_cfg(port, secret, db_path);
    let adapter = WebhookAdapter::new(cfg)
        .with_replay_store(store)
        .with_clock(Arc::new(|| Some(NOW)));
    adapter.start().await.unwrap();

    let big_no_end = format!(
        "POST /webhook HTTP/1.1\r\nHost: a\r\nX-Pad: {}",
        "A".repeat(20_000)
    );
    let r1 = send_raw(port, big_no_end.as_bytes()).await;
    assert!(r1.contains("request head too large"), "{r1}");

    let big_with_end = format!(
        "POST /webhook HTTP/1.1\r\nHost: a\r\nX-Pad: {}\r\n\r\n",
        "B".repeat(17_000)
    );
    let r2 = send_raw(port, big_with_end.as_bytes()).await;
    assert!(r2.contains("request head too large"), "{r2}");

    for hdr_name in ["X-GitHub-Delivery", "X-GitHub-Event", "webhook-id"] {
        let dup_req = format!(
            "POST /webhook HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nX-Webhook-Timestamp: {NOW}\r\nX-Webhook-Signature-V2: sha256={sig}\r\n{hdr_name}: one\r\n{hdr_name}: two\r\n\r\n",
            body.len()
        );
        let mut bytes = dup_req.into_bytes();
        bytes.extend_from_slice(body);
        let r = send_raw(port, &bytes).await;
        assert!(r.starts_with("HTTP/1.1 400"), "header {hdr_name}: {r}");
    }

    adapter.stop().await.unwrap();
}
