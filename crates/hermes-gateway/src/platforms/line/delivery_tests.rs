// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Outbound batching, reply-token fallback and partial-delivery tests on recorded responses.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use hermes_core::errors::{GatewayError, SendErrorKind};
use hermes_core::traits::PlatformAdapter;

use super::fixture_line_adapter;
use crate::platforms::line::delivery::classify_transport_error;
use crate::platforms::line::{LineAdapter, LINE_MAX_MESSAGES_PER_CALL, MAX_LINE_BUBBLE_CHARS};

const REPLY: &str = "/v2/bot/message/reply";
const PUSH: &str = "/v2/bot/message/push";

async fn mount(server: &MockServer, endpoint: &str, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(response)
        .mount(server)
        .await;
}

fn ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({}))
}

/// Return each recorded call as its path and JSON body.
async fn calls(server: &MockServer) -> Vec<(String, Value)> {
    server
        .received_requests()
        .await
        .expect("request recording")
        .iter()
        .map(|request| {
            let body = serde_json::from_slice(&request.body).expect("LINE request JSON");
            (request.url.path().to_owned(), body)
        })
        .collect()
}

fn texts(body: &Value) -> Vec<&str> {
    body["messages"]
        .as_array()
        .expect("message batch")
        .iter()
        .filter_map(|message| message["text"].as_str())
        .collect()
}

fn bubbles(count: usize) -> String {
    "x".repeat(MAX_LINE_BUBBLE_CHARS * count)
}

async fn adapter_with_token(base_url: String) -> LineAdapter {
    let adapter = fixture_line_adapter(base_url);
    adapter.stash_reply_token("U1", "reply-token".into()).await;
    adapter
}

#[tokio::test]
async fn rejected_reply_token_pushes_the_same_batch_once() {
    for push_status in [200, 400] {
        let server = MockServer::start().await;
        mount(&server, REPLY, ResponseTemplate::new(400)).await;
        mount(&server, PUSH, ResponseTemplate::new(push_status)).await;
        let adapter = adapter_with_token(server.uri()).await;

        let result = adapter.send_message("U1", "hello", None).await;

        assert_eq!(result.is_ok(), push_status == 200, "{result:?}");
        let calls = calls(&server).await;
        let paths: Vec<&str> = calls.iter().map(|(path, _)| path.as_str()).collect();
        assert_eq!(paths, [REPLY, PUSH]);
        assert_eq!(calls[0].1["messages"], calls[1].1["messages"]);
        assert_eq!(calls[1].1["to"], "U1");
    }
}

#[tokio::test]
async fn other_reply_statuses_are_not_pushed() {
    for status in [401, 403, 409, 429, 500, 503] {
        let server = MockServer::start().await;
        mount(&server, REPLY, ResponseTemplate::new(status)).await;
        mount(&server, PUSH, ok()).await;
        let adapter = adapter_with_token(server.uri()).await;

        adapter
            .send_message("U1", "hello", None)
            .await
            .expect_err("reply failure");

        let calls = calls(&server).await;
        assert_eq!(calls.len(), 1, "HTTP {status}: {calls:?}");
        assert_eq!(calls[0].0, REPLY);
    }
}

#[tokio::test]
async fn timed_out_reply_is_not_pushed() {
    let server = MockServer::start().await;
    mount(&server, REPLY, ok().set_delay(Duration::from_secs(30))).await;
    mount(&server, PUSH, ok()).await;
    let mut adapter = adapter_with_token(server.uri()).await;
    adapter.client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(500))
        .build()
        .expect("client");

    let error = adapter
        .send_message("U1", "hello", None)
        .await
        .expect_err("timeout");

    assert!(
        error.to_string().contains("may have been delivered"),
        "{error}"
    );
    assert_ne!(error.send_error_kind(), SendErrorKind::Transient);
    let calls = calls(&server).await;
    assert!(calls.iter().all(|(path, _)| path == REPLY), "{calls:?}");
}

#[tokio::test]
async fn dropped_reply_connection_is_not_pushed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&requests);
    let server = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buffer = [0_u8; 4096];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
            recorded.lock().expect("request log").push(head);
        }
    });
    let adapter = adapter_with_token(format!("http://{address}")).await;

    adapter
        .send_message("U1", "hello", None)
        .await
        .expect_err("dropped connection");

    server.abort();
    let requests = requests.lock().expect("request log");
    assert!(!requests.is_empty());
    assert!(
        requests.iter().all(|head| !head.contains(PUSH)),
        "{requests:?}"
    );
}

