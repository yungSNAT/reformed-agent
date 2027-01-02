use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;
use tracing::instrument::WithSubscriber;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::native_stream_tests::{mount_json_posts, mount_status_post, test_slack_adapter};
use super::*;
use crate::platforms::slack::BlockKitMessage;

struct CountingWarnSubscriber(Arc<AtomicUsize>);

impl Subscriber for CountingWarnSubscriber {
    fn register_callsite(
        &self,
        _metadata: &'static Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

async fn start_with_warn_capture<'a>(
    adapter: &'a SlackAdapter,
    req: &SlackStartStreamRequest,
    warn_hits: &Arc<AtomicUsize>,
) -> Result<SlackStreamSession<'a>, SlackStreamStartError<'a>> {
    async {
        tracing::callsite::rebuild_interest_cache();
        adapter.start_or_fallback_stream(req).await
    }
    .with_subscriber(CountingWarnSubscriber(Arc::clone(warn_hits)))
    .await
}

#[test]
fn counting_warn_subscriber_exercises_span_hooks() {
    let sub = CountingWarnSubscriber(Arc::new(AtomicUsize::new(0)));
    tracing::subscriber::with_default(sub, || {
        let span = tracing::warn_span!("slack_stream_test", field = tracing::field::Empty);
        span.record("field", "ok");
        span.follows_from(&span);
        let _guard = span.enter();
    });
}

#[tokio::test]
async fn unsupported_errors_auto_fallback_and_cache_by_scope() {
    for (code, adapter_wide) in [
        ("unknown_method", true),
        ("not_allowed_token_type", true),
        ("missing_scope", true),
        ("channel_type_not_supported", false),
        ("method_not_supported_for_channel_type", false),
    ] {
        let body = json!({"ok": false, "error": code}).to_string();
        assert_fallback_case(200, &body, adapter_wide).await;
    }
    assert_fallback_case(404, "Not Found", true).await;
    assert_fallback_case(501, "Not Implemented", true).await;
}

async fn assert_fallback_case(status: u16, body: &str, expect_other_channel_cached: bool) {
    let server = MockServer::start().await;
    mount_status_post(
        &server,
        "/chat.startStream",
        ResponseTemplate::new(status).set_body_string(body),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true, "ts": "50.1"})))
        .expect(2)
        .mount(&server)
        .await;

    let adapter = test_slack_adapter(server.uri());
    let req = SlackStartStreamRequest::new("C1").with_initial_text("hi");
    let warn_hits = Arc::new(AtomicUsize::new(0));
    let first = start_with_warn_capture(&adapter, &req, &warn_hits)
        .await
        .expect("auto-fallback succeeds");
    assert_eq!(warn_hits.load(Ordering::Relaxed), 1);
    assert_eq!(first.mode(), SlackStreamMode::FallbackUpdate);
    assert!(first.native_handle().is_none());
    assert_eq!(first.ts(), Some("50.1"));
    assert!(adapter.is_native_streaming_cached_unsupported("C1").await);
    assert_eq!(
        adapter.is_native_streaming_cached_unsupported("C2").await,
        expect_other_channel_cached
    );

    // Second session skips chat.startStream completely (mock expects exactly 1 hit).
    let second = start_with_warn_capture(&adapter, &req, &warn_hits)
        .await
        .expect("cached fallback skips startStream");
    assert_eq!(warn_hits.load(Ordering::Relaxed), 1);
    assert_eq!(second.mode(), SlackStreamMode::FallbackUpdate);
}

async fn mount_unsupported_channel(server: &MockServer) {
    mount_status_post(
        server,
        "/chat.startStream",
        ResponseTemplate::new(200)
            .set_body_json(json!({"ok": false, "error": "method_not_supported_for_channel_type"})),
    )
    .await;
}

