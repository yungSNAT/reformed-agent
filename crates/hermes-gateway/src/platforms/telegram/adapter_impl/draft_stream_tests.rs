// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub(super) struct SinkWarnSubscriber;

impl tracing::Subscriber for SinkWarnSubscriber {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

pub(super) async fn with_warn_subscriber<F: std::future::Future>(fut: F) -> F::Output {
    use tracing::instrument::WithSubscriber as _;
    fut.with_subscriber(SinkWarnSubscriber).await
}

pub(super) fn draft_adapter(api_base: String, parse_markdown: bool) -> TelegramAdapter {
    let cfg: TelegramConfig = serde_json::from_value(serde_json::json!({
        "token": "fake_token_12345",
        "parse_markdown": parse_markdown,
        "rich_messages": false
    }))
    .expect("valid telegram config");
    let mut adapter = TelegramAdapter::new(cfg).expect("telegram adapter");
    adapter.api_base = api_base;
    adapter
}

pub(super) fn immediate_config() -> TelegramDraftStreamConfig {
    TelegramDraftStreamConfig {
        update_interval: Duration::ZERO,
        min_delta_chars: 0,
        ..TelegramDraftStreamConfig::default()
    }
}

pub(super) async fn mount_json(
    server: &MockServer,
    endpoint: &str,
    status: u16,
    body: serde_json::Value,
) {
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(server)
        .await;
}

pub(super) async fn mount_json_once(
    server: &MockServer,
    endpoint: &str,
    status: u16,
    body: serde_json::Value,
) {
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

pub(super) async fn mount_status_once(
    server: &MockServer,
    endpoint: &str,
    status: u16,
    body: &str,
) {
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

pub(super) async fn requests_for(server: &MockServer, endpoint: &str) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .expect("recorded mock requests")
        .into_iter()
        .filter(|req| req.url.path() == endpoint)
        .map(|req| req.body_json::<serde_json::Value>().expect("json body"))
        .collect()
}

#[test]
fn draft_id_slicing_and_key_helpers_enforce_bounds() {
    let adapter = draft_adapter("http://127.0.0.1:1".to_string(), false);
    assert_eq!(adapter.next_draft_id(), 1);
    assert_eq!(adapter.next_draft_id(), 2);
    adapter
        .draft_id_counter
        .store(MAX_DRAFT_ID - 1, Ordering::Relaxed);
    assert_eq!(adapter.next_draft_id(), MAX_DRAFT_ID_I64);
    assert_eq!(adapter.next_draft_id(), 1);

    assert!(validate_draft_id(1).is_ok());
    assert!(validate_draft_id(MAX_DRAFT_ID_I64).is_ok());
    assert!(validate_draft_id(0).is_err());
    assert!(validate_draft_id(-5).is_err());
    assert!(validate_draft_id(MAX_DRAFT_ID_I64 + 1).is_err());

    assert_eq!(slice_utf8_chars("é🦀a", 0), "");
    assert_eq!(slice_utf8_chars("é🦀a", 2), "é🦀");
    assert_eq!(slice_utf8_chars("é🦀a", 10), "é🦀a");

    assert_eq!(draft_capability_key(" 123 ", None), "123");
    assert_eq!(draft_capability_key("123:45", None), "123:45");
    assert_eq!(draft_capability_key("123:45", Some(99)), "123:99");
    assert_eq!(draft_capability_key("123:45", Some(0)), "123:45");
    assert_eq!(draft_capability_key("123:45", Some(-3)), "123:45");
    assert_eq!(draft_capability_key("123:-5", None), "123");
    assert_eq!(draft_capability_key("123", Some(0)), "123");

    let cfg = TelegramDraftStreamConfig::default();
    assert_eq!(cfg.update_interval, Duration::from_millis(300));
    assert_eq!(cfg.min_delta_chars, 24);
    assert_eq!(cfg.max_accumulated_bytes, 256 * 1024);
    assert!(cfg.parse_mode.is_none());
}

#[test]
fn parse_error_classifier_distinguishes_markup_errors() {
    for msg in [
        "Bad Request: can't parse entities: unsupported start tag",
        "Bad Request: can't find end of the entity starting at byte offset 4",
        "Bad Request: Character '_' must be escaped",
    ] {
        let err = GatewayError::SendFailed(msg.to_string());
        assert!(is_telegram_parse_error(&err), "expected parse error: {msg}");
        assert!(
            !is_draft_unsupported_error(&err),
            "parse error must not latch fallback: {msg}"
        );
    }
    assert!(is_telegram_parse_error(&GatewayError::Platform(
        "unexpected end tag".to_string()
    )));
    assert!(!is_telegram_parse_error(&GatewayError::ConnectionFailed(
        "can't parse entities".to_string()
    )));
}

#[test]
fn capability_error_classifier_avoids_permission_and_lifecycle_false_positives() {
    for msg in [
        "Telegram API returned HTTP 404 Not Found: method not found",
        "Bad Request: sendMessageDraft is not supported",
        "Bad Request: DRAFT_PEER_INVALID",
        "Bad Request: PEER_TYPE_INVALID",
        "Bad Request: cannot use in supergroup",
        "Bad Request: not allowed in group chats",
        "Bad Request: unknown field draft_id",
        "Bad Request: only available in private chats",
    ] {
        let err = GatewayError::SendFailed(msg.to_string());
        assert!(is_draft_unsupported_error(&err), "expected fallback: {msg}");
    }
    for err in [
        GatewayError::SendFailed("Forbidden: bot was kicked from the group chat".into()),
        GatewayError::SendFailed("Bad Request: group chat was upgraded to a supergroup".into()),
        GatewayError::SendFailed("Bad Request: group is deactivated".into()),
        GatewayError::SendFailed("Bad Request: TOPIC_CLOSED".into()),
        GatewayError::SendFailed("Forbidden: CHAT_WRITE_FORBIDDEN".into()),
        GatewayError::SendFailed("Telegram API returned HTTP 500 Internal Server Error".into()),
        GatewayError::RateLimited {
            retry_after_secs: Some(2),
        },
        GatewayError::ConnectionFailed("method not found".into()),
        GatewayError::Auth("invalid token".into()),
    ] {
        assert!(
            !is_draft_unsupported_error(&err),
            "unexpected fallback: {err:?}"
        );
    }
}

#[test]
fn fallback_cache_tracks_chat_and_topic_scope_with_bounded_capacity() {
    let adapter = draft_adapter("http://127.0.0.1:1".to_string(), false);
    adapter.remember_draft_fallback("-1001", None);
    assert!(adapter.is_draft_fallback_active("-1001", None));
    assert!(adapter.is_draft_fallback_active("-1001", Some(7)));
    assert!(!adapter.is_draft_fallback_active("42", None));
    assert!(adapter.clear_draft_fallback("-1001", None));
    assert!(!adapter.clear_draft_fallback("-1001", None));

    adapter.remember_draft_fallback_capped("c1", None, 2);
    adapter.remember_draft_fallback_capped("c2", None, 2);
    adapter.remember_draft_fallback_capped("c1", None, 2);
    assert!(adapter.is_draft_fallback_active("c2", None));
    adapter.remember_draft_fallback_capped("c3", None, 2);
    assert!(adapter.is_draft_fallback_active("c3", None));
    assert!(!adapter.is_draft_fallback_active("c1", None));

    let _guard = tracing::subscriber::set_default(SinkWarnSubscriber);
    let span = tracing::warn_span!("draft_cache", k = tracing::field::Empty);
    span.record("k", 1);
    span.follows_from(tracing::span::Id::from_u64(1));
    let _enter = span.enter();
}

#[tokio::test]
async fn send_message_draft_validates_inputs_and_bounds_utf8() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);
    assert!(adapter
        .send_message_draft("   ", 1, "hi", None, None)
        .await
        .is_err());
    assert!(adapter
        .send_message_draft("123", 0, "hi", None, None)
        .await
        .is_err());
    assert!(adapter
        .send_message_draft("123", 1, "   ", None, None)
        .await
        .is_err());
    assert!(requests_for(&server, "/sendMessageDraft").await.is_empty());

