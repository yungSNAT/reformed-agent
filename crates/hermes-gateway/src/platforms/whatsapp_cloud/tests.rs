//! Recorded-fixture unit and HTTP tests for the Meta WhatsApp Cloud API adapter.
//!
//! Explicitly not live-tested against Meta's live WhatsApp Cloud API.

use std::collections::HashMap;

use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use hermes_config::PlatformConfig;
use hermes_core::errors::GatewayError;
use hermes_core::traits::PlatformAdapter;

use crate::gateway::IncomingMessage;

use super::webhook::{parse_webhook_messages, verify_hub_signature, verify_webhook_challenge};
use super::{WhatsAppCloudAdapter, WhatsAppCloudConfig};

#[path = "webhook_tests.rs"]
mod webhook_tests;

fn sign_body(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256={hex}")
}

#[test]
fn webhook_signature_and_challenge_verification_fail_closed() {
    let body = br#"{"entry":[]}"#;
    let sig = sign_body("app-secret-1", body);
    assert!(verify_hub_signature(body, Some(&sig), "app-secret-1"));
    assert!(verify_hub_signature(
        body,
        Some(&format!("sha256={}", sig[7..].to_ascii_uppercase())),
        "app-secret-1"
    ));
    assert!(!verify_hub_signature(
        body,
        Some("sha256=deadbeef"),
        "app-secret-1"
    ));
    assert!(!verify_hub_signature(
        body,
        Some(&format!("sha256={}", "z".repeat(64))),
        "app-secret-1"
    ));
    assert!(!verify_hub_signature(
        body,
        Some(&format!("sha256=+0{}", &sig[9..])),
        "app-secret-1"
    ));
    assert!(!verify_hub_signature(
        body,
        Some("md5=1234"),
        "app-secret-1"
    ));
    assert!(!verify_hub_signature(body, None, "app-secret-1"));
    assert!(!verify_hub_signature(body, Some(&sig), "   "));

    assert_eq!(
        verify_webhook_challenge(Some("subscribe"), Some("vt"), Some("ch-1"), "vt").as_deref(),
        Some("ch-1")
    );
    assert!(
        verify_webhook_challenge(Some("unsubscribe"), Some("vt"), Some("ch-1"), "vt").is_none()
    );
    assert!(
        verify_webhook_challenge(Some("subscribe"), Some("longer"), Some("ch-1"), "vt").is_none()
    );
    assert!(verify_webhook_challenge(Some("subscribe"), Some("vt"), Some(""), "vt").is_none());
    assert!(verify_webhook_challenge(Some("subscribe"), Some("vt"), Some("ch"), "").is_none());
}

#[test]
fn webhook_message_parsing_filters_waba_phone_and_meta_shapes() {
    let payload = json!({
        "entry": [
            {"id": "waba-other", "changes": [{"value": {
                "metadata": {"phone_number_id": "100200"},
                "messages": [
                    {"id": "w0", "from": "1555000", "type": "text", "text": {"body": "skip"}}
                ]
            }}]},
            {"id": "waba-1"},
            {"id": "waba-1", "changes": [
                {},
                {"value": {"metadata": {"phone_number_id": "100200"}, "statuses": []}}
            ]},
            {"id": "waba-1", "changes": [{"value": {
                "metadata": {"phone_number_id": "999999"},
                "messages": [
                    {"id": "w9", "from": "1555001", "type": "text", "text": {"body": "other-num"}}
                ]
            }}]},
            {"id": "waba-1", "changes": [{"value": {
                "messages": [
                    {"id": "w8", "from": "1555001", "type": "text", "text": {"body": "no-meta"}}
                ]
            }}]},
            {"id": "waba-1", "changes": [{"value": {
                "metadata": {"phone_number_id": "100200"},
                "messages": [
                    {"id": "w1", "from": "1555001", "type": "text", "text": {"body": "hello"}},
                    {"id": "w2", "from": "1555001", "type": "button", "button": {"text": "Ok"}},
                    {"id": "w3", "from": "1555001", "type": "interactive",
                     "interactive": {"button_reply": null, "list_reply": {"title": "Opt A"}}},
                    {"id": "w4", "from": "1555001", "type": "image", "image": {"caption": "Cap"}},
                    {"id": "w5", "from": "1555001", "type": "reaction"},
                    {"id": "w6", "from": "", "type": "text", "text": {"body": "no sender"}}
                ]
            }}]}
        ]
    });
    let msgs = parse_webhook_messages(&payload, Some("waba-1"), Some("100200"));
    let texts: Vec<_> = msgs.iter().map(|msg| msg.text.as_str()).collect();
    assert_eq!(texts, ["hello", "Ok", "Opt A", "Cap"]);
    assert!(parse_webhook_messages(&json!({}), None, None).is_empty());
}

