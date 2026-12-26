// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

use super::{
    build_endpoint_client, cap_and_redact_error_bytes, finish_client_builder, read_bounded_bytes,
    read_bounded_error_text, read_bounded_text, redact_secret, validate_endpoint_url,
    validate_gateway_endpoint_url, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT,
    MAX_ERROR_BODY_BYTES,
};
use crate::tts_streaming::elevenlabs_stream::{
    ElevenLabsStreamConfig, ElevenLabsStreamingClient, StreamingTtsBackend,
};
use hermes_core::ToolError;

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn spawn_raw_http_once(
    response: Vec<u8>,
) -> (u16, impl std::future::Future<Output = String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback http server");
    let port = listener.local_addr().expect("local addr").port();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut req_buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = sock.read(&mut chunk).await.expect("read req");
            if n == 0 {
                break;
            }
            req_buf.extend_from_slice(&chunk[..n]);
            if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let _ = sock.write_all(&response).await;
        let _ = sock.shutdown().await;
        String::from_utf8_lossy(&req_buf).into_owned()
    });
    let join = async move {
        timeout(TEST_TIMEOUT, handle)
            .await
            .expect("mock server received no complete request")
            .expect("mock server failed")
    };
    (port, join)
}

#[test]
fn validate_endpoint_url_accepts_https_and_canonical_loopback_http() {
    let https =
        validate_endpoint_url("  https://api.example.test/v1  ", "tts").expect("https URL allowed");
    assert!(!https.is_loopback_http);
    assert_eq!(https.url.as_str(), "https://api.example.test/v1");

    for raw in [
        "http://127.0.0.1:8080/v1",
        "http://[::1]:8080/v1",
        "http://[::1]",
        "http://localhost:9000",
        "http://LOCALHOST/v1",
    ] {
        let validated = validate_endpoint_url(raw, "tts").expect("canonical loopback allowed");
        assert!(validated.is_loopback_http, "expected loopback for {raw}");
    }
}

#[test]
fn validate_gateway_endpoint_url_accepts_plain_http_to_any_host() {
    for raw in [
        "http://gw.example.test",
        "http://gw.lan:8080/base",
        "http://firecrawl-gateway.mylab.internal",
        "http://127.0.0.2:8080",
        "http://127.1:8080",
        "http://sub.localhost:8080",
    ] {
        let validated = validate_gateway_endpoint_url(raw, "gw").expect("plain http allowed");
        assert!(!validated.is_loopback_http, "not canonical loopback: {raw}");
        assert!(
            validate_endpoint_url(raw, "tts").is_err(),
            "strict guard: {raw}"
        );
    }
    let loopback = validate_gateway_endpoint_url("http://localhost:9000", "gw").expect("loopback");
    assert!(loopback.is_loopback_http);

    let userinfo = format!("{}://{}:{}@gw.lan", "http", "bob", "pw99");
    for raw in [
        userinfo.as_str(),
        "http://gw.lan/#frag",
        "http://gw.lan/?k=v",
        "http://gw.lan\\evil",
        "http://gw.lan/a b",
        "ftp://gw.lan",
    ] {
        let err = validate_gateway_endpoint_url(raw, "gw").expect_err("still refused");
        assert!(err.to_string().contains("Invalid gw URL"), "{raw}: {err}");
        assert!(!err.to_string().contains("pw99"), "credential leaked");
    }
}

#[test]
fn cap_and_redact_error_bytes_truncates_only_above_the_cap() {
    assert_eq!(cap_and_redact_error_bytes(b"abcd", 4, None, false), "abcd");
    assert_eq!(
        cap_and_redact_error_bytes(b"abcde", 4, None, false),
        "abcd...[truncated]"
    );
}

