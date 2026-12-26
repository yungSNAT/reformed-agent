use reqwest::Client;
use serde_json::{json, Value};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::adapter::AdapterProxyConfig;
use crate::platforms::slack::{BlockElement, BlockKitMessage, SlackConfig, TextObject};

pub(super) fn test_slack_adapter(api_base: String) -> SlackAdapter {
    let mut adapter = SlackAdapter::new(SlackConfig {
        token: "xoxb-test".into(),
        app_token: None,
        socket_mode: false,
        reactions: true,
        require_mention: false,
        bot_user_id: None,
        mention_patterns: Vec::new(),
        proxy: AdapterProxyConfig::default(),
    })
    .expect("valid test SlackAdapter");
    adapter.api_base = api_base;
    adapter.client = Client::builder()
        .no_proxy()
        .build()
        .expect("loopback reqwest client");
    adapter
}

pub(super) async fn mount_json_posts(server: &MockServer, calls: &[(&str, Value, Value)]) {
    for (endpoint, body, response) in calls {
        Mock::given(method("POST"))
            .and(path(*endpoint))
            .and(header("authorization", "Bearer xoxb-test"))
            .and(header("content-type", "application/json; charset=utf-8"))
            .and(body_json(body.clone()))
            .respond_with(ResponseTemplate::new(200).set_body_json(response.clone()))
            .expect(1)
            .mount(server)
            .await;
    }
}

pub(super) async fn mount_status_post(
    server: &MockServer,
    endpoint: &str,
    response: ResponseTemplate,
) {
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(response)
        .expect(1)
        .mount(server)
        .await;
}

fn feedback_blocks() -> BlockKitMessage {
    BlockKitMessage::new().add_actions(vec![BlockElement::Button {
        text: TextObject::plain("Helpful"),
        action_id: "feedback_up".into(),
        value: Some("up".into()),
        style: Some("primary".into()),
    }])
}

