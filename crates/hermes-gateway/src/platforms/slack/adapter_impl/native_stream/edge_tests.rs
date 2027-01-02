use serde_json::json;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::native_stream_tests::{mount_json_posts, test_slack_adapter};
use super::*;
use crate::platforms::slack::{BlockKitMessage, MAX_MESSAGE_LENGTH};

async fn mount_partial_stop_stream(server: &MockServer) {
    let start_ok = json!({"ok": true, "ts": "1.0"});
    let ok = json!({"ok": true});
    mount_json_posts(
        server,
        &[
            ("/chat.startStream", json!({"channel": "C1"}), start_ok),
            (
                "/chat.appendStream",
                json!({"channel": "C1", "ts": "1.0", "markdown_text": "ab"}),
                ok,
            ),
        ],
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/chat.stopStream"))
        .and(body_json(
            json!({"channel": "C1", "ts": "1.0", "markdown_text": "cd"}),
        ))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn stop_stream_retry_with_exact_delivered_prefix_skips_empty_chunk() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_partial_stop_stream(&server).await;
    let req = SlackStartStreamRequest::new("C1").with_max_chunk_bytes(2);
    let mut handle = adapter.start_stream(&req).await.expect("start");
    let first = SlackStopStreamOptions::new().with_final_text("abcd");
    assert!(adapter.stop_stream(&mut handle, &first).await.is_err());
    assert_eq!((handle.chunks_sent(), handle.streamed_content()), (1, "ab"));
    mount_json_posts(
        &server,
        &[(
            "/chat.stopStream",
            json!({"channel": "C1", "ts": "1.0"}),
            json!({"ok": true}),
        )],
    )
    .await;
    let retry = SlackStopStreamOptions::new().with_final_text("ab");
    adapter
        .stop_stream(&mut handle, &retry)
        .await
        .expect("retry");
    assert_eq!(
        (
            handle.chunks_sent(),
            handle.streamed_content(),
            handle.is_stopped()
        ),
        (1, "ab", true)
    );
}

#[tokio::test]
async fn call_api_normalizes_blank_error_codes_to_unknown() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[(
            "/reactions.add",
            json!({"channel": "C1"}),
            json!({"ok": false, "error": "   "}),
        )],
    )
    .await;
    let err = adapter
        .slack_post("reactions.add", &json!({"channel": "C1"}))
        .await
        .expect_err("blank error");
    assert!(
        err.to_string().contains("reactions.add error: unknown"),
        "{err}"
    );
}

#[tokio::test]
async fn fallback_blocks_only_finish_with_empty_ts_keeps_ts_none() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let blocks = BlockKitMessage::new().add_divider();
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C2"}),
                json!({"ok": false, "error": "method_not_supported_for_channel_type"}),
            ),
            (
                "/chat.postMessage",
                json!({"channel": "C2", "text": "Stream update", "blocks": blocks.to_json()}),
                json!({"ok": true, "ts": ""}),
            ),
        ],
    )
    .await;
    let mut session = adapter
        .start_or_fallback_stream(&SlackStartStreamRequest::new("C2"))
        .await
        .expect("fallback");
    let summary = session
        .finish(&SlackStopStreamOptions::new().with_block_kit(&blocks))
        .await
        .expect("finish");
    assert_eq!(summary.ts, None);
}

#[tokio::test]
async fn fallback_coalesces_exact_chunk_boundary_and_clamps_buffer_threshold() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let full = "a".repeat(MAX_MESSAGE_LENGTH);
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C3"}),
                json!({"ok": false, "error": "method_not_supported_for_channel_type"}),
            ),
            (
                "/chat.postMessage",
                json!({"channel": "C3", "text": full}),
                json!({"ok": true, "ts": "3.1"}),
            ),
        ],
    )
    .await;
    let req = SlackStartStreamRequest::new("C3")
        .with_max_chunk_bytes(MAX_MESSAGE_LENGTH + 500)
        .with_buffer_threshold_bytes(MAX_MESSAGE_LENGTH + 500);
    let mut session = adapter
        .start_or_fallback_stream(&req)
        .await
        .expect("fallback");
    session
        .append(&full)
        .await
        .expect("flushes at clamped chunk limit");
    assert_eq!(session.pending_bytes(), 0);
}

#[tokio::test]
async fn fallback_coalesces_exact_chunk_boundary_on_finish() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C4"}),
                json!({"ok": false, "error": "method_not_supported_for_channel_type"}),
            ),
            (
                "/chat.postMessage",
                json!({"channel": "C4", "text": "abcd"}),
                json!({"ok": true, "ts": "4.1"}),
            ),
        ],
    )
    .await;
    let req = SlackStartStreamRequest::new("C4")
        .with_max_chunk_bytes(4)
        .with_buffer_threshold_bytes(4);
    let mut session = adapter
        .start_or_fallback_stream(&req)
        .await
        .expect("fallback");
    session.append("ab").await.expect("buffer");
    let summary = session
        .finish(&SlackStopStreamOptions::new().with_final_text("cd"))
        .await
        .expect("exact boundary coalesces");
    assert_eq!(summary.chunks_sent, 1);
    assert_eq!(summary.content, "abcd");
}