#[test]
fn config_and_validators_reject_unsafe_inputs() {
    let mut extra = HashMap::new();
    extra.insert("phone_number_id".into(), json!(" 123456789 "));
    extra.insert("app_secret".into(), json!("sec-1"));
    extra.insert("verify_token".into(), json!("vt-1"));
    extra.insert("waba_id".into(), json!("waba-1"));
    extra.insert("api_version".into(), json!("v21.0"));
    extra.insert("api_base_url".into(), json!("http://127.0.0.1:9000"));
    extra.insert("allow_all_users".into(), json!(true));
    let platform = PlatformConfig {
        enabled: true,
        token: Some("wa-tok".into()),
        allowed_users: vec![" 1555001 ".into(), "  ".into()],
        extra,
        ..Default::default()
    };
    let cfg = WhatsAppCloudConfig::from_platform_config(&platform);
    assert_eq!(cfg.allowed_users, ["1555001"]);
    let dbg = format!("{cfg:?}");
    assert!(dbg.contains("access_token") && dbg.contains("fp="));
    assert!(!dbg.contains("1555001"), "{dbg}");
    assert!(!dbg.contains("wa-tok") && !dbg.contains("sec-1") && !dbg.contains("vt-1"));
    let adp = WhatsAppCloudAdapter::new(cfg.clone()).expect("adapter");
    assert_eq!(adp.config().phone_number_id, "123456789");

    for bad_base in [
        "",
        "http://graph.facebook.com",
        "https://u:p@graph.facebook.com",
        "https://user@graph.facebook.com",
        format!("https://:{}@graph.facebook.com", "pw").as_str(),
        "https://graph.facebook.com?x=1",
        "https://graph.facebook.com#frag",
        "https://graph.facebook.com\r\n",
        "not-a-url",
        "data:text/plain,x",
    ] {
        let mut bad = cfg.clone();
        bad.api_base_url = bad_base.into();
        assert!(WhatsAppCloudAdapter::new(bad).is_err(), "{bad_base:?}");
    }
    for bad_phone in ["../evil", ".", "a..b", "a/b", "123\r\n", ""] {
        let mut bad = cfg.clone();
        bad.phone_number_id = bad_phone.into();
        assert!(WhatsAppCloudAdapter::new(bad).is_err(), "{bad_phone:?}");
    }
}

#[test]
fn token_header_proxy_and_blank_fallback_are_validated() {
    let mut extra = HashMap::new();
    extra.insert("access_token".into(), json!("wa-extra-token"));
    extra.insert("phone_number_id".into(), json!("100200"));
    extra.insert("api_version".into(), json!("v21.0"));
    let cfg = WhatsAppCloudConfig::from_platform_config(&PlatformConfig {
        token: Some("   ".into()),
        extra,
        ..Default::default()
    });
    assert_eq!(cfg.access_token, "wa-extra-token");
    assert_eq!(cfg.api_base_url, super::DEFAULT_GRAPH_API_BASE);
    assert_eq!(cfg.api_version, "v21.0");
    assert_eq!(super::default_api_version(), super::DEFAULT_API_VERSION);
    assert_eq!(super::DEFAULT_API_VERSION, "v26.0");

    let mut bad_tok = cfg.clone();
    bad_tok.access_token = "bad\r\ntok".into();
    assert!(WhatsAppCloudAdapter::new(bad_tok).is_err());

    let mut bad_proxy = cfg;
    bad_proxy.proxy = crate::adapter::AdapterProxyConfig {
        http_proxy: Some("://invalid-proxy".into()),
        socks_proxy: None,
    };
    assert!(WhatsAppCloudAdapter::new(bad_proxy).is_err());
}

