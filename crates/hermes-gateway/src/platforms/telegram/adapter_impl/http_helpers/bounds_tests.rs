// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Duration;

use reqwest::Client;
use tokio::task::JoinHandle;

use super::*;
use crate::platforms::send_limit::{counted_from, limit_send};
use crate::relay::http_guard_tests::{
    await_server, declared_length_only_response, fixed_length_response, loopback_client,
    oversize_chunked_response, spawn_raw_http_server,
};

const FIXTURE_TOKEN: &str = "fixture-telegram-secret-0451";

async fn spawn_telegram_fixture(
    replies: Vec<Vec<u8>>,
    method: &str,
) -> (TelegramAdapter, String, JoinHandle<()>) {
    let (addr, server) = spawn_raw_http_server(replies).await;
    let config: TelegramConfig = serde_json::from_value(serde_json::json!({
        "token": FIXTURE_TOKEN,
        "command_menu_enabled": false,
    }))
    .expect("fixture TelegramConfig");
    let mut adapter = TelegramAdapter::new(config).expect("fixture TelegramAdapter");
    adapter.api_base = format!("http://{addr}/bot{FIXTURE_TOKEN}");
    adapter.client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("fixture loopback client");
    let endpoint = format!("{}/{method}", adapter.api_base);
    (adapter, endpoint, server)
}

async fn write_multipart_fixture() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("note.txt");
    tokio::fs::write(&file, b"payload")
        .await
        .expect("write fixture");
    let path = file.to_str().expect("utf8 path").to_string();
    (dir, path)
}

fn closed_local_port_url() -> String {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    let addr = listener.local_addr().expect("ephemeral addr");
    drop(listener);
    format!("http://{addr}")
}

fn assert_no_token_leak(err: &GatewayError, expected_fragment: &str) {
    let msg = err.to_string();
    assert!(
        msg.contains(expected_fragment) && !msg.contains(FIXTURE_TOKEN),
        "unexpected error text: {msg}"
    );
}

