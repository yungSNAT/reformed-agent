// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::api_bridge::CodexProvider;
use crate::provider::{AnthropicProvider, GenericProvider, OpenRouterProvider};
use hermes_core::{LlmProvider, Message};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build loopback client")
}

/// Answers one request with `raw` and closes the connection.
async fn serve_raw(raw: Vec<u8>) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept test client");
        let mut request = vec![0u8; 65536];
        let _ = socket.read(&mut request).await;
        socket.write_all(&raw).await.expect("write raw response");
        socket.flush().await.expect("flush raw response");
    });
    test_client()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("fetch test response")
}

fn encode_chunk(data: &[u8]) -> Vec<u8> {
    [
        format!("{:x}\r\n", data.len()).into_bytes(),
        data.to_vec(),
        b"\r\n".to_vec(),
    ]
    .concat()
}

/// Sends chunked HTTP `status_line` responses, coalescing headers with chunk 0 so the first chunk
/// cannot race the client return, pacing later chunks by `gap`, then stalling until signalled.
/// Pauses the clock once the response has arrived, so deadlines pass without a real wait.
async fn serve_stalled_chunks(
    status_line: &str,
    chunks: Vec<Vec<u8>>,
    gap: Duration,
) -> (reqwest::Response, tokio::sync::oneshot::Sender<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let header = format!(
        "HTTP/1.1 {status_line}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n"
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept test client");
        let mut request = vec![0u8; 65536];
        let _ = socket.read(&mut request).await;
        let mut iter = chunks.into_iter();
        let mut initial = header.into_bytes();
        if let Some(first) = iter.next() {
            initial.extend_from_slice(&encode_chunk(&first));
        }
        if socket.write_all(&initial).await.is_err() || socket.flush().await.is_err() {
            return;
        }
        for part in iter {
            if !gap.is_zero() {
                tokio::time::sleep(gap).await;
            }
            let frame = encode_chunk(&part);
            if socket.write_all(&frame).await.is_err() || socket.flush().await.is_err() {
                return;
            }
        }
        let _ = release_rx.await;
    });
    let response = test_client()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("fetch stalled response");
    tokio::time::pause();
    (response, release_tx)
}

#[tokio::test]
async fn stalled_partial_error_body_times_out_promptly_and_keeps_bytes() {
    let (response, release_tx) = serve_stalled_chunks(
        "500 Internal Server Error",
        vec![b"partial-err".to_vec()],
        Duration::ZERO,
    )
    .await;
    let body = tokio::time::timeout(
        Duration::from_millis(500),
        read_bounded_error_body_with_deadline(response, 64, Duration::from_millis(50)),
    )
    .await
    .expect("partial stalled error body must time out promptly");
    assert_eq!(body, "partial-err...[truncated]");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn stalled_empty_error_body_times_out_promptly_with_no_body() {
    let (response, release_tx) =
        serve_stalled_chunks("500 Internal Server Error", vec![], Duration::ZERO).await;
    let body = tokio::time::timeout(
        Duration::from_millis(500),
        read_bounded_error_body_with_deadline(response, 64, Duration::from_millis(50)),
    )
    .await
    .expect("empty stalled error body must time out promptly");
    assert_eq!(body, "<no body>");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn error_body_deadline_reader_handles_utf8_truncation_and_zero_limit() {
    let deadline = Duration::from_secs(2);
    // "aé" is 3 bytes (`61 c3 a9`); capping at 2 bytes cuts inside `é` and must not panic.
    let mut utf8_raw = b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 3\r\n\r\n".to_vec();
    utf8_raw.extend_from_slice("a\u{00e9}".as_bytes());
    let utf8_resp = serve_raw(utf8_raw).await;
    assert_eq!(
        read_bounded_error_body_with_deadline(utf8_resp, 2, deadline).await,
        "a\u{fffd}...[truncated]"
    );

    let zero =
        serve_raw(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 1\r\n\r\nx".to_vec())
            .await;
    assert_eq!(
        read_bounded_error_body_with_deadline(zero, 0, deadline).await,
        "...[truncated]"
    );
}

#[tokio::test]
async fn error_body_deadline_is_whole_body_not_per_chunk() {
    let mut chunks = vec![b"c1".to_vec()];
    chunks.resize(10, b"x".to_vec());
    let (response, release_tx) = serve_stalled_chunks(
        "500 Internal Server Error",
        chunks,
        Duration::from_millis(100),
    )
    .await;
    let body = tokio::time::timeout(
        Duration::from_millis(800),
        read_bounded_error_body_with_deadline(response, 64, Duration::from_millis(150)),
    )
    .await
    .expect("whole-body deadline must fire before all paced chunks finish");
    assert!(body.starts_with("c1"), "{body:?}");
    assert!(body.ends_with("...[truncated]"), "{body:?}");
    assert!(!body.contains("xxxxxxxxx"), "{body:?}");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn stalled_error_status_is_reported_at_the_default_deadline() {
    let (response, _release_tx) = serve_stalled_chunks(
        "503 Service Unavailable",
        vec![b"partial".to_vec()],
        Duration::ZERO,
    )
    .await;
    let started = tokio::time::Instant::now();
    let error = tokio::time::timeout(Duration::from_secs(60), SseEvents::open(response, ""))
        .await
        .expect("the default deadline must end a stalled error body")
        .err()
        .expect("a 503 response opened as an event stream");
    let waited = started.elapsed();
    assert_eq!(
        error.to_string(),
        AgentError::LlmApi("API error 503 Service Unavailable: partial...[truncated]".into())
            .to_string()
    );
    assert_eq!(waited.as_secs(), 10, "{waited:?}");
}

#[tokio::test]
async fn non_streaming_providers_read_error_bodies_through_the_bounded_reader() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(500).set_body_string("x".repeat(MAX_ERROR_BODY_BYTES + 1)),
        )
        .mount(&server)
        .await;
    let url = server.uri();
    let providers: [(&str, Box<dyn LlmProvider>); 4] = [
        (
            "generic",
            Box::new(GenericProvider::new(url.as_str(), "key", "fixture-model")),
        ),
        (
            "anthropic",
            Box::new(AnthropicProvider::new("key").with_base_url(url.as_str())),
        ),
        (
            "openrouter",
            Box::new(OpenRouterProvider::new("key").with_base_url(url.as_str())),
        ),
        (
            "codex",
            Box::new(CodexProvider::new("key").with_base_url(url.as_str())),
        ),
    ];
    let expected = AgentError::LlmApi(format!(
        "API error 500 Internal Server Error: {}...[truncated]",
        "x".repeat(MAX_ERROR_BODY_BYTES)
    ))
    .to_string();
    for (name, provider) in providers {
        let error = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .expect_err("a 500 response must fail the turn");
        assert!(
            error.to_string() == expected,
            "{name} read an unbounded body"
        );
    }
}