async fn mount_lifecycle_mocks(server: &MockServer, blocks: &BlockKitMessage) {
    mount_json_posts(
        server,
        &[
            (
                "/chat.startStream",
                json!({
                    "channel": "C123",
                    "thread_ts": "1700.01",
                    "markdown_text": "Hello ",
                    "recipient_user_id": "U42",
                    "recipient_team_id": "T99",
                }),
                json!({"ok": true, "channel": "C123", "ts": "1700.02"}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C123", "ts": "1700.02", "markdown_text": "world"}),
                json!({"ok": true, "ts": "1700.02"}),
            ),
            (
                "/chat.stopStream",
                json!({
                    "channel": "C123",
                    "ts": "1700.02",
                    "markdown_text": "!",
                    "blocks": blocks.to_json(),
                }),
                json!({"ok": true, "ts": "1700.02"}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn start_append_stop_native_stream_lifecycle() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let blocks = feedback_blocks();
    mount_lifecycle_mocks(&server, &blocks).await;

    let req = SlackStartStreamRequest::new("C123")
        .with_thread_ts("1700.01")
        .with_initial_text("Hello ")
        .with_recipient_user_id("U42")
        .with_recipient_team_id("T99")
        .with_max_chunk_bytes(16);
    let mut handle = adapter.start_stream(&req).await.expect("start_stream");
    assert_eq!(handle.channel(), "C123");
    assert_eq!(handle.ts(), "1700.02");
    assert_eq!(handle.thread_ts(), Some("1700.01"));
    assert_eq!(handle.max_chunk_bytes(), 16);
    assert!(!handle.is_stopped());

    adapter.append_stream(&mut handle, "").await.expect("noop");
    adapter
        .append_stream(&mut handle, "world")
        .await
        .expect("append");
    let stop_opts = SlackStopStreamOptions::new()
        .with_final_text("!")
        .with_block_kit(&blocks);
    adapter
        .stop_stream(&mut handle, &stop_opts)
        .await
        .expect("stop");
    assert!(handle.is_stopped());
    assert_eq!(handle.streamed_content(), "Hello world!");
    assert_eq!(handle.chunks_sent(), 3);
}

#[tokio::test]
async fn stopped_handle_rejects_further_append_and_stop() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let mut handle = SlackNativeStreamHandle {
        channel: "C1".into(),
        ts: "1.0".into(),
        thread_ts: None,
        streamed_content: "done".into(),
        stop_start: None,
        chunks_sent: 1,
        max_chunk_bytes: 16,
        max_total_bytes: SLACK_STREAM_DEFAULT_MAX_TOTAL_BYTES,
        stopped: true,
    };
    let append_err = adapter
        .append_stream(&mut handle, "late")
        .await
        .expect_err("append after stop must fail");
    assert!(append_err.to_string().contains("already stopped"));
    let stop_err = adapter
        .stop_stream(&mut handle, &SlackStopStreamOptions::new())
        .await
        .expect_err("double stop must fail");
    assert!(stop_err.to_string().contains("already stopped"));
}

async fn mount_utf8_split_mocks(server: &MockServer) {
    mount_json_posts(
        server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C9"}),
                json!({"ok": true, "ts": "9.01"}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C9", "ts": "9.01", "markdown_text": "日"}),
                json!({"ok": true}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C9", "ts": "9.01", "markdown_text": "本"}),
                json!({"ok": true}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C9", "ts": "9.01", "markdown_text": "123"}),
                json!({"ok": true}),
            ),
            (
                "/chat.stopStream",
                json!({"channel": "C9", "ts": "9.01", "markdown_text": "45"}),
                json!({"ok": true}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn blank_fields_omitted_and_utf8_chunks_split_cleanly() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_utf8_split_mocks(&server).await;

    let req = SlackStartStreamRequest::new("C9")
        .with_thread_ts("   ")
        .with_initial_text("")
        .with_recipient_user_id(" ")
        .with_recipient_team_id("")
        .with_max_chunk_bytes(3);
    let mut handle = adapter.start_stream(&req).await.expect("empty start");
    assert_eq!(handle.thread_ts(), None);
    assert_eq!(handle.chunks_sent(), 0);
    adapter
        .append_stream(&mut handle, "日本")
        .await
        .expect("utf8 append");
    let stop_opts = SlackStopStreamOptions::new()
        .with_final_text("12345")
        .with_blocks(json!([]));
    adapter
        .stop_stream(&mut handle, &stop_opts)
        .await
        .expect("multi-chunk stop");
    assert_eq!(handle.streamed_content(), "日本12345");
    assert_eq!(handle.chunks_sent(), 4);
}

#[tokio::test]
async fn start_stream_splits_oversized_initial_text() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C7", "markdown_text": "alpha\n"}),
                json!({"ok": true, "ts": "7.01"}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C7", "ts": "7.01", "markdown_text": "beta"}),
                json!({"ok": true}),
            ),
        ],
    )
    .await;

    let req = SlackStartStreamRequest::new("C7")
        .with_initial_text("alpha\nbeta")
        .with_max_chunk_bytes(6);
    let handle = adapter.start_stream(&req).await.expect("chunked start");
    assert_eq!(handle.streamed_content(), "alpha\nbeta");
    assert_eq!(handle.chunks_sent(), 2);
}

async fn mount_partial_native_start(server: &MockServer) {
    mount_json_posts(
        server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C7", "markdown_text": "alpha\n"}),
                json!({"ok": true, "ts": "7.02"}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C7", "ts": "7.02", "markdown_text": "beta"}),
                json!({"ok": false, "error": "internal"}),
            ),
            (
                "/chat.stopStream",
                json!({"channel": "C7", "ts": "7.02"}),
                json!({"ok": true}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn both_starts_retain_the_stopped_prefix_after_an_initial_append_failure() {
    let text = "alpha\nbeta";
    let req = SlackStartStreamRequest::new("C7")
        .with_initial_text(text)
        .with_max_chunk_bytes(6);
    for unified in [false, true] {
        let server = MockServer::start().await;
        let adapter = test_slack_adapter(server.uri());
        mount_partial_native_start(&server).await;
        let err = if unified {
            adapter.start_or_fallback_stream(&req).await.unwrap_err()
        } else {
            adapter.start_stream(&req).await.unwrap_err()
        };
        assert!(std::error::Error::source(&err)
            .unwrap()
            .to_string()
            .contains("internal"));
        assert!(err.to_string().contains("Partial native delivery"));
        assert!(!format!("{err:?}").contains("alpha"));
        let SlackStreamStartError::PartialNative { handle, .. } = err else {
            panic!("expected a stopped stream");
        };
        assert!(handle.is_stopped());
        assert_eq!(handle.ts(), "7.02");
        assert_eq!(text.strip_prefix(handle.streamed_content()), Some("beta"));
    }
}

#[tokio::test]
async fn validation_rejects_blank_channel_and_budget_overflow() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());

    let empty_channel = adapter
        .start_stream(&SlackStartStreamRequest::new("   "))
        .await
        .expect_err("blank channel rejected");
    assert!(empty_channel.to_string().contains("must not be empty"));

    let over_budget = adapter
        .start_stream(
            &SlackStartStreamRequest::new("C1")
                .with_initial_text("toolong")
                .with_max_total_bytes(4),
        )
        .await
        .expect_err("initial budget overflow rejected");
    assert!(over_budget
        .to_string()
        .contains("maximum total byte budget"));
}

#[tokio::test]
async fn validation_rejects_blank_ts_and_non_array_blocks() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[(
            "/chat.startStream",
            json!({"channel": "C1"}),
            json!({"ok": true, "ts": "   "}),
        )],
    )
    .await;
    let missing_ts = adapter
        .start_stream(&SlackStartStreamRequest::new("C1"))
        .await
        .expect_err("blank ts rejected");
    assert!(missing_ts
        .to_string()
        .contains("No ts in Slack chat.startStream"));

    let mut handle = SlackNativeStreamHandle {
        channel: "C1".into(),
        ts: "1.0".into(),
        thread_ts: None,
        streamed_content: String::new(),
        stop_start: None,
        chunks_sent: 0,
        max_chunk_bytes: 16,
        max_total_bytes: SLACK_STREAM_DEFAULT_MAX_TOTAL_BYTES,
        stopped: false,
    };
    let bad_blocks = adapter
        .stop_stream(
            &mut handle,
            &SlackStopStreamOptions::new().with_blocks(json!({"type": "divider"})),
        )
        .await
        .expect_err("non-array blocks rejected");
    assert!(bad_blocks.to_string().contains("must be a JSON array"));
}

#[tokio::test]
async fn handle_enforces_max_total_bytes_on_append_and_stop() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let mut handle = SlackNativeStreamHandle {
        channel: "C1".into(),
        ts: "1.0".into(),
        thread_ts: None,
        streamed_content: "1234".into(),
        stop_start: None,
        chunks_sent: 1,
        max_chunk_bytes: 16,
        max_total_bytes: 6,
        stopped: false,
    };
    let over_append = adapter
        .append_stream(&mut handle, "567")
        .await
        .expect_err("handle append budget overflow rejected");
    assert!(over_append.to_string().contains("total byte budget"));

    let over_stop = adapter
        .stop_stream(
            &mut handle,
            &SlackStopStreamOptions::new().with_final_text("567"),
        )
        .await
        .expect_err("handle stop budget overflow rejected");
    assert!(over_stop.to_string().contains("total byte budget"));
}

#[tokio::test]
async fn native_stream_counts_characters_across_start_append_and_stop() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let request = SlackStartStreamRequest::new("C1").with_max_chunk_bytes(12_000);
    let oversized = request.clone().with_initial_text("a".repeat(12_001));
    let err = adapter.start_stream(&oversized).await.unwrap_err();
    assert!(err.to_string().contains("12,000 markdown characters"));
    assert!(server.received_requests().await.unwrap().is_empty());

    let initial = "a".repeat(11_998);
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C1", "markdown_text": initial}),
                json!({"ok": true, "ts": "1.0"}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C1", "ts": "1.0", "markdown_text": "🍎"}),
                json!({"ok": true}),
            ),
            (
                "/chat.stopStream",
                json!({"channel": "C1", "ts": "1.0", "markdown_text": "é"}),
                json!({"ok": true}),
            ),
        ],
    )
    .await;
    let mut handle = adapter
        .start_stream(&request.with_initial_text(&initial))
        .await
        .unwrap();
    adapter.append_stream(&mut handle, "🍎").await.unwrap();
    let err = adapter.append_stream(&mut handle, "ab").await.unwrap_err();
    assert!(err.to_string().contains("12,000 markdown characters"));
    let stop = SlackStopStreamOptions::new().with_final_text("ab");
    let err = adapter.stop_stream(&mut handle, &stop).await.unwrap_err();
    assert!(err.to_string().contains("12,000 markdown characters"));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    let stop = SlackStopStreamOptions::new().with_final_text("é");
    adapter.stop_stream(&mut handle, &stop).await.unwrap();
    assert_eq!(handle.streamed_content(), format!("{initial}🍎é"));
    assert_eq!(handle.chunks_sent(), 3);
}

#[tokio::test]
async fn oversized_initial_text_uses_fallback_without_disabling_native_streaming() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true,"ts":"9.1"})))
        .expect(4)
        .mount(&server)
        .await;
    let text = "a".repeat(12_001);
    let req = SlackStartStreamRequest::new("C9").with_initial_text(&text);
    let small = req.clone().with_max_total_bytes(12_000);
    let err = adapter.start_or_fallback_stream(&small).await.unwrap_err();
    assert!(err.to_string().contains("total byte budget"));
    let mut session = adapter.start_or_fallback_stream(&req).await.unwrap();
    assert_eq!(session.mode(), SlackStreamMode::FallbackUpdate);
    let summary = session
        .finish(&SlackStopStreamOptions::new())
        .await
        .unwrap();
    assert_eq!(summary.content, text);
    assert!(!adapter.is_native_streaming_cached_unsupported("C9").await);
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls.iter().all(|r| r.url.path() == "/chat.postMessage"));
}

