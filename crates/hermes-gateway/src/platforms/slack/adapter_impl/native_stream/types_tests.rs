use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::{MockServer, ResponseTemplate};

use super::super::native_stream_tests::{mount_status_post, test_slack_adapter};
use super::*;

type HttpErrorCase = (
    u16,
    Option<&'static str>,
    Option<&'static str>,
    bool,
    &'static str,
);

const HTTP_ERROR_CASES: &[HttpErrorCase] = &[
    (429, Some("7"), None, false, "Rate limited (retry after 7s)"),
    (
        200,
        Some("3"),
        Some(r#"{"ok":false,"error":"ratelimited"}"#),
        false,
        "Rate limited (retry after 3s)",
    ),
    (
        200,
        None,
        Some(r#"{"ok":false,"error":"invalid_thread_ts"}"#),
        false,
        "Slack chat.startStream error: invalid_thread_ts",
    ),
    (
        200,
        None,
        Some(r#"{"ok":false}"#),
        false,
        "Slack chat.startStream error: unknown",
    ),
    (
        500,
        None,
        Some(r#"{"ok":true}"#),
        false,
        "Slack chat.startStream failed: HTTP 500",
    ),
    (
        503,
        None,
        Some("unavailable"),
        false,
        "Slack chat.startStream failed: HTTP 503",
    ),
    (
        200,
        None,
        Some("not-json"),
        false,
        "Failed to parse Slack chat.startStream response:",
    ),
    (
        404,
        None,
        Some(r#"{"ok":false,"error":"custom_404"}"#),
        true,
        "Slack chat.startStream error: http_404",
    ),
    (
        404,
        None,
        Some("Not Found"),
        true,
        "Slack chat.startStream error: http_404",
    ),
    (
        501,
        None,
        Some("Not Implemented"),
        true,
        "Slack chat.startStream error: http_501",
    ),
    (
        200,
        None,
        Some(r#"{"ok":false,"error":"unknown_method"}"#),
        true,
        "Slack chat.startStream error: unknown_method",
    ),
];

fn closed_local_base() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("ephemeral port addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

#[test]
fn request_bounds_clamp_safely() {
    let low = SlackStartStreamRequest::new("C1")
        .with_max_chunk_bytes(0)
        .with_buffer_threshold_bytes(50)
        .with_max_total_bytes(0);
    assert_eq!(low.effective_chunk_bytes(), 1);
    assert_eq!(low.effective_buffer_threshold(), 1);
    assert_eq!(low.effective_max_total_bytes(), 1);

    let high = SlackStartStreamRequest::new("C1").with_max_chunk_bytes(99_999);
    assert_eq!(high.effective_chunk_bytes(), SLACK_STREAM_MAX_CHUNK_BYTES);
}

#[test]
fn capability_error_classification_excludes_channel_not_found() {
    for (code, expected) in [
        ("unknown_method", Some(CapabilityFallbackScope::Adapter)),
        (
            "NOT_ALLOWED_TOKEN_TYPE",
            Some(CapabilityFallbackScope::Adapter),
        ),
        (" missing_scope ", Some(CapabilityFallbackScope::Adapter)),
        (
            "method_not_supported_for_channel_type",
            Some(CapabilityFallbackScope::Channel),
        ),
        ("channel_not_found", None),
        ("invalid_thread_ts", None),
    ] {
        assert_eq!(classify_unsupported_stream_error(code), expected, "{code}");
    }
    assert_eq!(CapabilityFallbackScope::Adapter.as_str(), "adapter");
    assert_eq!(CapabilityFallbackScope::Channel.as_str(), "channel");
}

#[tokio::test]
async fn bounded_capability_cache_evicts_oldest_channel_without_poisoning_adapter() {
    let cache = NativeStreamCapabilityCache::default();
    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Channel, "C1", 2)
        .await;
    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Channel, "C2", 2)
        .await;
    // Duplicate channel insert at cap must not evict sibling entries.
    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Channel, "C1", 2)
        .await;
    assert!(cache.is_unsupported("C1").await);
    assert!(cache.is_unsupported("C2").await);

    // Overflow evicts oldest entry without poisoning unrelated channels.
    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Channel, "C3", 2)
        .await;
    assert!(!cache.is_unsupported("C1").await);
    assert!(cache.is_unsupported("C2").await);
    assert!(cache.is_unsupported("C3").await);
    assert!(!cache.is_unsupported("C999").await);

    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Adapter, "C1", 2)
        .await;
    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Channel, "C4", 2)
        .await;
    assert!(cache.is_unsupported("C999").await);
    cache.reset().await;
    assert!(!cache.is_unsupported("C999").await);
}

#[tokio::test]
async fn http_error_responses_classify_rate_limits_and_fallbacks() {
    for &case in HTTP_ERROR_CASES {
        assert_start_error_case(case).await;
    }
}

async fn assert_start_error_case(case: HttpErrorCase) {
    let (status, retry_after, body, expect_cached, expected_substr) = case;
    let server = MockServer::start().await;
    let mut tpl = ResponseTemplate::new(status);
    if let Some(secs) = retry_after {
        tpl = tpl.insert_header("Retry-After", secs);
    }
    if let Some(raw) = body {
        tpl = tpl.set_body_string(raw);
    }
    mount_status_post(&server, "/chat.startStream", tpl).await;

    let adapter = test_slack_adapter(server.uri());
    let err = adapter
        .start_stream(&SlackStartStreamRequest::new("C1"))
        .await
        .expect_err("expected start_stream error");
    assert!(
        err.to_string().contains(expected_substr),
        "expected `{expected_substr}` in `{err}`"
    );
    assert_eq!(
        adapter.is_native_streaming_cached_unsupported("C1").await,
        expect_cached
    );
    adapter.reset_native_streaming_capability_cache().await;
    assert!(!adapter.is_native_streaming_cached_unsupported("C1").await);
}

#[tokio::test]
async fn transport_refused_and_truncated_body_return_send_failed() {
    let closed = test_slack_adapter(closed_local_base());
    let conn_err = closed
        .start_stream(&SlackStartStreamRequest::new("C1"))
        .await
        .expect_err("closed local port must fail");
    assert!(conn_err
        .to_string()
        .contains("Slack chat.startStream failed:"));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind truncated server");
    let addr = listener.local_addr().expect("truncated server addr");
    let server_task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept client");
        let mut req_buf = [0u8; 512];
        let _ = socket.read(&mut req_buf).await;
        let _ = socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{\"ok\":true")
            .await;
        let _ = socket.shutdown().await;
    });

    let adapter = test_slack_adapter(format!("http://{addr}"));
    let body_err = adapter
        .start_stream(&SlackStartStreamRequest::new("C1"))
        .await
        .expect_err("truncated response body must fail");
    assert!(body_err
        .to_string()
        .contains("Failed to read Slack chat.startStream response body:"));
    server_task.await.expect("truncated server task completes");
}

#[tokio::test]
async fn oversized_stream_response_body_is_rejected_before_json_parse() {
    let server = MockServer::start().await;
    let oversized = "x".repeat(MAX_STREAM_RESPONSE_BYTES + 1);
    mount_status_post(
        &server,
        "/chat.startStream",
        ResponseTemplate::new(200).set_body_string(oversized),
    )
    .await;

    let adapter = test_slack_adapter(server.uri());
    let err = adapter
        .start_stream(&SlackStartStreamRequest::new("C1"))
        .await
        .expect_err("oversized response body must fail");
    assert!(err.to_string().contains("response exceeded"));
}