fn fixture_config(base_url: String) -> WhatsAppCloudConfig {
    WhatsAppCloudConfig {
        access_token: "wa-fixture-token".into(),
        phone_number_id: "100200".into(),
        api_base_url: base_url,
        api_version: "v20.0".into(),
        app_secret: Some("hook-secret".into()),
        verify_token: Some("verify-tok".into()),
        waba_id: Some("waba-1".into()),
        allowed_users: vec!["+1555001".into()],
        allow_all_users: false,
        proxy: Default::default(),
    }
}

pub(super) fn fixture_adapter(base_url: String) -> WhatsAppCloudAdapter {
    WhatsAppCloudAdapter::new(fixture_config(base_url)).expect("adapter")
}

#[tokio::test]
async fn recorded_fixture_send_file_media_validation_and_read_receipt() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v20.0/100200/messages"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"messages": [{"id": "wamid.out"}]})),
        )
        .mount(&server)
        .await;
    let adapter = fixture_adapter(server.uri());
    assert!(adapter.splits_long_messages());
    adapter
        .mark_read_with_typing("wamid.in1")
        .await
        .expect("typing receipt");
    adapter
        .send_file("+1555001", "https://files.example.test/a.pdf", Some("Doc"))
        .await
        .expect("url doc");
    assert!(adapter
        .send_file("+1555001", "/tmp/local.txt", Some("Local"))
        .await
        .is_err());
    let reqs = server.received_requests().await.expect("reqs");
    assert_eq!(reqs.len(), 2);
    assert!(reqs.iter().all(|r| {
        r.headers.get("authorization").and_then(|v| v.to_str().ok())
            == Some("Bearer wa-fixture-token")
    }));
    let parsed: Vec<serde_json::Value> = reqs
        .iter()
        .map(|r| serde_json::from_slice(&r.body).expect("json body"))
        .collect();
    assert_eq!(parsed[0]["status"], "read");
    assert_eq!(parsed[0]["typing_indicator"]["type"], "text");
    assert_eq!(
        parsed[1]["document"]["link"],
        "https://files.example.test/a.pdf"
    );
    assert_eq!(parsed[1]["document"]["caption"], "Doc");
}

#[tokio::test]
async fn graph_errors_preserve_retry_and_auth_classification() {
    for status in [401, 403, 429, 503] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).insert_header("retry-after", "17"))
            .mount(&server)
            .await;
        let err = fixture_adapter(server.uri())
            .send_message("+1555001", "test", None)
            .await
            .expect_err("Graph error");
        match status {
            401 | 403 => assert!(matches!(err, GatewayError::Auth(_))),
            429 => assert!(matches!(
                err,
                GatewayError::RateLimited {
                    retry_after_secs: Some(17)
                }
            )),
            _ => assert!(matches!(err, GatewayError::SendFailed(_))),
        }
    }
}

#[tokio::test]
async fn media_url_validator_rejects_insecure_and_userinfo_urls() {
    let adapter = fixture_adapter("http://127.0.0.1:9".into());
    for bad in [
        "http://insecure.example.test/a.png",
        "https://u:p@files.example.test/a.png",
        "https://files.example.test/a.png\r\n",
        "not-a-url",
        "",
    ] {
        assert!(adapter.send_image_url("+1555001", bad, None).await.is_err());
    }
    assert!(adapter
        .send_file("+1555001", "http://insecure.example.test/a.pdf", None)
        .await
        .is_err());
}