async fn mount_fallback_overflow_mocks(server: &MockServer, blocks: &BlockKitMessage) {
    mount_unsupported_channel(server).await;
    mount_json_posts(
        server,
        &[
            (
                "/chat.postMessage",
                json!({"channel": "C3", "text": "hello"}),
                json!({"ok": true, "ts": "10.1"}),
            ),
            (
                "/chat.postMessage",
                json!({"channel": "C3", "text": " world", "thread_ts": "10.1"}),
                json!({"ok": true, "ts": "10.2"}),
            ),
            (
                "/chat.update",
                json!({"channel": "C3", "ts": "10.2", "text": " world!"}),
                json!({"ok": true}),
            ),
            (
                "/chat.update",
                json!({"channel": "C3", "ts": "10.2", "text": " world! ok"}),
                json!({"ok": true}),
            ),
            (
                "/chat.postMessage",
                json!({
                    "channel": "C3",
                    "text": FALLBACK_BLOCKS_LABEL,
                    "blocks": blocks.to_json(),
                    "thread_ts": "10.1",
                }),
                json!({"ok": true, "ts": "10.3"}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn fallback_updates_in_place_overflows_to_thread_and_posts_blocks() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let blocks = BlockKitMessage::new().add_divider();
    mount_fallback_overflow_mocks(&server, &blocks).await;

    let req = SlackStartStreamRequest::new("C3").with_max_chunk_bytes(10);
    let warn_hits = Arc::new(AtomicUsize::new(0));
    let mut session = start_with_warn_capture(&adapter, &req, &warn_hits)
        .await
        .expect("fallback session");
    assert_eq!(session.channel(), "C3");
    assert_eq!(session.ts(), None);
    assert_eq!(session.thread_ts(), None);

    session.append("hello").await.expect("first post");
    session.append(" world").await.expect("overflow to thread");
    session.append("!").await.expect("in-place update");
    let stop_opts = SlackStopStreamOptions::new()
        .with_final_text(" ok")
        .with_block_kit(&blocks);
    let summary = session.finish(&stop_opts).await.expect("finish fallback");
    assert_eq!(summary.mode, SlackStreamMode::FallbackUpdate);
    assert_eq!(summary.ts.as_deref(), Some("10.2"));
    assert_eq!(summary.thread_ts.as_deref(), Some("10.1"));
    assert_eq!(summary.content, "hello world! ok");
    assert_eq!(summary.chunks_sent, 4);
}

#[tokio::test]
async fn fallback_handles_empty_and_blocks_only_finish() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let blocks = BlockKitMessage::new().add_divider();
    mount_status_post(
        &server,
        "/chat.startStream",
        ResponseTemplate::new(404).set_body_string("not found"),
    )
    .await;
    mount_json_posts(
        &server,
        &[(
            "/chat.postMessage",
            json!({
                "channel": "C4",
                "text": FALLBACK_BLOCKS_LABEL,
                "blocks": blocks.to_json(),
            }),
            json!({"ok": true, "ts": "40.1"}),
        )],
    )
    .await;

    let warn_hits = Arc::new(AtomicUsize::new(0));
    let mut empty =
        start_with_warn_capture(&adapter, &SlackStartStreamRequest::new("C4"), &warn_hits)
            .await
            .expect("empty fallback");
    let empty_summary = empty
        .finish(&SlackStopStreamOptions::new())
        .await
        .expect("empty finish");
    assert_eq!(empty_summary.ts, None);
    assert_eq!(empty_summary.chunks_sent, 0);

    let mut blocks_only = adapter
        .start_or_fallback_stream(&SlackStartStreamRequest::new("C4"))
        .await
        .expect("blocks-only session");
    let blocks_summary = blocks_only
        .finish(&SlackStopStreamOptions::new().with_block_kit(&blocks))
        .await
        .expect("blocks-only finish");
    assert_eq!(blocks_summary.ts.as_deref(), Some("40.1"));
}

#[tokio::test]
async fn fallback_handles_missing_ts_from_post_message() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_status_post(
        &server,
        "/chat.startStream",
        ResponseTemplate::new(501).set_body_string("unsupported"),
    )
    .await;
    mount_json_posts(
        &server,
        &[
            (
                "/chat.postMessage",
                json!({"channel": "C4", "text": "one", "thread_ts": "4.0"}),
                json!({"ok": true}),
            ),
            (
                "/chat.postMessage",
                json!({"channel": "C4", "text": "two", "thread_ts": "4.0"}),
                json!({"ok": true, "ts": "4.2"}),
            ),
        ],
    )
    .await;

    let req = SlackStartStreamRequest::new("C4")
        .with_thread_ts("4.0")
        .with_initial_text("one");
    let warn_hits = Arc::new(AtomicUsize::new(0));
    let mut session = start_with_warn_capture(&adapter, &req, &warn_hits)
        .await
        .expect("missing ts fallback");
    assert_eq!(session.ts(), None);
    session.append("two").await.expect("second post");
    assert_eq!(session.ts(), Some("4.2"));
}

#[tokio::test]
async fn retrying_failed_blocks_does_not_repeat_delivered_text() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_unsupported_channel(&server).await;
    mount_json_posts(
        &server,
        &[(
            "/chat.postMessage",
            json!({"channel": "C5", "text": "abcd"}),
            json!({"ok": true, "ts": "55.1"}),
        )],
    )
    .await;
    let blocks = BlockKitMessage::new().add_divider();
    let block_body = json!({"channel": "C5", "thread_ts": "55.1",
        "text": FALLBACK_BLOCKS_LABEL, "blocks": blocks.to_json()});
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(body_json(block_body.clone()))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let req = SlackStartStreamRequest::new("C5")
        .with_buffer_threshold_bytes(6)
        .with_max_total_bytes(4);
    let started = adapter.start_or_fallback_stream(&req).await;
    let mut session = started.expect("fallback");
    session.append("ab").await.expect("buffer");
    let options = SlackStopStreamOptions::new()
        .with_final_text("cd")
        .with_block_kit(&blocks);
    assert!(session.finish(&options).await.is_err());
    assert_eq!(session.delivered_content(), "abcd");
    mount_json_posts(
        &server,
        &[(
            "/chat.postMessage",
            block_body,
            json!({"ok": true, "ts": "55.2"}),
        )],
    )
    .await;
    let summary = session.finish(&options).await.expect("retry blocks");
    assert_eq!(summary.content, "abcd");
    assert_eq!(summary.chunks_sent, 1);
    assert_eq!(server.received_requests().await.expect("requests").len(), 4);
}

#[tokio::test]
async fn fallback_finish_retry_does_not_duplicate_final_text() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_unsupported_channel(&server).await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(body_json(json!({"channel": "C5", "text": "abcd"})))
        .respond_with(ResponseTemplate::new(503).set_body_string("retry"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;

    let req = SlackStartStreamRequest::new("C5")
        .with_max_chunk_bytes(6)
        .with_buffer_threshold_bytes(6)
        .with_max_total_bytes(6);
    let warn_hits = Arc::new(AtomicUsize::new(0));
    let mut session = start_with_warn_capture(&adapter, &req, &warn_hits)
        .await
        .expect("fallback session");
    session.append("ab").await.expect("buffer pending");
    let opts = SlackStopStreamOptions::new().with_final_text("cd");
    let first_err = session.finish(&opts).await.expect_err("transient 503");
    assert!(first_err.to_string().contains("Failed to parse"));
    assert_eq!(session.state(), SlackStreamState::Active);
    assert_eq!(session.pending_bytes(), 2);

    mount_json_posts(
        &server,
        &[(
            "/chat.postMessage",
            json!({"channel": "C5", "text": "abcd"}),
            json!({"ok": true, "ts": "55.1"}),
        )],
    )
    .await;
    let summary = session.finish(&opts).await.expect("retry succeeds once");
    assert_eq!(summary.content, "abcd");
    assert_eq!(summary.chunks_sent, 1);
}

async fn mount_overflow_failure_mocks(server: &MockServer) {
    mount_status_post(
        server,
        "/chat.startStream",
        ResponseTemplate::new(404).set_body_string("not found"),
    )
    .await;
    mount_json_posts(
        server,
        &[(
            "/chat.postMessage",
            json!({"channel": "C6", "text": "head"}),
            json!({"ok": true, "ts": "60.1"}),
        )],
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(body_json(
            json!({"channel": "C6", "text": "tail", "thread_ts": "60.1"}),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"ok": false, "error": "internal"})),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn fallback_overflow_post_failure_preserves_thread_ts_and_finishes() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_overflow_failure_mocks(&server).await;

    let req = SlackStartStreamRequest::new("C6")
        .with_initial_text("head")
        .with_max_chunk_bytes(5)
        .with_buffer_threshold_bytes(5);
    let warn_hits = Arc::new(AtomicUsize::new(0));
    let mut session = start_with_warn_capture(&adapter, &req, &warn_hits)
        .await
        .expect("fallback session");
    session.append("tail").await.expect("buffer overflow delta");
    let err = session.flush().await.expect_err("overflow post fails");
    assert!(err.to_string().contains("internal"));
    assert_eq!(session.thread_ts(), None);

    mount_json_posts(
        &server,
        &[
            (
                "/chat.postMessage",
                json!({"channel": "C6", "text": "tail", "thread_ts": "60.1"}),
                json!({"ok": true, "ts": "60.2"}),
            ),
            (
                "/chat.postMessage",
                json!({"channel": "C6", "text": "end", "thread_ts": "60.1"}),
                json!({"ok": true, "ts": "60.3"}),
            ),
        ],
    )
    .await;
    let summary = session
        .finish(&SlackStopStreamOptions::new().with_final_text("end"))
        .await
        .expect("non-coalesced finish succeeds");
    assert_eq!(summary.content, "headtailend");
    assert_eq!(summary.thread_ts.as_deref(), Some("60.1"));
}

#[tokio::test]
async fn fatal_start_errors_including_channel_not_found_do_not_fallback() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    for (channel, code) in [("CFATAL", "invalid_auth"), ("CMISS", "channel_not_found")] {
        Mock::given(method("POST"))
            .and(path("/chat.startStream"))
            .and(body_json(json!({"channel": channel})))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"ok": false, "error": code})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let err = adapter
            .start_or_fallback_stream(&SlackStartStreamRequest::new(channel))
            .await
            .expect_err("fatal start error must propagate");
        assert!(err.to_string().contains(code));
        assert!(
            !adapter
                .is_native_streaming_cached_unsupported(channel)
                .await
        );
    }

    let blank_err = adapter
        .start_or_fallback_stream(&SlackStartStreamRequest::new("  "))
        .await
        .expect_err("blank channel rejected");
    assert!(blank_err.to_string().contains("must not be empty"));
}