#[tokio::test]
async fn leading_blank_lines_do_not_produce_an_empty_bubble() {
    let server = MockServer::start().await;
    mount(&server, PUSH, ok()).await;
    let adapter = fixture_line_adapter(server.uri());
    let words = "x".repeat(4_600);
    let padded = format!("\n\n{words}");

    adapter
        .send_message("U1", &padded, None)
        .await
        .expect("padded text");
    let interior = format!("start {words}\n\n{words}");
    adapter
        .send_image_url("U1", "https://img.example.test/p.png", Some(&interior))
        .await
        .expect("padded caption");

    let calls = calls(&server).await;
    let sent: Vec<Vec<&str>> = calls.iter().map(|(_, body)| texts(body)).collect();
    assert!(
        sent.iter().flatten().all(|text| !text.trim().is_empty()),
        "sent an empty bubble"
    );
    assert_eq!(sent[0].concat(), words);
    assert_eq!(sent[1].concat(), format!("start{words}{words}"));
}

#[tokio::test]
async fn image_urls_are_sent_percent_encoded() {
    let server = MockServer::start().await;
    mount(&server, PUSH, ok()).await;

    fixture_line_adapter(server.uri())
        .send_image_url("U1", "https://img.example.test/日本 1.png", None)
        .await
        .expect("image");

    let calls = calls(&server).await;
    let image = &calls[0].1["messages"][0];
    for field in ["originalContentUrl", "previewImageUrl"] {
        assert_eq!(
            image[field],
            "https://img.example.test/%E6%97%A5%E6%9C%AC%201.png"
        );
    }
}

#[tokio::test]
async fn each_call_carries_at_most_five_messages() {
    let server = MockServer::start().await;
    mount(&server, PUSH, ok()).await;
    let adapter = fixture_line_adapter(server.uri());

    adapter
        .send_message("U1", &bubbles(12), None)
        .await
        .expect("three batches");

    let calls = calls(&server).await;
    let sizes: Vec<usize> = calls.iter().map(|(_, body)| texts(body).len()).collect();
    assert_eq!(sizes, [5, 5, 2]);
}

#[tokio::test]
async fn expired_reply_token_is_never_used() {
    let server = MockServer::start().await;
    mount(&server, REPLY, ok()).await;
    mount(&server, PUSH, ok()).await;
    let adapter = fixture_line_adapter(server.uri());
    let expired = ("expired-token".to_owned(), Instant::now());
    adapter
        .reply_tokens
        .lock()
        .await
        .insert("U1".into(), expired);

    adapter
        .send_message("U1", "hello", None)
        .await
        .expect("push");

    let calls = calls(&server).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, PUSH);
}

#[tokio::test]
async fn later_batch_failure_reports_what_was_delivered() {
    for status in [401, 429, 503] {
        let server = MockServer::start().await;
        mount(&server, REPLY, ok()).await;
        let failure = ResponseTemplate::new(status).insert_header("retry-after", "7");
        mount(&server, PUSH, failure).await;
        let adapter = adapter_with_token(server.uri()).await;

        let error = adapter
            .send_message("U1", &bubbles(LINE_MAX_MESSAGES_PER_CALL + 2), None)
            .await
            .expect_err("second batch");

        let rendered = error.to_string();
        assert!(
            rendered.contains("5 of 7 messages already delivered"),
            "HTTP {status}: {rendered}"
        );
        assert_eq!(matches!(error, GatewayError::Auth(_)), status == 401);
        assert_eq!(rendered.contains("retry after 7s"), status == 429);
    }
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
        .timeout(Duration::from_millis(25))
        .send()
        .await
        .expect_err("timeout");
    // The listener never answers the TLS handshake, so this times out while connecting.
    let connect_err = Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(25))
        .build()
        .expect("connect-timeout client")
        .get(format!("https://{slow_addr}"))
        .send()
        .await
        .expect_err("connect timeout");
    drop(done_tx);
    assert!(connect_err.is_timeout());
    assert!(matches!(
        classify_transport_error("LINE", connect_err),
        GatewayError::ConnectionFailed(_)
    ));
    let timeout = classify_transport_error("LINE", to_err);
    assert!(timeout.to_string().contains("may have been delivered"));
    assert_ne!(timeout.send_error_kind(), SendErrorKind::Transient);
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
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .expect_err("protocol");
    assert!(classify_transport_error("LINE", other_err)
        .to_string()
        .contains("request failed before replying"));
}