#[tokio::test]
async fn a_wait_that_telegram_asks_for_starts_the_send_limit_again() {
    let replies = vec![
        fixed_length_response(
            "429 Too Many Requests",
            br#"{"ok":false,"parameters":{"retry_after":0}}"#,
        ),
        fixed_length_response("200 OK", br#"{"ok":true,"result":true}"#),
    ];
    let (adapter, endpoint, server) = spawn_telegram_fixture(replies, "sendMessage").await;
    let send = async {
        let began = counted_from();
        let payload = serde_json::json!({"chat_id": "1", "text": "ping"});
        let sent = adapter.post_json::<bool>(&endpoint, &payload).await;
        assert!(sent.expect("sent after the wait").ok);
        assert!(counted_from() > began);
        Ok(())
    };
    limit_send(send).await.unwrap();
    await_server(server).await;
}

#[tokio::test]
async fn telegram_post_json_retries_429_and_bounds_oversize_rate_limit_body() {
    let retry_zero = fixed_length_response(
        "429 Too Many Requests",
        br#"{"ok":false,"parameters":{"retry_after":0}}"#,
    );
    let ok_reply = fixed_length_response("200 OK", br#"{"ok":true,"result":true}"#);
    let replies = vec![
        retry_zero.clone(),
        ok_reply,
        retry_zero.clone(),
        retry_zero.clone(),
        retry_zero.clone(),
        retry_zero,
        declared_length_only_response("429 Too Many Requests", SMALL_HTTP_BODY_MAX_BYTES + 1),
        oversize_chunked_response("429 Too Many Requests", SMALL_HTTP_BODY_MAX_BYTES),
    ];
    let (adapter, endpoint, server) = spawn_telegram_fixture(replies, "sendMessage").await;
    let payload = serde_json::json!({"chat_id": "1", "text": "ping"});

    let retried: TelegramResponse<bool> = adapter
        .post_json(&endpoint, &payload)
        .await
        .expect("429 retry should succeed on second attempt");
    assert!(retried.ok);

    let exhausted = adapter
        .post_json::<bool>(&endpoint, &payload)
        .await
        .expect_err("excess 429 retries must fail with RateLimited");
    assert!(matches!(
        exhausted,
        GatewayError::RateLimited {
            retry_after_secs: Some(0)
        }
    ));

    let raw_client = loopback_client();
    for label in ["declared oversize 429", "chunked oversize 429"] {
        let resp = raw_client.get(&endpoint).send().await.expect(label);
        assert_eq!(TelegramAdapter::read_rate_limit_retry_after(resp).await, 5);
    }

    await_server(server).await;
}

#[tokio::test]
async fn telegram_post_json_bounds_error_and_4mib_json_bodies() {
    let replies = vec![
        fixed_length_response("500 Internal Server Error", b"upstream error"),
        declared_length_only_response("502 Bad Gateway", SMALL_HTTP_BODY_MAX_BYTES + 1),
        oversize_chunked_response("502 Bad Gateway", SMALL_HTTP_BODY_MAX_BYTES),
        declared_length_only_response("200 OK", PLATFORM_JSON_MAX_BYTES + 1),
        oversize_chunked_response("200 OK", PLATFORM_JSON_MAX_BYTES),
    ];
    let (adapter, endpoint, server) = spawn_telegram_fixture(replies, "getMe").await;
    let payload = serde_json::json!({});

    let err_500 = adapter
        .post_json::<bool>(&endpoint, &payload)
        .await
        .expect_err("500 must fail");
    assert_no_token_leak(&err_500, "upstream error");

    for label in ["declared 502", "chunked 502"] {
        let err = adapter
            .post_json::<bool>(&endpoint, &payload)
            .await
            .expect_err(label);
        assert_no_token_leak(&err, "65536");
    }

    for label in ["declared 4MiB", "chunked 4MiB"] {
        let err = adapter
            .post_json::<bool>(&endpoint, &payload)
            .await
            .expect_err(label);
        assert!(matches!(err, GatewayError::SendFailed(_)));
        assert_no_token_leak(&err, "4194304");
    }

    await_server(server).await;
}

#[tokio::test]
async fn telegram_post_json_timeout_and_transport_error_classification() {
    let replies = vec![
        fixed_length_response("200 OK", br#"{"ok":true,"result":true}"#),
        Vec::new(),
    ];
    let (adapter, endpoint, server) = spawn_telegram_fixture(replies, "getMe").await;
    let payload = serde_json::json!({});

    let with_timeout: TelegramResponse<bool> = adapter
        .post_json_with_request_timeout(&endpoint, &payload, Some(Duration::from_secs(5)))
        .await
        .expect("explicit request timeout succeeds");
    assert!(with_timeout.ok);

    let dropped = adapter
        .post_json::<bool>(&endpoint, &payload)
        .await
        .expect_err("dropped response must classify as SendFailed");
    assert!(matches!(dropped, GatewayError::SendFailed(_)));
    assert_no_token_leak(&dropped, "Telegram API request failed");

    let closed_endpoint = format!("{}/bot{FIXTURE_TOKEN}/getMe", closed_local_port_url());
    let connect_err = adapter
        .post_json::<bool>(&closed_endpoint, &payload)
        .await
        .expect_err("refused connect must classify as ConnectionFailed");
    assert!(matches!(connect_err, GatewayError::ConnectionFailed(_)));
    assert_no_token_leak(&connect_err, "Telegram API request failed");

    await_server(server).await;
}

#[tokio::test]
async fn telegram_multipart_bounds_429_and_4mib_json_responses() {
    let replies = vec![
        fixed_length_response(
            "429 Too Many Requests",
            br#"{"ok":false,"parameters":{"retry_after":9}}"#,
        ),
        declared_length_only_response("429 Too Many Requests", SMALL_HTTP_BODY_MAX_BYTES + 1),
        declared_length_only_response("200 OK", PLATFORM_JSON_MAX_BYTES + 1),
        oversize_chunked_response("200 OK", PLATFORM_JSON_MAX_BYTES),
    ];
    let (adapter, _, server) = spawn_telegram_fixture(replies, "sendDocument").await;
    let (_dir, path) = write_multipart_fixture().await;

    let rate_limited = adapter
        .send_document("123", &path, None)
        .await
        .expect_err("429 with retry_after");
    assert!(matches!(
        rate_limited,
        GatewayError::RateLimited {
            retry_after_secs: Some(9)
        }
    ));

    let rate_over = adapter
        .send_document("123", &path, None)
        .await
        .expect_err("oversize 429 falls back to None");
    assert!(matches!(
        rate_over,
        GatewayError::RateLimited {
            retry_after_secs: None
        }
    ));

    for label in ["multipart declared 4MiB", "multipart chunked 4MiB"] {
        let err = adapter
            .send_document("123", &path, None)
            .await
            .expect_err(label);
        assert!(matches!(err, GatewayError::SendFailed(_)));
        assert_no_token_leak(&err, "4194304");
    }

    await_server(server).await;
}

#[tokio::test]
async fn telegram_multipart_handles_options_missing_result_and_api_errors() {
    let replies = vec![
        fixed_length_response("200 OK", br#"{"ok":true,"result":{"message_id":42}}"#),
        fixed_length_response("200 OK", br#"{"ok":true,"description":"empty result"}"#),
        fixed_length_response("200 OK", br#"{"ok":false,"description":"bad media"}"#),
    ];
    let (adapter, _, server) = spawn_telegram_fixture(replies, "sendDocument").await;
    let (_dir, path) = write_multipart_fixture().await;

    let msg_id = adapter
        .send_document_with_options("123", &path, Some("hello"), Some(5), Some(7))
        .await
        .expect("valid multipart send");
    assert_eq!(msg_id, 42);

    let no_msg = adapter
        .send_document("123", &path, None)
        .await
        .expect_err("ok without result");
    assert!(no_msg.to_string().contains("empty result"));

    let not_ok = adapter
        .send_document("123", &path, None)
        .await
        .expect_err("ok false");
    assert!(not_ok.to_string().contains("bad media"));

    await_server(server).await;
}
