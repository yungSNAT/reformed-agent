// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[tokio::test]
async fn minimax_accepts_responses_exactly_at_each_limit() {
    let backend = loopback_backend("http://localhost");
    assert_eq!(backend.max_response_bytes, 33_554_432);
    assert_eq!(backend.max_error_bytes, 65_536);
    let server = start_mock_post(ResponseTemplate::new(200).set_body_bytes(b"data"), 2, None).await;
    let client = build_minimax_client(Client::builder(), true).unwrap();
    let endpoint = format!("{}/v1/t2a_v2", server.uri());
    let response = client.post(&endpoint).send().await.unwrap();
    assert_eq!(response.content_length(), Some(4));
    assert_eq!(
        http_guard::read_bounded_success_body(response, 4, "")
            .await
            .unwrap(),
        b"data"
    );
    let response = client.post(&endpoint).send().await.unwrap();
    assert_eq!(
        http_guard::read_bounded_error_detail(response, 4, "").await,
        "data"
    );
}

#[tokio::test]
async fn minimax_masks_a_key_that_straddles_the_error_preview() {
    let body = format!("Bearer {} loopback-only", "x".repeat(2634));
    let server = start_mock_post(ResponseTemplate::new(401).set_body_string(body), 1, None).await;
    let msg = synth_err(&loopback_backend(&server.uri()), "hello", None).await;
    assert_eq!(
        msg,
        "MiniMax HTTP 401 Unauthorized: Bearer [REDACTED] [REDACTED]"
    );
}

#[tokio::test]
async fn minimax_omits_incomplete_and_oversized_chunked_error_details() {
    for (tail, expected) in [
        (
            "2\r\nab\r\n3\r\ncde\r\n0\r\n\r\n",
            "error body exceeded 4 byte limit",
        ),
        ("2\r\nab\r\n", "error body read failed"),
    ] {
        let reply =
            format!("HTTP/1.1 503 Service Unavailable\r\nTransfer-Encoding: chunked\r\n\r\n{tail}");
        let (addr, task) = spawn_raw_http_reply(reply.into_bytes(), true).await;
        let backend = loopback_addr(addr).with_body_limits(128, 4);
        let msg = synth_err(&backend, "hi", None).await;
        assert_eq!(
            msg,
            format!("MiniMax HTTP 503 Service Unavailable: {expected}")
        );
        task.await.unwrap();
    }
}

#[tokio::test]
async fn minimax_http_error_detail_is_bounded_and_masks_long_keys() {
    let body = ResponseTemplate::new(503).set_body_string("é".repeat(10_000));
    let server = start_mock_post(body, 1, None).await;
    let msg = synth_err(&loopback_backend(&server.uri()), "hello", None).await;
    let exp_503 = format!("MiniMax HTTP 503 Service Unavailable: {}", "é".repeat(500));
    assert_eq!(msg, exp_503);

    let key = format!("key-{}", "0123456789".repeat(20));
    let key_body = ResponseTemplate::new(401).set_body_string(key.repeat(60));
    let key_server = start_mock_post(key_body, 1, None).await;
    let backend = backend_with_key(&key, &format!("{}/v1/t2a_v2", key_server.uri()));
    let mask_msg = synth_err(&backend, "hello", None).await;
    let exp_401 = format!("MiniMax HTTP 401 Unauthorized: {}", "[REDACTED]".repeat(50));
    assert_eq!(mask_msg, exp_401);
}

#[tokio::test]
async fn minimax_sends_trimmed_key_and_handles_connection_failure() {
    let server = start_mock_post(ok_audio_reply("00"), 1, Some("Bearer loopback-only")).await;
    let backend = backend_with_key("\tloopback-only ", &format!("{}/v1/t2a_v2", server.uri()));
    assert_synthesizes_bytes(&backend, None, &[0]).await;

    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind port");
    let dead_addr = closed.local_addr().expect("dead addr");
    drop(closed);
    let msg = synth_err(&loopback_addr(dead_addr), "hi", None).await;
    assert!(msg.contains("MiniMax request failed:"), "{msg}");
}

#[tokio::test]
async fn minimax_handles_endless_error_stream_and_truncated_success_body() {
    let long_text = "hello ".repeat(800);
    for (chunk, tail) in [
        ("x".repeat(513), ""),
        // One more character is needed despite the same first chunk byte count.
        (format!("é{}", "x".repeat(511)), "1\r\nx\r\n"),
        // The last byte completes a token that expands when redacted.
        (format!("{} Bearer ", "é".repeat(500)), "1\r\nx\r\n"),
    ] {
        let endless = format!(
            "HTTP/1.1 503 Service Unavailable\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{chunk}\r\n{tail}",
            chunk.len()
        );
        let (addr, task) = spawn_raw_http_reply(endless.into_bytes(), false).await;
        let msg = tokio::time::timeout(
            Duration::from_secs(3),
            synth_err(&loopback_addr(addr), &long_text, None),
        )
        .await
        .expect("a complete preview must not wait for the server to close");
        let expected: String = chunk.chars().take(500).collect();
        assert_eq!(
            msg,
            format!("MiniMax HTTP 503 Service Unavailable: {expected}")
        );
        task.await.expect("join endless");
    }

    let trunc = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n0123456789".to_vec();
    let (trunc_addr, trunc_task) = spawn_raw_http_reply(trunc, true).await;
    let err = synth_err(&loopback_addr(trunc_addr), "hi", None).await;
    assert!(err.starts_with("MiniMax response read failed: "), "{err}");
    trunc_task.await.expect("join truncated");
}
