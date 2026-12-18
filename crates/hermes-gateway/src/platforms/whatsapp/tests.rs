mod cloud_contract;
mod trust_contract;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::http_guard::test_support::{
    chunked_response, mount_redirect_trap, spawn_raw_http_once, userinfo_url,
};
use super::*;

fn config() -> WhatsAppConfig {
    WhatsAppConfig {
        token: "token".to_string(),
        phone_number_id: Some("phone-1".to_string()),
        business_account_id: None,
        api_base_url: None,
        verify_token: None,
        reply_prefix: None,
        require_mention: false,
        mention_patterns: Vec::new(),
        free_response_chats: Vec::new(),
        dm_policy: "open".to_string(),
        allow_from: Vec::new(),
        group_policy: "open".to_string(),
        group_allow_from: Vec::new(),
        proxy: AdapterProxyConfig::default(),
    }
}

fn adapter_at(base_url: String) -> WhatsAppAdapter {
    WhatsAppAdapter::new(WhatsAppConfig {
        api_base_url: Some(base_url),
        ..config()
    })
    .expect("whatsapp adapter")
}

#[test]
fn payload_builders_and_recipient_normalization() {
    let body = build_link_media_body(
        "+1 (555) 123-4567",
        "image",
        "https://example.com/preview.png",
        Some("Status update"),
    );
    assert_eq!(body["messaging_product"], "whatsapp");
    assert_eq!(body["to"], "15551234567");
    assert_eq!(body["image"]["caption"], "Status update");

    let blank = build_link_media_body(
        "15551234567",
        "image",
        "https://example.com/preview.png",
        Some("   "),
    );
    assert!(blank["image"]["caption"].is_null());

    assert_eq!(
        build_text_body("+1 555 123 4567", "hello")["to"],
        "15551234567"
    );
    assert_eq!(
        build_reaction_body("15551234567:7@s.whatsapp.net", "wamid.1", "👍")["to"],
        "15551234567"
    );
    let uploaded = build_uploaded_media_body(
        "+1 (555) 123-4567",
        "document",
        serde_json::json!({"id": "media-1"}),
    );
    assert_eq!(uploaded["document"]["id"], "media-1");

    for (raw, want) in [
        (" +1 (555) 123-4567 ", "15551234567"),
        ("1555.123.4567", "15551234567"),
        ("15551234567:11@s.whatsapp.net", "15551234567"),
        ("+15551234567@s.whatsapp.net", "15551234567"),
        ("120363001234567890@g.us", "120363001234567890@g.us"),
        ("status@broadcast", "status@broadcast"),
        ("   ", ""),
        ("abc@lid", "abc"),
        ("user@example.com", "user@example.com"),
        ("---", "---"),
        ("not-a-phone", "not-a-phone"),
    ] {
        assert_eq!(normalize_cloud_recipient(raw), want, "{raw:?}");
    }
}

#[test]
fn formatting_chunking_and_mention_cleanup() {
    let text = "## Title\nbefore **bold** and ~~gone~~ [docs](https://example.com) `**raw**`\n```python\n**raw**\n```";
    let formatted = WhatsAppAdapter::format_message(text);
    assert!(formatted.starts_with("*Title*"));
    assert!(formatted.contains("*bold*"));
    assert!(formatted.contains("~gone~"));
    assert!(formatted.contains("docs (https://example.com)"));
    assert!(formatted.contains("`**raw**`"));
    assert!(formatted.contains("```python\n**raw**\n```"));
    assert_eq!(WhatsAppAdapter::format_message(""), "");

    let adapter = WhatsAppAdapter::new(WhatsAppConfig {
        reply_prefix: Some("Hermes Bot".to_string()),
        ..config()
    })
    .expect("adapter");
    assert_eq!(
        adapter.formatted_outbound_text("**hello**"),
        "Hermes Bot\n*hello*"
    );
    assert_eq!(
        WhatsAppAdapter::split_message_chunks("ååååå", 2),
        vec!["åå", "åå", "å"]
    );
    assert!(WhatsAppAdapter::split_message_chunks("", 10).is_empty());

    let cleaned = adapter.clean_bot_mention_text(
        "@15551230000 what is the weather?",
        &serde_json::json!({"botIds": ["15551230000@s.whatsapp.net"]}),
    );
    assert_eq!(cleaned, "what is the weather?");
    assert_eq!(string_array(Some(&serde_json::json!("one"))), vec!["one"]);
    assert!(string_array(None).is_empty());
}

