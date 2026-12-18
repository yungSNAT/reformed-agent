use serde_json::json;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::native_stream_tests::{mount_json_posts, test_slack_adapter};
use super::*;
use crate::platforms::slack::{BlockElement, BlockKitMessage, TextObject};

fn copy_blocks() -> BlockKitMessage {
    BlockKitMessage::new().add_actions(vec![BlockElement::Button {
        text: TextObject::plain("Copy"),
        action_id: "copy_answer".into(),
        value: Some("ok".into()),
        style: None,
    }])
}

async fn mount_coalesce_mocks(server: &MockServer, blocks: &BlockKitMessage) {
    mount_json_posts(
        server,
        &[
            (
                "/chat.startStream",
                json!({"channel": "C1", "thread_ts": "10.0"}),
                json!({"ok": true, "channel": "C1", "ts": "10.1"}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C1", "ts": "10.1", "markdown_text": "abcdef"}),
                json!({"ok": true}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C1", "ts": "10.1", "markdown_text": "gh"}),
                json!({"ok": true}),
            ),
            (
                "/chat.stopStream",
                json!({
                    "channel": "C1",
                    "ts": "10.1",
                    "markdown_text": "ijkl",
                    "blocks": blocks.to_json(),
                }),
                json!({"ok": true}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn native_session_coalesces_deltas_and_finishes_with_blocks() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let blocks = copy_blocks();
    mount_coalesce_mocks(&server, &blocks).await;

    let req = SlackStartStreamRequest::new("C1")
        .with_thread_ts("10.0")
        .with_max_chunk_bytes(12)
        .with_buffer_threshold_bytes(6);
    let mut session = adapter
        .start_or_fallback_stream(&req)
        .await
        .expect("native session");
    assert_eq!(session.mode(), SlackStreamMode::Native);
    assert_eq!(session.channel(), "C1");
    assert_eq!(session.ts(), Some("10.1"));
    assert_eq!(session.thread_ts(), Some("10.0"));
    assert!(session.native_handle().is_some());
    assert!(format!("{session:?}").contains("SlackStreamSession"));

    session.append("").await.expect("empty noop");
    session.append("ab").await.expect("buffer delta");
    assert_eq!(session.pending_bytes(), 2);
    session.append("cdef").await.expect("auto flush");
    session.append("gh").await.expect("buffer before flush");
    session.flush().await.expect("manual flush");
    session.flush().await.expect("empty flush noop");
    session.append("ij").await.expect("buffer before finish");

    let stop_opts = SlackStopStreamOptions::new()
        .with_final_text("kl")
        .with_block_kit(&blocks);
    let summary = session.finish(&stop_opts).await.expect("finish native");
    assert_eq!(session.state(), SlackStreamState::Finished);
    assert_eq!(summary.content, "abcdefghijkl");
    assert_eq!(summary.chunks_sent, 3);
    assert!(session.append("x").await.is_err());
    assert!(session.flush().await.is_err());
    assert!(session
        .finish(&SlackStopStreamOptions::new())
        .await
        .is_err());
    assert!(session.cancel().await.is_err());
}

async fn native_test_server(
    channel: &str,
    ts: &str,
    extra: &[(&str, serde_json::Value, serde_json::Value)],
) -> (MockServer, SlackAdapter) {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[(
            "/chat.startStream",
            json!({"channel": channel}),
            json!({"ok": true, "ts": ts}),
        )],
    )
    .await;
    mount_json_posts(&server, extra).await;
    (server, adapter)
}

#[tokio::test]
async fn native_session_retains_unsent_suffix_when_flush_fails() {
    let (_server, adapter) = native_test_server(
        "C2",
        "20.1",
        &[
            (
                "/chat.appendStream",
                json!({"channel": "C2", "ts": "20.1", "markdown_text": "1234"}),
                json!({"ok": true}),
            ),
            (
                "/chat.appendStream",
                json!({"channel": "C2", "ts": "20.1", "markdown_text": "5678"}),
                json!({"ok": false, "error": "internal"}),
            ),
        ],
    )
    .await;

    let req = SlackStartStreamRequest::new("C2")
        .with_max_chunk_bytes(4)
        .with_buffer_threshold_bytes(4);
    let mut session = adapter
        .start_or_fallback_stream(&req)
        .await
        .expect("native session");
    let err = session
        .append("12345678")
        .await
        .expect_err("second chunk fails");
    assert!(err.to_string().contains("internal"));
    assert_eq!(session.delivered_content(), "1234");
    assert_eq!(session.pending_bytes(), 4);
}

#[tokio::test]
async fn native_session_flushes_oversized_finish_and_retries_stop_error() {
    let (server, adapter) = native_test_server(
        "C2",
        "20.2",
        &[(
            "/chat.appendStream",
            json!({"channel": "C2", "ts": "20.2", "markdown_text": "123"}),
            json!({"ok": true}),
        )],
    )
    .await;
    let req = SlackStartStreamRequest::new("C2")
        .with_max_chunk_bytes(4)
        .with_buffer_threshold_bytes(4);
    let mut session = adapter.start_or_fallback_stream(&req).await.expect("start");
    session.append("123").await.expect("buffer pending");
    mount_json_posts(
        &server,
        &[(
            "/chat.stopStream",
            json!({"channel": "C2", "ts": "20.2", "markdown_text": "456"}),
            json!({"ok": true}),
        )],
    )
    .await;
    let summary = session
        .finish(&SlackStopStreamOptions::new().with_final_text("456"))
        .await
        .expect("oversized finish flushes pending first");
    assert_eq!(summary.content, "123456");
    assert_eq!(summary.chunks_sent, 2);
}

#[tokio::test]
async fn native_session_restores_pending_buffer_when_stop_fails() {
    let (server, adapter) = native_test_server("C2", "20.3", &[]).await;
    Mock::given(method("POST"))
        .and(path("/chat.stopStream"))
        .and(body_json(
            json!({"channel": "C2", "ts": "20.3", "markdown_text": "123"}),
        ))
        .respond_with(ResponseTemplate::new(503).set_body_string("retry"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;

    let req = SlackStartStreamRequest::new("C2")
        .with_max_chunk_bytes(4)
        .with_buffer_threshold_bytes(4);
    let mut session = adapter.start_or_fallback_stream(&req).await.expect("start");
    session.append("12").await.expect("buffer pending");
    let stop_opts = SlackStopStreamOptions::new().with_final_text("3");
    let err = session.finish(&stop_opts).await.expect_err("stop 503");
    assert!(err.to_string().contains("HTTP 503"));
    assert_eq!(session.state(), SlackStreamState::Active);
    assert_eq!(session.pending_bytes(), 2);

    mount_json_posts(
        &server,
        &[(
            "/chat.stopStream",
            json!({"channel": "C2", "ts": "20.3", "markdown_text": "123"}),
            json!({"ok": true}),
        )],
    )
    .await;
    let summary = session.finish(&stop_opts).await.expect("retry finish");
    assert_eq!(summary.content, "123");
    assert_eq!(summary.chunks_sent, 1);
}

#[tokio::test]
async fn native_session_enforces_budget_and_clean_cancel() {
    let (_server, adapter) = native_test_server(
        "CBUDGET",
        "80.1",
        &[(
            "/chat.stopStream",
            json!({"channel": "CBUDGET", "ts": "80.1"}),
            json!({"ok": true}),
        )],
    )
    .await;
    let req = SlackStartStreamRequest::new("CBUDGET")
        .with_buffer_threshold_bytes(16)
        .with_max_total_bytes(8);
    let mut session = adapter
        .start_or_fallback_stream(&req)
        .await
        .expect("budget session");
    session.append("1234").await.expect("within budget");
    let over_append = session
        .append("56789")
        .await
        .expect_err("append over budget rejected");
    assert!(over_append.to_string().contains("total byte budget"));
    let over_finish = session
        .finish(&SlackStopStreamOptions::new().with_final_text("56789"))
        .await
        .expect_err("finish over budget rejected");
    assert!(over_finish.to_string().contains("total byte budget"));
    session.cancel().await.expect("cancel native stream");
    session.cancel().await.expect("idempotent cancel");
    assert_eq!(session.state(), SlackStreamState::Cancelled);
    assert_eq!(session.pending_bytes(), 0);
}