fn sample_webhook_body(id: &str, body: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "entry": [{"id": "waba-1", "changes": [{"value": {
            "metadata": {"phone_number_id": "100200"},
            "messages": [
                {"id": id, "from": "1555001", "type": "text", "text": {"body": body}},
                {"id": "wamid.blocked", "from": "1555999", "type": "text", "text": {"body": "blocked"}}
            ]
        }}]}]
    }))
    .expect("sample body")
}

#[tokio::test]
async fn recorded_fixture_webhook_rejects_bad_sig_oversized_and_missing_secret() {
    let adapter = fixture_adapter("http://127.0.0.1:9".into());
    let payload = sample_webhook_body("wamid.1", "hi");
    let sig = sign_body("hook-secret", &payload);
    let (tx, mut live) = mpsc::channel::<IncomingMessage>(4);
    adapter.set_inbound_sender(tx).await;
    let wrong_secret = sign_body("other-secret", &payload);
    for bad in [None, Some("sha256=bad"), Some(wrong_secret.as_str())] {
        let result = adapter.handle_webhook_payload(&payload, bad).await;
        assert!(matches!(result, Err(GatewayError::Auth(_))), "{result:?}");
    }
    assert!(live.try_recv().is_err(), "queued an unsigned message");
    adapter.stop().await.expect("detach the queue");
    let huge = vec![b'a'; super::MAX_WEBHOOK_BODY_BYTES + 1];
    assert!(adapter
        .handle_webhook_payload(&huge, Some(&sig))
        .await
        .is_err());
    let bad_sig = sign_body("hook-secret", b"{bad");
    assert!(adapter
        .handle_webhook_payload(b"{bad", Some(&bad_sig))
        .await
        .is_err());
    let err = adapter
        .handle_webhook_payload(&payload, Some(&sig))
        .await
        .expect_err("missing queue must allow retry");
    assert!(err.to_string().contains("inbound queue unavailable"));

    let (tx, rx) = mpsc::channel::<IncomingMessage>(4);
    adapter.set_inbound_sender(tx).await;
    drop(rx);
    assert!(adapter
        .handle_webhook_payload(&payload, Some(&sig))
        .await
        .is_err());
    // Retrying after closed channel must not poison dedup cache.
    let (tx2, mut rx2) = mpsc::channel::<IncomingMessage>(4);
    adapter.set_inbound_sender(tx2).await;
    assert_eq!(
        adapter
            .handle_webhook_payload(&payload, Some(&sig))
            .await
            .expect("retry after live channel"),
        1
    );
    assert_eq!(rx2.recv().await.expect("msg").text, "hi");
}

#[tokio::test]
async fn webhook_requires_app_secret_and_fails_closed_without_allowlist() {
    let payload = sample_webhook_body("wamid.2", "hi");
    let sig = sign_body("hook-secret", &payload);
    let no_secret = WhatsAppCloudAdapter::new(WhatsAppCloudConfig {
        app_secret: None,
        ..fixture_config("http://127.0.0.1:9".into())
    })
    .expect("no-secret adapter");
    assert!(no_secret
        .handle_webhook_payload(&payload, None)
        .await
        .is_err());

    let deny_default = WhatsAppCloudAdapter::new(WhatsAppCloudConfig {
        allowed_users: Vec::new(),
        allow_all_users: false,
        ..fixture_config("http://127.0.0.1:9".into())
    })
    .expect("deny adapter");
    let (dtx, _drx) = mpsc::channel::<IncomingMessage>(4);
    deny_default.set_inbound_sender(dtx).await;
    assert_eq!(
        deny_default
            .handle_webhook_payload(&payload, Some(&sig))
            .await
            .expect("denied by default"),
        0
    );
}