#[test]
fn dm_group_and_mention_policies_apply() {
    let deserialized: WhatsAppConfig =
        serde_json::from_value(serde_json::json!({ "token": "tok" })).expect("cfg");
    assert_eq!(deserialized.dm_policy, "open");
    assert_eq!(deserialized.group_policy, "open");
    let open = WhatsAppAdapter::new(deserialized).expect("open adapter");
    assert!(open.should_process_message(&serde_json::json!({
        "senderId": "15551234567", "isGroup": false, "body": "hi"
    })));
    assert!(open.should_process_message(&serde_json::json!({
        "chatId": "123@g.us", "isGroup": true, "body": "hi"
    })));

    let allowlisted = WhatsAppAdapter::new(WhatsAppConfig {
        require_mention: true,
        dm_policy: "allowlist".to_string(),
        allow_from: vec!["6281234567890".to_string()],
        group_policy: "allowlist".to_string(),
        group_allow_from: vec!["120363001234567890@g.us".to_string()],
        mention_patterns: vec![r"^\s*chompy\b".to_string()],
        ..config()
    })
    .expect("allowlisted");
    assert!(allowlisted.should_process_message(&serde_json::json!({
        "isGroup": false, "senderId": "6281234567890@s.whatsapp.net", "body": "hello"
    })));
    assert!(!allowlisted.should_process_message(&serde_json::json!({
        "isGroup": false, "senderId": "6289999999999@s.whatsapp.net", "body": "hello"
    })));
    assert!(allowlisted.should_process_message(&serde_json::json!({
        "isGroup": true, "chatId": "120363001234567890@g.us", "body": "chompy status"
    })));
    assert!(!allowlisted.should_process_message(&serde_json::json!({
        "isGroup": true, "chatId": "999999@g.us", "body": "chompy status"
    })));
}

#[test]
fn group_mention_and_quote_rules() {
    let mut cfg = config();
    cfg.require_mention = true;
    let adapter = WhatsAppAdapter::new(cfg).expect("mention adapter");
    for (payload, expected) in [
        (
            serde_json::json!({"chatId": "123@g.us", "body": "/status"}),
            true,
        ),
        (
            serde_json::json!({
                "chatId": "123@g.us", "body": "hey",
                "mentionedIds": ["bot@s.whatsapp.net"], "botIds": ["bot@s.whatsapp.net"]
            }),
            true,
        ),
        (
            serde_json::json!({
                "chatId": "123@g.us", "body": "hey",
                "quoted_participant": "bot@s.whatsapp.net", "bot_ids": "bot@s.whatsapp.net"
            }),
            true,
        ),
        (
            serde_json::json!({
                "chatId": "123@g.us", "body": "hey", "botIds": ["bot@s.whatsapp.net"]
            }),
            false,
        ),
    ] {
        assert_eq!(
            adapter.should_process_message(&payload),
            expected,
            "{payload}"
        );
    }
    assert!(build_media_part(b"x".to_vec(), "a.bin".into(), "bad\nmime").is_err());
}

#[test]
fn new_validates_api_base_url() {
    let cred = userinfo_url("https", "graph.facebook.com");
    for bad in [
        "",
        "http://graph.facebook.com/v18.0",
        cred.as_str(),
        "https://graph.facebook.com/v18.0#frag",
        "https://graph.facebook.com/v18.0\r\n",
        "http://127.1:8080",
    ] {
        let err = WhatsAppAdapter::new(WhatsAppConfig {
            api_base_url: Some(bad.to_string()),
            ..config()
        })
        .err()
        .expect("invalid api_base_url must fail");
        assert!(
            err.to_string().contains("Invalid WhatsApp API URL"),
            "{err}"
        );
    }
}