#[tokio::test]
async fn buffered_native_session_rejects_overflow_before_flushing() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let initial = "b".repeat(11_999);
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C2", "markdown_text": initial}),
                json!({"ok": true, "ts": "2.0"}),
            ),
            (
                "/chat.stopStream",
                json!({"channel": "C2", "ts": "2.0", "markdown_text": "界"}),
                json!({"ok": true}),
            ),
        ],
    )
    .await;
    let request = SlackStartStreamRequest::new("C2")
        .with_initial_text(&initial)
        .with_max_chunk_bytes(12_000)
        .with_buffer_threshold_bytes(10);
    let mut session = adapter.start_or_fallback_stream(&request).await.unwrap();
    session.append("界").await.unwrap();
    let err = session.append("!").await.unwrap_err();
    assert!(err.to_string().contains("12,000 markdown characters"));
    let stop = SlackStopStreamOptions::new().with_final_text("!".repeat(12_000));
    let err = session.finish(&stop).await.unwrap_err();
    assert!(err.to_string().contains("12,000 markdown characters"));
    assert_eq!(session.pending_bytes(), "界".len());
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let summary = session
        .finish(&SlackStopStreamOptions::new())
        .await
        .unwrap();
    assert_eq!(summary.content, format!("{initial}界"));
}
