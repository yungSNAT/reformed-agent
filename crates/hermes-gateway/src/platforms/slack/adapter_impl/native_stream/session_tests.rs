use serde_json::json;
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::super::native_stream_tests::{mount_json_posts, mount_status_post, test_slack_adapter};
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
    let summary_debug = format!("{summary:?}");
    assert!(summary_debug.contains("chunks_sent: 3"));
    assert!(!summary_debug.contains("abcdefghijkl"));
    let options_debug = format!("{stop_opts:?}");
    assert!(options_debug.contains("has_blocks: true"));
    assert!(!options_debug.contains("kl"));
    assert!(!options_debug.contains("copy_answer"));
    assert!(session.append("x").await.is_err());
    assert!(session.flush().await.is_err());
    assert!(session
        .finish(&SlackStopStreamOptions::new())
        .await
        .is_err());
    assert!(session.cancel().await.is_err());
}

#[tokio::test]
async fn stream_errors_do_not_echo_response_values() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let request = SlackStartStreamRequest::new("C1");
    for (body, expected) in [
        (
            json!({"ok":false, "error":"private_message"}),
            "error: unknown",
        ),
        (json!({"ok":"private_message"}), "response: line 1 column"),
    ] {
        let response = ResponseTemplate::new(200).set_body_json(body);
        mount_status_post(&server, "/chat.startStream", response).await;
        let err = adapter.start_stream(&request).await.unwrap_err();
        let diagnostic = format!("{err:?}");
        assert_eq!(diagnostic, err.to_string());
        assert!(!diagnostic.contains("private_message"));
        assert!(diagnostic.contains(expected));
        server.verify().await;
        server.reset().await;
    }
}

#[tokio::test]
async fn fallback_errors_do_not_echo_messages() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    let body = json!({"ok":false,"error":"private message"});
    let response = ResponseTemplate::new(200).set_body_json(body);
    mount_status_post(&server, "/chat.postMessage", response).await;
    let err = adapter
        .post_message("C1", "private message", None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("chat.postMessage error: unknown"));
    assert!(!err.to_string().contains("private message"));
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

async fn stall_once(
    server: &MockServer,
    endpoint: &str,
    body: &Value,
) -> std::sync::Arc<tokio::sync::Notify> {
    let seen = std::sync::Arc::new(tokio::sync::Notify::new());
    let signal = seen.clone();
    Mock::given(method("POST"))
        .and(path(endpoint))
        .and(body_json(body.clone()))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            ResponseTemplate::new(503).set_delay(std::time::Duration::from_secs(30))
        })
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
    seen
}

async fn drop_after_request<T>(
    operation: impl std::future::Future<Output = T>,
    arrived: &tokio::sync::Notify,
) {
    tokio::select! {
        _ = operation => panic!("request must still be pending"),
        signal = tokio::time::timeout(std::time::Duration::from_secs(5), arrived.notified()) => {
            signal.expect("request arrived");
        }
    }
}

#[tokio::test]
async fn interrupted_native_flush_and_stop_retain_only_pending_text() {
    let (server, adapter) = native_test_server(
        "C2",
        "1.0",
        &[(
            "/chat.appendStream",
            json!({"channel":"C2","ts":"1.0","markdown_text":"abcd"}),
            json!({"ok":true}),
        )],
    )
    .await;
    let tail = json!({"channel":"C2","ts":"1.0","markdown_text":"ef"});
    let stalled = stall_once(&server, "/chat.appendStream", &tail).await;
    let request = SlackStartStreamRequest::new("C2")
        .with_max_chunk_bytes(4)
        .with_buffer_threshold_bytes(4);
    let mut session = adapter
        .start_or_fallback_stream(&request)
        .await
        .expect("start");
    drop_after_request(session.append("abcdef"), &stalled).await;
    assert_eq!(session.pending_bytes(), 2);
    assert_eq!(session.delivered_content(), "abcd");
    let stop = SlackStopStreamOptions::new();
    let stalled = stall_once(&server, "/chat.stopStream", &tail).await;
    drop_after_request(session.finish(&stop), &stalled).await;
    assert_eq!(session.pending_bytes(), 2);
    mount_json_posts(&server, &[("/chat.stopStream", tail, json!({"ok":true}))]).await;
    assert_eq!(
        session.finish(&stop).await.expect("retry").content,
        "abcdef"
    );
}