#[tokio::test]
async fn partial_webhook_retries_do_not_duplicate_idless_messages() {
    let payload = serde_json::to_vec(&json!({
        "entry": [{"id":"waba-1","changes":[{"field":"messages","value":{
            "metadata": {"phone_number_id":"100200"},
            "messages": [
                {"from":"1555001","type":"text","text":{"body":"first"}},
                {"id":"wamid.7","from":"1555001","type":"text","text":{"body":"second"}},
                {"id":"wamid.7","from":"1555001","type":"text","text":{"body":"duplicate"}}
            ]
        }}]}]
    }))
    .expect("batch");
    let sig = sign_body("hook-secret", &payload);
    let adapter = fixture_adapter("http://127.0.0.1:9".into());
    let (tx, mut rx) = mpsc::channel(1);
    adapter.set_inbound_sender(tx).await;
    assert!(adapter
        .handle_webhook_payload(&payload, Some(&sig))
        .await
        .is_err());
    assert!(rx.try_recv().is_err());

    let (tx, mut rx) = mpsc::channel(2);
    adapter.set_inbound_sender(tx).await;
    let count = adapter
        .handle_webhook_payload(&payload, Some(&sig))
        .await
        .expect("retry");
    assert_eq!(count, 2);
    assert_eq!(rx.try_recv().expect("first").text, "first");
    assert_eq!(rx.try_recv().expect("second").text, "second");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn webhook_dispatches_dedups_idless_and_stop_clears_tx() {
    let payload = sample_webhook_body("wamid.2", "hi");
    let sig = sign_body("hook-secret", &payload);
    let adapter = fixture_adapter("http://127.0.0.1:9".into());
    let (tx, mut rx) = mpsc::channel::<IncomingMessage>(1);
    adapter.set_inbound_sender(tx).await;
    assert_eq!(
        adapter
            .handle_webhook_payload(&payload, Some(&sig))
            .await
            .expect("first"),
        1
    );
    let duplicate = adapter.handle_webhook_payload(&payload, Some(&sig));
    let sent = tokio::time::timeout(std::time::Duration::from_secs(1), duplicate)
        .await
        .expect("duplicate cannot block on a full queue")
        .expect("dedup");
    assert_eq!(sent, 0);
    assert_eq!(rx.try_recv().expect("msg").text, "hi");
    let idless = serde_json::to_vec(&json!({
        "entry": [{"id": "waba-1", "changes": [{"value": {
            "metadata": {"phone_number_id": "100200"},
            "messages": [
                {"from": "1555001", "type": "text", "text": {"body": "no-id"}}
            ]
        }}]}]
    }))
    .expect("idless body");
    let idless_sig = sign_body("hook-secret", &idless);
    assert_eq!(
        adapter
            .handle_webhook_payload(&idless, Some(&idless_sig))
            .await
            .expect("idless"),
        1
    );
    adapter.stop().await.expect("stop");
    let err = adapter
        .handle_webhook_payload(&idless, Some(&idless_sig))
        .await
        .expect_err("missing queue must allow retry");
    assert!(err.to_string().contains("inbound queue unavailable"));
}

#[tokio::test]
async fn transport_errors_are_classified() {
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
    drop(done_tx);
    assert!(super::delivery::classify_transport_error("WA", to_err)
        .to_string()
        .contains("timed out"));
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
    assert!(super::delivery::classify_transport_error("WA", other_err)
        .to_string()
        .contains("request failed before replying"));
    let adapter = fixture_adapter("http://127.0.0.1:9".into());
    assert!(adapter.send_message("+1555001", "x", None).await.is_err());
}

#[tokio::test]
async fn allow_list_matches_numbers_with_or_without_a_plus() {
    for number in ["1555001", "+1555001"] {
        let body = String::from_utf8(sample_webhook_body("wamid.plus", "hi"))
            .expect("JSON text")
            .replace("\"1555001\"", &format!("\"{number}\""));
        let sig = sign_body("hook-secret", body.as_bytes());
        let adapter = fixture_adapter("http://127.0.0.1:9".into());
        let (tx, mut rx) = mpsc::channel::<IncomingMessage>(4);
        adapter.set_inbound_sender(tx).await;
        let forwarded = adapter
            .handle_webhook_payload(body.as_bytes(), Some(&sig))
            .await
            .expect("signed webhook");
        assert_eq!(forwarded, 1, "{number}");
        assert_eq!(rx.try_recv().expect("message").text, "hi");
    }
}