#[test]
fn validate_endpoint_url_rejects_non_loopback_obfuscated_userinfo_control_and_fragment() {
    let user_pass = format!("{}://{}:{}@api.example.test/v1", "https", "bob", "pw99");
    let cases = [
        "".to_string(),
        "   ".to_string(),
        "https://api.example.test/v1\n".to_string(),
        "\thttps://api.example.test/v1".to_string(),
        "https://api.example.test/a b".to_string(),
        "https://api.example.test\\evil".to_string(),
        "https://[".to_string(),
        "https:api.example.test".to_string(),
        "ftp://api.example.test/v1".to_string(),
        "https://api.example.test/v1#frag".to_string(),
        "https://api.example.test/v1?k=v".to_string(),
        "http://api.example.test/v1".to_string(),
        "http://127.0.0.2:8080".to_string(),
        "http://127.1:8080".to_string(),
        "http://0x7f000001:8080".to_string(),
        "http://[::ffff:127.0.0.1]:8080".to_string(),
        "http://[0:0:0:0:0:0:0:1]:8080".to_string(),
        "http://localhost.:8080".to_string(),
        "http://sub.localhost:8080".to_string(),
        user_pass,
    ];
    for raw in cases {
        let err = validate_endpoint_url(&raw, "tts").expect_err("bad URL must fail");
        assert!(
            matches!(err, ToolError::ExecutionFailed(ref msg) if msg.contains("Invalid tts URL")),
            "unexpected error for {raw:?}: {err}"
        );
        assert!(
            !err.to_string().contains("pw99"),
            "rejected URL credential leaked in error"
        );
    }
}

#[test]
fn client_builder_maps_errors_and_builds_for_both_modes() {
    let https = validate_endpoint_url("https://api.example.test", "tts").expect("https");
    let loopb = validate_endpoint_url("http://localhost:8080", "tts").expect("loopback");
    assert!(
        build_endpoint_client(&https, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT).is_ok()
    );
    assert!(
        build_endpoint_client(&loopb, DEFAULT_CONNECT_TIMEOUT, DEFAULT_REQUEST_TIMEOUT).is_ok()
    );

    let err = finish_client_builder(reqwest::Client::builder().user_agent("\n"))
        .expect_err("invalid user_agent must fail");
    assert!(err.to_string().contains("http client:"));
}

async fn assert_bounded_bytes_err(
    client: &reqwest::Client,
    raw_http: &[u8],
    limit: usize,
    context: &str,
    expected: &str,
) {
    let (port, srv) = spawn_raw_http_once(raw_http.to_vec()).await;
    let resp = client
        .get(format!("http://127.0.0.1:{port}"))
        .send()
        .await
        .expect("send request");
    let err = read_bounded_bytes(resp, limit, context)
        .await
        .expect_err("bounded read must fail");
    assert!(
        err.to_string().contains(expected),
        "expected {expected:?} in {err}"
    );
    let _ = srv.await;
}

#[tokio::test]
async fn read_bounded_bytes_and_text_enforce_exact_fit_and_caps() {
    let (port_ok, srv_ok) =
        spawn_raw_http_once(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd".to_vec()).await;
    let endpoint =
        validate_endpoint_url(&format!("http://127.0.0.1:{port_ok}"), "test").expect("endpoint");
    let client = build_endpoint_client(&endpoint, TEST_TIMEOUT, TEST_TIMEOUT).expect("client");
    let resp = client
        .get(endpoint.url.as_str())
        .send()
        .await
        .expect("send");
    let text = read_bounded_text(resp, 4, "exact-fit")
        .await
        .expect("exact fit allowed");
    assert_eq!(text, "abcd");
    let _ = srv_ok.await;

    assert_bounded_bytes_err(
        &client,
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello",
        4,
        "cl-cap",
        "exceeded limit of 4 bytes",
    )
    .await;
    assert_bounded_bytes_err(
        &client,
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n3\r\ndef\r\n0\r\n\r\n",
        5,
        "chunked-cap",
        "exceeded limit of 5 bytes",
    )
    .await;
    assert_bounded_bytes_err(
        &client,
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhi",
        10,
        "trunc-read",
        "trunc-read:",
    )
    .await;
}

#[tokio::test]
async fn read_bounded_error_text_caps_endless_stream_and_redacts_secrets() {
    assert_eq!(redact_secret("plain", None), "plain");
    assert_eq!(redact_secret("k=abc", Some("abc")), "k=[REDACTED]");
    let boundary = format!("{}my-key-99rest", "x".repeat(12));
    let capped = cap_and_redact_error_bytes(boundary.as_bytes(), 16, Some("my-key-99"), false);
    assert!(!capped.contains("my-key-99"));
    assert!(capped.ends_with("...[truncated]"));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await;
        let head = "HTTP/1.1 503 Service Unavailable\r\nTransfer-Encoding: chunked\r\n\r\n";
        let payload = "bad-el-key-".repeat(20);
        let frame = format!("{head}{:x}\r\n{payload}\r\n", payload.len());
        let _ = sock.write_all(frame.as_bytes()).await;
        let _ = sock.flush().await;
        let _ = timeout(Duration::from_secs(2), sock.read(&mut buf)).await;
    });

    let endpoint = validate_endpoint_url(&format!("http://127.0.0.1:{port}"), "err").expect("ep");
    let client = build_endpoint_client(&endpoint, TEST_TIMEOUT, TEST_TIMEOUT).expect("client");
    let resp = client
        .get(endpoint.url.as_str())
        .send()
        .await
        .expect("send");
    let text = timeout(
        TEST_TIMEOUT,
        read_bounded_error_text(resp, 32, Some("el-key")),
    )
    .await
    .expect("bounded error read timed out");
    assert!(!text.contains("el-key"), "secret leaked: {text}");
    assert!(
        text.ends_with("...[truncated]"),
        "expected truncation: {text}"
    );
    timeout(TEST_TIMEOUT, server)
        .await
        .expect("streaming server received no request")
        .expect("streaming server failed");
}