#[tokio::test]
async fn cancelled_fallback_finish_resumes_after_the_first_post() {
    let server = MockServer::start().await;
    let adapter = test_slack_adapter(server.uri());
    mount_json_posts(
        &server,
        &[
            (
                "/chat.startStream",
                json!({"channel":"C2"}),
                json!({"ok":false,"error":"unknown_method"}),
            ),
            (
                "/chat.postMessage",
                json!({"channel":"C2","text":"abcd"}),
                json!({"ok":true,"ts":"1.0"}),
            ),
        ],
    )
    .await;
    let tail = json!({"channel":"C2","thread_ts":"1.0","text":"ef"});
    let stalled = stall_once(&server, "/chat.postMessage", &tail).await;
    let request = SlackStartStreamRequest::new("C2").with_max_chunk_bytes(4);
    let mut session = adapter
        .start_or_fallback_stream(&request)
        .await
        .expect("start");
    let stop = SlackStopStreamOptions::new().with_final_text("abcdef");
    drop_after_request(session.finish(&stop), &stalled).await;
    assert_eq!(session.delivered_content(), "abcd");
    mount_json_posts(
        &server,
        &[("/chat.postMessage", tail, json!({"ok":true,"ts":"2.0"}))],
    )
    .await;
    assert_eq!(
        session.finish(&stop).await.expect("retry").content,
        "abcdef"
    );
}

#[tokio::test]
async fn oversized_serialised_blocks_are_rejected_before_delivery() {
    let (server, adapter) = native_test_server("C2", "2.0", &[]).await;
    let request = SlackStartStreamRequest::new("C2");
    let mut session = adapter
        .start_or_fallback_stream(&request)
        .await
        .expect("start");
    let stop = SlackStopStreamOptions::new().with_blocks(json!(["\n".repeat(32 * 1024)]));
    let err = session.finish(&stop).await.expect_err("serialised size");
    assert!(err.to_string().contains("64 KiB"));
    let SessionBackend::Native(handle) = &mut session.backend else {
        panic!("native stream")
    };
    assert!(adapter.stop_stream(handle, &stop).await.is_err());
    assert_eq!(server.received_requests().await.expect("requests").len(), 1);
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
async fn failed_native_cancel_preserves_buffered_text_for_finish() {
    let (server, adapter) = native_test_server(
        "C3",
        "23.1",
        &[(
            "/chat.stopStream",
            json!({"channel": "C3", "ts": "23.1", "markdown_text": "keep"}),
            json!({"ok": true}),
        )],
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/chat.stopStream"))
        .and(body_json(json!({"channel": "C3", "ts": "23.1"})))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let req = SlackStartStreamRequest::new("C3").with_buffer_threshold_bytes(10);
    let mut session = adapter.start_or_fallback_stream(&req).await.unwrap();
    session.append("keep").await.unwrap();
    let err = session.cancel().await.unwrap_err();
    assert!(err.to_string().contains("HTTP 503"));
    assert_eq!(session.state(), SlackStreamState::Active);
    assert_eq!(session.pending_bytes(), 4);
    let summary = session
        .finish(&SlackStopStreamOptions::new())
        .await
        .unwrap();
    assert_eq!(summary.content, "keep");
    assert_eq!(session.pending_bytes(), 0);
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
        .with_max_chunk_bytes(3)
        .with_buffer_threshold_bytes(3);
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
async fn native_finish_retries_only_the_unacknowledged_tail() {
    let (server, adapter) = native_test_server(
        "C2",
        "20.4",
        &[(
            "/chat.appendStream",
            json!({"channel": "C2", "ts": "20.4", "markdown_text": "1234"}),
            json!({"ok": true}),
        )],
    )
    .await;
    let stop_body = json!({"channel": "C2", "ts": "20.4", "markdown_text": "56"});
    Mock::given(method("POST"))
        .and(path("/chat.stopStream"))
        .and(body_json(stop_body.clone()))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let req = SlackStartStreamRequest::new("C2")
        .with_max_chunk_bytes(4)
        .with_max_total_bytes(6);
    let mut session = adapter.start_or_fallback_stream(&req).await.expect("start");
    let options = SlackStopStreamOptions::new().with_final_text("123456");
    assert!(session.finish(&options).await.is_err());
    assert_eq!(session.delivered_content(), "1234");
    assert!(session.append("!").await.is_err());
    assert!(session
        .finish(&SlackStopStreamOptions::new().with_final_text("wrong"))
        .await
        .is_err());
    if let SessionBackend::Native(handle) = &mut session.backend {
        assert!(adapter.append_stream(handle, "!").await.is_err());
    }
    mount_json_posts(
        &server,
        &[("/chat.stopStream", stop_body, json!({"ok": true}))],
    )
    .await;
    let summary = session.finish(&options).await.expect("retry");
    assert_eq!(summary.content, "123456");
    assert_eq!(summary.chunks_sent, 2);
    assert_eq!(server.received_requests().await.expect("requests").len(), 4);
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