#[tokio::test]
async fn concurrent_channels_isolate_native_and_fallback_sessions() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "CNAT"}),
                json!({"ok": true, "ts": "90.1"}),
            ),
            (
                "/chat.startStream",
                json!({"channel": "CFALL"}),
                json!({"ok": false, "error": "method_not_supported_for_channel_type"}),
            ),
        ],
    )
    .await;

    let nat_req = SlackStartStreamRequest::new("CNAT");
    let fall_req = SlackStartStreamRequest::new("CFALL").with_buffer_threshold_bytes(16);
    let warn_hits = Arc::new(AtomicUsize::new(0));
    let (nat_res, fall_res) = tokio::join!(
        start_with_warn_capture(&adapter, &nat_req, &warn_hits),
        start_with_warn_capture(&adapter, &fall_req, &warn_hits),
    );
    let nat = nat_res.expect("native channel succeeds");
    let mut fall = fall_res.expect("fallback channel isolates");
    assert_eq!(nat.mode(), SlackStreamMode::Native);
    assert_eq!(fall.mode(), SlackStreamMode::FallbackUpdate);
    fall.append("unsent").await.expect("buffer fallback");
    fall.cancel().await.expect("cancel fallback");
    assert_eq!(fall.state(), SlackStreamState::Cancelled);
    assert_eq!(fall.pending_bytes(), 0);
}