#[tokio::test]
async fn incomplete_errors_never_return_a_partial_credential() {
    for (body, limit, expected) in [
        (
            "Content-Length: 90\r\n\r\necho demo-",
            64,
            "[incomplete response]",
        ),
        (
            "Content-Length: 10\r\n\r\necho demo-",
            9,
            "[REDACTED]...[truncated]",
        ),
        (
            "Transfer-Encoding: chunked\r\n\r\n5\r\necho \r\n5\r\ndemo-\r\n0\r\n\r\n",
            9,
            "[REDACTED]...[truncated]",
        ),
    ] {
        let wire = format!("HTTP/1.1 400 Bad Request\r\n{body}");
        let (port, server) = spawn_raw_http_once(wire.into_bytes()).await;
        let endpoint =
            validate_endpoint_url(&format!("http://127.0.0.1:{port}"), "err").expect("ep");
        let client = build_endpoint_client(&endpoint, TEST_TIMEOUT, TEST_TIMEOUT).expect("client");
        let response = client
            .get(endpoint.url.as_str())
            .send()
            .await
            .expect("response headers");
        let detail = read_bounded_error_text(response, limit, Some("demo-private")).await;
        assert_eq!(detail, expected);
        server.await;
    }
}

#[tokio::test]
async fn read_bounded_error_text_preserves_small_and_exact_fit_bodies() {
    let exact = "e".repeat(32);
    for (body, max_bytes, secret, expected) in [
        ("bad key el-key", 64, Some("el-key"), "bad key [REDACTED]"),
        (exact.as_str(), 32, None, exact.as_str()),
    ] {
        let (port, srv) = spawn_raw_http_once(
            format!(
                "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        )
        .await;
        let endpoint =
            validate_endpoint_url(&format!("http://127.0.0.1:{port}"), "err").expect("ep");
        let client = build_endpoint_client(&endpoint, TEST_TIMEOUT, TEST_TIMEOUT).expect("client");
        let resp = client
            .get(endpoint.url.as_str())
            .send()
            .await
            .expect("send err");
        let text = read_bounded_error_text(resp, max_bytes, secret).await;
        assert_eq!(text, expected);
        let _ = srv.await;
    }
}

#[tokio::test]
async fn elevenlabs_rejects_invalid_urls_and_voice_traversal() {
    let client = ElevenLabsStreamingClient::with_api_key(Some("el-secret-key".into()));

    let bad_url_cfg = ElevenLabsStreamConfig {
        base_url: "http://evil.example.test/v1".into(),
        ..ElevenLabsStreamConfig::default()
    };
    let err = client
        .stream_sentence("hello", &bad_url_cfg)
        .await
        .err()
        .expect("non-loopback HTTP must fail");
    assert!(err.to_string().contains("Invalid ElevenLabs base URL"));

    let bad_voice_cfg = ElevenLabsStreamConfig {
        voice_id: "../admin".into(),
        ..ElevenLabsStreamConfig::default()
    };
    let err = client
        .stream_sentence("hello", &bad_voice_cfg)
        .await
        .err()
        .expect("path traversal voice_id must fail");
    assert!(err.to_string().contains("Invalid ElevenLabs voice_id"));

    let https_ep = validate_endpoint_url("https://api.elevenlabs.io/v1", "el").expect("https");
    assert!(client.resolve_http_client(&https_ep).is_ok());
    assert!(client.resolve_http_client(&https_ep).is_ok());
}

#[tokio::test]
async fn elevenlabs_blocks_redirects_without_forwarding_api_key() {
    let client = ElevenLabsStreamingClient::with_client(reqwest::Client::new(), "el-secret-key");
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap = TcpListener::bind("127.0.0.1:0").await.expect("bind trap");
    let trap_port = trap.local_addr().expect("trap addr").port();
    let hits = Arc::clone(&trap_hits);
    let trap_task = tokio::spawn(async move {
        if let Ok(Ok(_)) = timeout(Duration::from_millis(400), trap.accept()).await {
            hits.fetch_add(1, Ordering::SeqCst);
        }
    });

    let redir = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{trap_port}/leak\r\nContent-Length: 0\r\n\r\n"
    );
    let (port, srv) = spawn_raw_http_once(redir.into_bytes()).await;
    let cfg = ElevenLabsStreamConfig {
        base_url: format!("http://127.0.0.1:{port}"),
        ..ElevenLabsStreamConfig::default()
    };
    let err = timeout(TEST_TIMEOUT, client.stream_sentence("hello", &cfg))
        .await
        .expect("redirect timed out")
        .err()
        .expect("redirect must fail");
    assert!(err.to_string().contains("302"), "{err}");
    assert!(!err.to_string().contains("el-secret-key"));
    let _ = srv.await;
    let _ = trap_task.await;
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn elevenlabs_caps_error_body_redacts_api_key_and_streams_pcm() {
    let client = ElevenLabsStreamingClient::with_api_key(Some("el-api-secret".into()));

    let big_body = format!(
        "echo el-api-secret {}",
        "z".repeat(MAX_ERROR_BODY_BYTES + 256)
    );
    let err_resp = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{big_body}",
        big_body.len()
    );
    let (err_port, err_srv) = spawn_raw_http_once(err_resp.into_bytes()).await;
    let err_cfg = ElevenLabsStreamConfig {
        base_url: format!("http://127.0.0.1:{err_port}"),
        ..ElevenLabsStreamConfig::default()
    };
    let err = timeout(TEST_TIMEOUT, client.stream_sentence("hi", &err_cfg))
        .await
        .expect("401 timed out")
        .err()
        .expect("401 must error");
    let msg = err.to_string();
    assert!(msg.contains("401"), "{msg}");
    assert!(!msg.contains("el-api-secret"), "xi-api-key leaked: {msg}");
    assert!(msg.contains("[REDACTED]"), "expected redaction: {msg}");
    assert!(
        msg.ends_with("...[truncated]"),
        "expected truncation: {msg}"
    );
    let _ = err_srv.await;

    let ok_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\npcm123".to_vec();
    let (ok_port, ok_srv) = spawn_raw_http_once(ok_resp).await;
    let ok_cfg = ElevenLabsStreamConfig {
        base_url: format!("http://localhost:{ok_port}"),
        optimize_streaming_latency: None,
        ..ElevenLabsStreamConfig::default()
    };
    let mut stream = timeout(TEST_TIMEOUT, client.stream_sentence("hi", &ok_cfg))
        .await
        .expect("200 timed out")
        .expect("200 should return stream");
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.expect("pcm chunk"));
    }
    assert_eq!(bytes, b"pcm123");
    let _ = ok_srv.await;
}