#[tokio::test]
async fn send_file_uploads_then_sends_native_image_payload() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/phone-1/media"))
        .and(header("authorization", "Bearer token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "media-123"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/phone-1/messages"))
        .and(header("authorization", "Bearer token"))
        .and(body_json(serde_json::json!({
            "messaging_product": "whatsapp",
            "to": "15551234567",
            "type": "image",
            "image": { "id": "media-123", "caption": "native caption" }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "messages": [{"id": "wamid.1"}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("tempdir");
    let image_path = dir.path().join("photo.png");
    tokio::fs::write(&image_path, b"fake-png")
        .await
        .expect("write image");
    adapter_at(server.uri())
        .send_file(
            "+1 (555) 123-4567",
            image_path.to_str().expect("utf8 path"),
            Some("native caption"),
        )
        .await
        .expect("send native image");
    server.verify().await;
}

#[tokio::test]
async fn send_file_error_and_transport_branches() {
    let no_phone = WhatsAppAdapter::new(WhatsAppConfig {
        phone_number_id: None,
        ..config()
    })
    .expect("no_phone");
    assert!(no_phone
        .send_file("15551234567", "/x.txt", None)
        .await
        .is_err());

    let server = MockServer::start().await;
    let adapter = adapter_at(server.uri());
    assert!(adapter
        .send_file("15551234567", "/nonexistent/wa.txt", None)
        .await
        .is_err());

    Mock::given(method("POST"))
        .and(path("/phone-1/media"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not-json"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().expect("tempdir");
    let txt_path = dir.path().join("note.txt");
    tokio::fs::write(&txt_path, b"hello").await.expect("write");
    let path_str = txt_path.to_str().expect("utf8 path");
    assert!(adapter
        .send_file("15551234567", path_str, None)
        .await
        .is_err());

    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let closed_addr = closed.local_addr().expect("addr");
    drop(closed);
    let closed_adapter = adapter_at(format!("http://{closed_addr}"));
    assert!(closed_adapter.mark_as_read("m1").await.is_err());
    assert!(closed_adapter
        .send_reaction("1555", "m1", "👍")
        .await
        .is_err());
    assert!(closed_adapter
        .send_file("15551234567", path_str, None)
        .await
        .is_err());
}

#[tokio::test]
async fn send_file_step2_drop_reports_error() {
    let drop_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let drop_addr = drop_listener.local_addr().expect("addr");
    let mut srv = tokio::spawn(async move {
        let timeout = std::time::Duration::from_secs(5);
        let (mut s1, _) = tokio::time::timeout(timeout, drop_listener.accept())
            .await
            .expect("accept upload timed out")
            .expect("accept upload");
        let mut buf = [0u8; 4096];
        let _ = s1.read(&mut buf).await;
        let body = r#"{"id":"m1"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = s1.write_all(resp.as_bytes()).await;
        drop(s1);
        let (s2, _) = tokio::time::timeout(timeout, drop_listener.accept())
            .await
            .expect("accept send timed out")
            .expect("accept send");
        drop(s2);
    });
    let dir = tempfile::tempdir().expect("tempdir");
    let txt_path = dir.path().join("note.txt");
    tokio::fs::write(&txt_path, b"hello").await.expect("write");
    assert!(adapter_at(format!("http://{drop_addr}"))
        .send_file("15551234567", txt_path.to_str().expect("path"), None)
        .await
        .is_err());
    let res = tokio::time::timeout(std::time::Duration::from_secs(5), &mut srv).await;
    srv.abort();
    res.expect("drop server timed out")
        .expect("drop server failed");
}

#[tokio::test]
async fn redirects_fail_closed_without_leaking_bearer_token() {
    let (origin, trap) = mount_redirect_trap("POST", "/phone-1/messages", 307).await;
    let err = adapter_at(origin.uri())
        .send_text("15551234567", "secret")
        .await
        .expect_err("307 must fail closed");
    assert!(err.to_string().contains("redirect blocked (307"), "{err}");
    origin.verify().await;
    trap.verify().await;

    let (up_origin, up_trap) = mount_redirect_trap("POST", "/phone-1/media", 302).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("doc.txt");
    tokio::fs::write(&file_path, b"data").await.expect("write");
    let up_err = adapter_at(up_origin.uri())
        .send_file("15551234567", file_path.to_str().expect("path"), None)
        .await
        .expect_err("upload redirect must fail closed");
    assert!(
        up_err.to_string().contains("redirect blocked (302"),
        "{up_err}"
    );
    up_origin.verify().await;
    up_trap.verify().await;
}

#[tokio::test]
async fn oversized_error_and_upload_json_responses_are_bounded() {
    let (err_addr, err_srv) = spawn_raw_http_once(
        b"HTTP/1.1 500 Err\r\nContent-Length: 100000\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let err = adapter_at(format!("http://{err_addr}"))
        .send_text("15551234567", "hi")
        .await
        .expect_err("500 must fail");
    assert!(
        err.to_string().contains("exceeds 65536-byte limit"),
        "{err}"
    );
    err_srv.await.expect("err srv");

    let big_chunk = vec![b'e'; http_guard::ERROR_BODY_MAX_BYTES + 32];
    let (ch_addr, ch_srv) =
        spawn_raw_http_once(chunked_response("502 Bad", &[big_chunk.as_slice()])).await;
    let ch_err = adapter_at(format!("http://{ch_addr}"))
        .send_text("15551234567", "hi")
        .await
        .expect_err("502 must fail");
    assert!(ch_err.to_string().ends_with("...[truncated]"), "{ch_err}");
    ch_srv.await.expect("ch srv");

    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("doc.txt");
    tokio::fs::write(&file_path, b"data").await.expect("write");
    let (up_addr, up_srv) = spawn_raw_http_once(
        b"HTTP/1.1 200 OK\r\nContent-Length: 3000000\r\nConnection: close\r\n\r\n".to_vec(),
    )
    .await;
    let up_err = adapter_at(format!("http://{up_addr}"))
        .send_file("15551234567", file_path.to_str().expect("path"), None)
        .await
        .expect_err("oversized upload JSON must fail");
    assert!(
        up_err.to_string().contains("WhatsApp upload parse failed:"),
        "{up_err}"
    );
    up_srv.await.expect("up srv");
}