    mount_json(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({ "ok": true, "result": true }),
    )
    .await;
    let overlong = "🦀".repeat(MAX_MESSAGE_LENGTH + 5);
    adapter
        .send_message_draft("123:45", 7, &overlong, None, None)
        .await
        .expect("bounded draft succeeds");
    adapter
        .send_message_draft("123", 8, "a_b", Some("MarkdownV2"), None)
        .await
        .expect("formatted MarkdownV2 draft succeeds");

    let reqs = requests_for(&server, "/sendMessageDraft").await;
    assert_eq!(reqs[0]["chat_id"], "123");
    assert_eq!(reqs[0]["draft_id"], 7);
    assert_eq!(reqs[0]["message_thread_id"], 45);
    assert!(reqs[0].get("parse_mode").is_none());
    let sent_text = reqs[0]["text"].as_str().expect("draft text");
    assert_eq!(sent_text.chars().count(), MAX_MESSAGE_LENGTH);
    assert_eq!(reqs[1]["parse_mode"], "MarkdownV2");
    assert_eq!(reqs[1]["text"], "a\\_b");
}

#[tokio::test]
async fn send_message_draft_reports_false_results() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);
    mount_json_once(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({ "ok": true, "result": false, "description": "draft rejected" }),
    )
    .await;
    mount_json_once(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({ "ok": true, "result": false }),
    )
    .await;

    let err = adapter
        .send_message_draft("123", 8, "hello", None, None)
        .await
        .expect_err("result=false must error");
    assert!(err.to_string().contains("draft rejected"));

    let default_err = adapter
        .send_message_draft("123", 9, "hello", None, None)
        .await
        .expect_err("result=false without description must error");
    assert!(default_err
        .to_string()
        .contains("sendMessageDraft returned false"));
}

