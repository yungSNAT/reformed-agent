use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::{MockServer, ResponseTemplate};

use super::super::native_stream_tests::{mount_json_posts, mount_status_post, test_slack_adapter};
use super::super::SlackStreamStartError;
use super::*;

type HttpErrorCase = (
    u16,
    Option<&'static str>,
    Option<&'static str>,
    bool,
    &'static str,
);

async fn mount_failed_start(server: &MockServer, stop: &serde_json::Value) {
    let start = json!({"channel":"C7", "markdown_text":"secret"});
    mount_json_posts(
        server,
        &[
            ("/chat.startStream", start, json!({"ok":true, "ts":"7.02"})),
            (
                "/chat.stopStream",
                stop.clone(),
                json!({"ok":false, "error":"stop_failed"}),
            ),
        ],
    )
    .await;
    mount_status_post(
        server,
        "/chat.appendStream",
        ResponseTemplate::new(429).insert_header("Retry-After", "7"),
    )
    .await;
}

#[tokio::test]
async fn both_starts_reject_unsplittable_characters_before_sending_a_prefix() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    for (limit, valid, invalid) in [(1, "a", "é"), (2, "é", "界"), (3, "界", "🍎")] {
        ensure_chunk_capacity(valid, limit).unwrap();
        let req = SlackStartStreamRequest::new("C1")
            .with_max_chunk_bytes(limit)
            .with_initial_text(format!("{valid}{invalid}"));
        let direct = adapter.start_stream(&req).await.unwrap_err();
        let unified = adapter.start_or_fallback_stream(&req).await.unwrap_err();
        for err in [direct, unified] {
            assert!(matches!(err, SlackStreamStartError::Request(_)));
            assert!(err
                .to_string()
                .contains(&format!("{limit}-byte chunk limit")));
        }
    }
    ensure_chunk_capacity("🍎", 4).unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn direct_append_and_stop_reject_oversized_characters_before_delivery() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let start = json!({"channel":"C1"});
    let ok = json!({"ok":true,"ts":"1.0"});
    mount_json_posts(&server, &[("/chat.startStream", start, ok)]).await;
    let req = SlackStartStreamRequest::new("C1").with_max_chunk_bytes(1);
    let mut handle = adapter.start_stream(&req).await.unwrap();
    let stop = SlackStopStreamOptions::new().with_final_text("aé");
    let append = adapter.append_stream(&mut handle, "aé").await.unwrap_err();
    let finish = adapter.stop_stream(&mut handle, &stop).await.unwrap_err();
    for err in [append, finish] {
        assert!(err.to_string().contains("1-byte chunk limit"));
    }
    assert!(!handle.is_stopped());
    assert!(handle.streamed_content().is_empty());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn session_byte_limit_rejection_preserves_the_buffer_in_both_modes() {
    for response in [
        json!({"ok":true,"ts":"1.0"}),
        json!({"ok":false,"error":"unknown_method"}),
    ] {
        let server = MockServer::start().await;
        let adapter = test_slack_adapter(server.uri());
        let start = json!({"channel":"C1"});
        mount_json_posts(&server, &[("/chat.startStream", start, response)]).await;
        let req = SlackStartStreamRequest::new("C1")
            .with_max_chunk_bytes(2)
            .with_buffer_threshold_bytes(2);
        let mut session = adapter.start_or_fallback_stream(&req).await.unwrap();
        session.append("a").await.unwrap();
        let stop = SlackStopStreamOptions::new().with_final_text("b界");
        let append = session.append("b界").await.unwrap_err();
        let finish = session.finish(&stop).await.unwrap_err();
        for err in [append, finish] {
            assert!(err.to_string().contains("2-byte chunk limit"));
        }
        assert_eq!(session.pending_bytes(), 1);
        assert!(session.delivered_content().is_empty());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn first_fallback_post_failure_has_no_progress_to_resume() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_status_post(&server, "/chat.postMessage", ResponseTemplate::new(503)).await;
    let req = SlackStartStreamRequest::new("C1").with_initial_text("a".repeat(12_001));
    let err = adapter.start_or_fallback_stream(&req).await.unwrap_err();
    assert!(matches!(err, SlackStreamStartError::Request(_)));
}

fn fallback_reply(text: &str) -> serde_json::Value {
    json!({"channel":"C1", "thread_ts":"1.0", "text":text})
}

async fn mount_partial_fallback(server: &MockServer, prefix: &str, next: &str) {
    let post = "/chat.postMessage";
    let first = json!({"channel":"C1", "text":prefix});
    mount_json_posts(
        server,
        &[
            (post, first, json!({"ok":true,"ts":"1.0"})),
            (
                post,
                fallback_reply(next),
                json!({"ok":false,"error":"temporary_failure"}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn resume_oversized_fallback_start_sends_only_the_unacknowledged_suffix() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let prefix = "a".repeat(4000);
    let next = "b".repeat(4000);
    let end = "c".repeat(4000);
    let text = format!("{prefix}{next}{end}界");
    mount_partial_fallback(&server, &prefix, &next).await;
    let req = SlackStartStreamRequest::new("C1")
        .with_max_total_bytes(text.len())
        .with_initial_text(&text);
    let err = adapter.start_or_fallback_stream(&req).await.unwrap_err();
    assert!(std::error::Error::source(&err)
        .unwrap()
        .to_string()
        .contains("temporary_failure"));
    let diagnostic = format!("{err:?}");
    assert_eq!(diagnostic, err.to_string());
    assert!(diagnostic.contains("Partial fallback delivery"));
    assert!(!diagnostic.contains(&prefix));
    let SlackStreamStartError::PartialFallback { mut session, .. } = err else {
        panic!("expected the partial session");
    };
    assert_eq!(session.ts(), Some("1.0"));
    assert_eq!(session.delivered_content(), prefix);
    assert_eq!(session.pending_bytes(), text.len() - prefix.len());
    server.verify().await;
    server.reset().await;
    let post = "/chat.postMessage";
    mount_json_posts(
        &server,
        &[
            (post, fallback_reply(&next), json!({"ok":true,"ts":"2.0"})),
            (post, fallback_reply(&end), json!({"ok":true,"ts":"3.0"})),
            (post, fallback_reply("界"), json!({"ok":true,"ts":"4.0"})),
        ],
    )
    .await;
    let summary = session
        .finish(&SlackStopStreamOptions::default())
        .await
        .unwrap();
    assert_eq!(summary.content, text);
    assert_eq!(summary.chunks_sent, 4);
    assert_eq!(summary.thread_ts.as_deref(), Some("1.0"));
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
}

fn assert_unclosed_start_error(
    req: &SlackStartStreamRequest,
    err: SlackStreamStartError<'_>,
) -> Box<SlackNativeStreamHandle> {
    use std::error::Error;

    assert!(err.source().unwrap().to_string().contains("retry after 7s"));
    let diagnostic = format!("{err:?}");
    assert_eq!(diagnostic, err.to_string());
    assert!(diagnostic.contains("stop_failed") && !diagnostic.contains("secret"));
    let SlackStreamStartError::Unclosed { append, handle, .. } = err else {
        panic!("expected a recoverable open stream");
    };
    assert!(matches!(
        append,
        GatewayError::RateLimited {
            retry_after_secs: Some(7)
        }
    ));
    assert_eq!(handle.ts(), "7.02");
    assert_eq!(handle.streamed_content(), "secret");
    assert!(format!("{req:?}").contains("max_chunk_bytes: 6"));
    assert!(!format!("{req:?}").contains("secret"));
    assert!(format!("{handle:?}").contains("stopped: false"));
    assert!(!format!("{handle:?}").contains("secret"));
    handle
}

#[tokio::test]
async fn failed_start_cleanup_returns_the_live_handle_without_repeating_the_start() {
    for unified in [false, true] {
        let server = MockServer::start().await;
        let adapter = test_slack_adapter(server.uri());
        let stop = json!({"channel":"C7", "ts":"7.02"});
        mount_failed_start(&server, &stop).await;
        let req = SlackStartStreamRequest::new("C7")
            .with_initial_text("secret tail")
            .with_max_chunk_bytes(6);
        let err = if unified {
            adapter.start_or_fallback_stream(&req).await.unwrap_err()
        } else {
            adapter.start_stream(&req).await.unwrap_err()
        };
        let mut handle = assert_unclosed_start_error(&req, err);
        server.verify().await;
        server.reset().await;
        mount_json_posts(&server, &[("/chat.stopStream", stop, json!({"ok":true}))]).await;
        adapter
            .stop_stream(&mut handle, &SlackStopStreamOptions::default())
            .await
            .unwrap();
        assert!(handle.is_stopped());
    }
}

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
    assert_eq!(high.effective_chunk_bytes(), 12_000);
    assert_eq!(high.effective_max_total_bytes(), 262_144);
}

#[test]
fn stop_block_limit_counts_the_json_array_and_string_delimiters() {
    let exact = json!(["x".repeat(65_532)]);
    assert_eq!(validate_stop_blocks(Some(&exact)).unwrap(), Some(&exact));
    let too_long = json!(["x".repeat(65_533)]);
    assert!(validate_stop_blocks(Some(&too_long)).is_err());
    let mut counter = BoundedByteCounter { remaining: 1 };
    assert!(std::io::Write::flush(&mut counter).is_ok());
}

#[test]
fn non_chat_failures_preserve_the_service_error_code() {
    let err =
        crate::platforms::slack::adapter_impl::slack_api_error("reactions.add", "already_reacted");
    assert!(err
        .to_string()
        .contains("reactions.add error: already_reacted"));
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
async fn bounded_capability_cache_evicts_lowest_channel_without_poisoning_adapter() {
    let cache = NativeStreamCapabilityCache::default();
    let ch = CapabilityFallbackScope::Channel;
    cache.record_unsupported_with_cap(ch, "C0", 0).await;
    assert!(!cache.is_unsupported("C0").await);
    for id in ["C2", "C1", "C2"] {
        cache.record_unsupported_with_cap(ch, id, 2).await;
    }
    assert!(cache.is_unsupported("C1").await && cache.is_unsupported("C2").await);
    cache.record_unsupported_with_cap(ch, "C3", 2).await;
    assert!(!cache.is_unsupported("C1").await && cache.is_unsupported("C2").await);
    assert!(cache.is_unsupported("C3").await && !cache.is_unsupported("C999").await);
    cache
        .record_unsupported_with_cap(CapabilityFallbackScope::Adapter, "C1", 2)
        .await;
    cache.record_unsupported_with_cap(ch, "C4", 2).await;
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
    assert_eq!(
        std::error::Error::source(&err).unwrap().to_string(),
        err.to_string()
    );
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
    let oversized = "x".repeat(65_537);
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

#[tokio::test]
async fn stream_response_accepts_exactly_sixty_four_kib() {
    let server = MockServer::start().await;
    let mut body = br#"{"ok":true,"ts":"1.0"}"#.to_vec();
    body.resize(65_536, b' ');
    mount_status_post(
        &server,
        "/chat.startStream",
        ResponseTemplate::new(200).set_body_bytes(body),
    )
    .await;
    let adapter = test_slack_adapter(server.uri());
    let handle = adapter
        .start_stream(&SlackStartStreamRequest::new("C1"))
        .await
        .unwrap();
    assert_eq!(handle.ts(), "1.0");
}