#[tokio::test]
async fn send_message_draft_requires_an_explicit_acknowledgement() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);
    mount_json_once(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({"ok": true}),
    )
    .await;
    assert!(adapter
        .send_message_draft("123", 8, "preview", None, None)
        .await
        .is_err());

    mount_status_once(
        &server,
        "/sendMessageDraft",
        400,
        "Bad Request: message thread not found",
    )
    .await;
    mount_json_once(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({
            "ok": false, "description": "retry rejected"
        }),
    )
    .await;
    let error = adapter
        .send_message_draft("123", 9, "preview", None, Some(42))
        .await
        .expect_err("failed fallback");
    assert!(error.to_string().contains("retry rejected"));
    assert_eq!(requests_for(&server, "/sendMessageDraft").await.len(), 3);
}

#[tokio::test]
async fn formatted_draft_at_the_character_limit_keeps_its_parse_mode() {
    let server = MockServer::start().await;
    mount_json_once(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({"ok": true, "result": true}),
    )
    .await;
    let adapter = draft_adapter(server.uri(), false);
    let text = "é".repeat(MAX_MESSAGE_LENGTH);
    adapter
        .send_message_draft("123", 7, &text, Some("HTML"), None)
        .await
        .unwrap();
    let drafts = requests_for(&server, "/sendMessageDraft").await;
    assert_eq!(drafts[0]["parse_mode"], "HTML");
    assert_eq!(drafts[0]["text"], text);
}

#[tokio::test]
async fn send_message_draft_falls_back_to_plain_on_parse_or_expansion() {
    with_warn_subscriber(async {
        let server = MockServer::start().await;
        let adapter = draft_adapter(server.uri(), false);
        mount_status_once(
            &server,
            "/sendMessageDraft",
            400,
            "Bad Request: can't parse entities: unsupported start tag",
        )
        .await;
        for _ in 0..2 {
            mount_json_once(
                &server,
                "/sendMessageDraft",
                200,
                serde_json::json!({ "ok": true, "result": true }),
            )
            .await;
        }
        mount_status_once(&server, "/sendMessageDraft", 500, "internal failure").await;

        adapter
            .send_message_draft("123", 1, "<b>unclosed", Some("HTML"), Some(9))
            .await
            .expect("HTML parse error falls back to plain");
        let underscores = "_".repeat(3000);
        adapter
            .send_message_draft("123", 2, &underscores, Some("MarkdownV2"), None)
            .await
            .expect("expanded MarkdownV2 sends plain");
        assert!(adapter
            .send_message_draft("123", 3, "<b>ok</b>", Some("HTML"), None)
            .await
            .is_err());

        let reqs = requests_for(&server, "/sendMessageDraft").await;
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0]["parse_mode"], "HTML");
        assert_eq!(reqs[0]["message_thread_id"], 9);
        assert!(reqs[1].get("parse_mode").is_none() && reqs[1]["text"] == "<b>unclosed");
        assert!(reqs[2].get("parse_mode").is_none() && reqs[2]["text"] == underscores);
    })
    .await;
}
