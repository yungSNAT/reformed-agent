use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use hermes_agent::SessionPersistence;
use hermes_core::Message;
use serde_json::{json, Map, Value};

use super::display_bounds::{
    bound_content_value, bound_inline_images_in_text, build_resume_page_with_limits,
    build_resume_reply, paginate_history, parse_page_request, prepare_resume_message,
    HistoryPageRequest, DEFAULT_MAX_INLINE_IMAGE_BYTES, MAX_HISTORY_PAGE_SIZE,
};
use super::{resume, Chat, Request, INVALID_PARAMS, RESUME_NOT_FOUND, SESSION_ID_REQUIRED};
use crate::chat::Conn;

fn fake_b64(len: usize) -> String {
    format!("{}==", "A".repeat(len.saturating_sub(2)))
}

fn json_params(value: Value) -> Map<String, Value> {
    serde_json::from_value(value).expect("test params must be a JSON object")
}

fn numbered_rows(count: usize) -> Vec<Value> {
    (0..count)
        .map(|idx| {
            json!({
                "id": idx + 1,
                "session_id": "sess-1",
                "role": if idx % 2 == 0 { "user" } else { "assistant" },
                "content": format!("msg-{idx}"),
            })
        })
        .collect()
}

fn setup_saved_chat(
    session_id: &str,
    messages: &[Message],
) -> (tempfile::TempDir, Arc<Chat>, Conn) {
    let home = tempfile::tempdir().expect("tempdir for history tests");
    persist_in(home.path(), session_id, messages);
    let config =
        hermes_config::load_config(home.path().to_str()).expect("load config from empty temp home");
    let chat = Arc::new(Chat::new(config));
    let (outbox, _rx) = tokio::sync::mpsc::unbounded_channel();
    let conn = Conn::new(1, outbox, false);
    (home, chat, conn)
}

fn persist_in(home: &Path, session_id: &str, messages: &[Message]) {
    SessionPersistence::new(home)
        .persist_session(session_id, messages, Some("m"), Some("desktop"), None, None)
        .expect("persist test session");
}

#[test]
fn oversized_markdown_and_bare_inline_images_are_replaced_with_placeholders() {
    let png_b64 = fake_b64(5464);
    let jpeg_b64 = fake_b64(10924);
    let text = format!(
        "Before ![shot](data:image/png;base64,{png_b64}) middle data:image/JPEG;BASE64,{jpeg_b64} after"
    );
    let bounded = bound_inline_images_in_text(&text, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    assert_eq!(
        bounded.as_ref(),
        "Before [inline image omitted: image/png, ~4 KiB] middle [inline image omitted: image/jpeg, ~8 KiB] after"
    );
}

#[test]
fn small_thumbnails_non_image_and_malformed_data_urls_are_preserved() {
    let exact_limit = format!("![ok](data:image/png;base64,{})", fake_b64(64));
    assert!(matches!(
        bound_inline_images_in_text(&exact_limit, 64),
        Cow::Borrowed(s) if s == exact_limit
    ));
    let over_limit = format!("![big](data:image/png;base64,{})", fake_b64(65));
    assert_eq!(
        bound_inline_images_in_text(&over_limit, 64).as_ref(),
        "[inline image omitted: image/png, ~1 KiB]"
    );

    let long_subtype = "x".repeat(65);
    let cases = [
        "".to_owned(),
        "short".to_owned(),
        format!("data:text/plain;base64,{}", fake_b64(200)),
        "data:image/svg+xml,<svg/>".to_owned(),
        "data:image/png;charset=utf-8,hello".to_owned(),
        "data:image/png".to_owned(),
        format!("data:image/;base64,{}", fake_b64(200)),
        format!("data:image/{long_subtype};base64,{}", fake_b64(200)),
        "data:image/png;base64,".to_owned(),
    ];
    for case in &cases {
        let out = bound_inline_images_in_text(case, 16);
        assert!(
            matches!(out, Cow::Borrowed(s) if s == case),
            "expected untouched input for {case}"
        );
    }
}

#[test]
fn markdown_span_edges_preserve_surrounding_syntax_and_utf8_boundaries() {
    let huge = fake_b64(80);
    let inputs = [
        (
            format!("(data:image/png;base64,{huge})"),
            "([inline image omitted: image/png, ~1 KiB])",
        ),
        (
            format!("tail](data:image/png;base64,{huge})"),
            "tail]([inline image omitted: image/png, ~1 KiB])",
        ),
        (
            format!("[link](data:image/png;base64,{huge})"),
            "[link]([inline image omitted: image/png, ~1 KiB])",
        ),
        (
            format!("![line1\nline2](data:image/png;base64,{huge})"),
            "![line1\nline2]([inline image omitted: image/png, ~1 KiB])",
        ),
        (
            format!("prefix \u{1f389}![\u{56fe}\u{7247}](data:image/webp;base64,{huge})\u{65e5}\u{672c}\u{8a9e}"),
            "prefix \u{1f389}[inline image omitted: image/webp, ~1 KiB]\u{65e5}\u{672c}\u{8a9e}",
        ),
        (
            format!("\u{00e9}data:image/gif;base64,{huge}\u{1f525}"),
            "\u{00e9}[inline image omitted: image/gif, ~1 KiB]\u{1f525}",
        ),
    ];
    for (raw, expected) in inputs {
        let out = bound_inline_images_in_text(&raw, 16);
        assert_eq!(out.as_ref(), expected, "mismatch for {raw}");
    }
}

#[test]
fn structured_image_url_blocks_and_deep_values_are_bounded_cleanly() {
    let huge = fake_b64(5464);
    let mut blocks = json!([
        {"type": "text", "text": "Inspect this screenshot", "seq": 1, "ok": true, "meta": null},
        {"type": "image_url", "image_url": {"url": format!("data:image/jpeg;base64,{huge}")}},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,tiny"}},
        {"type": "image_url", "image_url": {"url": "https://example.com/pic.png"}}
    ]);
    bound_content_value(&mut blocks, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    assert_eq!(blocks[0]["text"], "Inspect this screenshot");
    assert_eq!(
        blocks[1]["image_url"]["url"],
        "[inline image omitted: image/jpeg, ~4 KiB]"
    );
    assert_eq!(blocks[2]["image_url"]["url"], "data:image/png;base64,tiny");
    assert_eq!(blocks[3]["image_url"]["url"], "https://example.com/pic.png");

    let mut deep = Value::String(format!("data:image/png;base64,{huge}"));
    for _ in 0..20 {
        deep = Value::Array(vec![deep]);
    }
    bound_content_value(&mut deep, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    let mut cursor = &deep;
    for _ in 0..20 {
        cursor = &cursor[0];
    }
    assert!(
        cursor
            .as_str()
            .is_some_and(|s| s.starts_with("data:image/png;base64,")),
        "leaf beyond max depth should remain untouched"
    );
}

#[test]
fn prepare_resume_message_moves_string_content_to_text_without_duplication() {
    let huge = fake_b64(5464);
    let row = json!({
        "id": 1,
        "session_id": "s1",
        "role": "user",
        "content": format!("Look: ![s](data:image/png;base64,{huge})"),
    });
    let prepared = prepare_resume_message(row, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    assert!(
        prepared.get("content").is_none(),
        "string content must be moved to text without duplication"
    );
    assert_eq!(
        prepared["text"],
        "Look: [inline image omitted: image/png, ~4 KiB]"
    );
}

#[test]
fn prepare_resume_message_bounds_structured_text_only_and_non_object_rows() {
    let huge = fake_b64(5464);
    let structured = json!({
        "id": 2,
        "role": "user",
        "content": [
            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{huge}")}}
        ]
    });
    let prepared_struct = prepare_resume_message(structured, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    assert!(
        prepared_struct.get("text").is_none(),
        "structured content must not be duplicated into text"
    );
    assert_eq!(
        prepared_struct["content"][0]["image_url"]["url"],
        "[inline image omitted: image/png, ~4 KiB]"
    );

    let text_only = prepare_resume_message(
        json!({"role": "assistant", "text": format!("data:image/png;base64,{huge}")}),
        DEFAULT_MAX_INLINE_IMAGE_BYTES,
    );
    assert_eq!(
        text_only["text"],
        "[inline image omitted: image/png, ~4 KiB]"
    );

    let bare_string = prepare_resume_message(
        Value::String(format!("data:image/png;base64,{huge}")),
        DEFAULT_MAX_INLINE_IMAGE_BYTES,
    );
    assert_eq!(bare_string, "[inline image omitted: image/png, ~4 KiB]");
    assert_eq!(
        prepare_resume_message(json!({"role": "assistant"}), 64),
        json!({"role": "assistant"})
    );
}

#[test]
fn paginate_history_walks_pages_deterministically_to_history_start() {
    let rows = numbered_rows(5);
    let p1 = paginate_history(
        rows.clone(),
        HistoryPageRequest {
            limit: Some(2),
            before: None,
        },
        MAX_HISTORY_PAGE_SIZE,
    );
    assert_eq!(p1.total_messages, 5);
    assert!(p1.has_more, "page 1 should have older history");
    assert_eq!(p1.next_before, Some(3));
    assert_eq!(p1.messages[0]["content"], "msg-3");
    assert_eq!(p1.messages[1]["content"], "msg-4");

    let p2 = paginate_history(
        rows.clone(),
        HistoryPageRequest {
            limit: Some(2),
            before: p1.next_before,
        },
        MAX_HISTORY_PAGE_SIZE,
    );
    assert!(p2.has_more, "page 2 should have older history");
    assert_eq!(p2.next_before, Some(1));
    assert_eq!(p2.messages[0]["content"], "msg-1");
    assert_eq!(p2.messages[1]["content"], "msg-2");

    let p3 = paginate_history(
        rows,
        HistoryPageRequest {
            limit: Some(2),
            before: p2.next_before,
        },
        MAX_HISTORY_PAGE_SIZE,
    );
    assert!(!p3.has_more, "final page reaches start of history");
    assert_eq!(p3.next_before, None);
    assert_eq!(p3.messages.len(), 1);
    assert_eq!(p3.messages[0]["content"], "msg-0");
}

#[test]
fn paginate_history_handles_zero_limit_and_out_of_range_before() {
    let rows = numbered_rows(5);
    let zero_limit = paginate_history(
        rows.clone(),
        HistoryPageRequest {
            limit: Some(0),
            before: None,
        },
        10,
    );
    assert!(
        zero_limit.messages.is_empty(),
        "limit=0 returns empty slice"
    );
    assert_eq!(zero_limit.total_messages, 5);
    assert!(zero_limit.has_more, "limit=0 still reports older messages");
    assert_eq!(zero_limit.next_before, Some(5));

    let out_of_range = paginate_history(
        rows.clone(),
        HistoryPageRequest {
            limit: Some(2),
            before: Some(999),
        },
        10,
    );
    assert_eq!(out_of_range.messages[0]["content"], "msg-3");
    assert_eq!(out_of_range.next_before, Some(3));

    let at_zero = paginate_history(
        rows,
        HistoryPageRequest {
            limit: Some(2),
            before: Some(0),
        },
        10,
    );
    assert!(at_zero.messages.is_empty(), "before=0 has no older rows");
    assert!(!at_zero.has_more, "before=0 cannot have more history");
    assert_eq!(at_zero.next_before, None);
}

#[test]
fn build_resume_page_clamps_limit_and_bounds_returned_slice() {
    let huge = fake_b64(80);
    let mut rows = numbered_rows(5);
    rows[4]["content"] = Value::String(format!("![end](data:image/png;base64,{huge})"));
    let clamped = build_resume_page_with_limits(
        rows,
        HistoryPageRequest {
            limit: Some(50),
            before: None,
        },
        3,
        16,
    );
    assert_eq!(clamped.messages.len(), 3);
    assert_eq!(clamped.total_messages, 5);
    assert_eq!(clamped.messages[0]["text"], "msg-2");
    assert_eq!(
        clamped.messages[2]["text"],
        "[inline image omitted: image/png, ~1 KiB]"
    );
    assert_eq!(clamped.next_before, Some(2));
}

#[test]
fn parse_page_request_and_build_resume_reply_validate_params_and_status() {
    assert_eq!(
        parse_page_request(&json_params(json!({}))).expect("empty params"),
        HistoryPageRequest::default()
    );
    assert_eq!(
        parse_page_request(&json_params(json!({"limit": null, "before": null})))
            .expect("null paging params"),
        HistoryPageRequest::default()
    );
    assert_eq!(
        parse_page_request(&json_params(json!({"limit": 0, "before": 12})))
            .expect("numeric paging params"),
        HistoryPageRequest {
            limit: Some(0),
            before: Some(12),
        }
    );
    for invalid in [
        json!({"limit": -1}),
        json!({"limit": "2"}),
        json!({"before": 1.5}),
        json!({"before": true}),
    ] {
        let err = parse_page_request(&json_params(invalid)).expect_err("invalid paging param");
        assert_eq!(err.0, INVALID_PARAMS);
    }

    let idle = build_resume_reply(
        "s1",
        paginate_history(Vec::new(), HistoryPageRequest::default(), 10),
        json!({}),
        false,
    );
    assert_eq!(idle["status"], "idle");
    assert_eq!(idle["has_more"], false);
    assert!(idle["next_before"].is_null());

    let working = build_resume_reply(
        "s1",
        paginate_history(Vec::new(), HistoryPageRequest::default(), 10),
        json!({}),
        true,
    );
    assert_eq!(working["status"], "working");
    assert_eq!(working["running"], true);
}

#[tokio::test]
async fn resume_rpc_pages_and_bounds_inline_images_across_cold_and_live_calls() {
    let huge = fake_b64(5464);
    let sid = "20261219_100000_a1b2c3";
    let messages = [
        Message::user("turn-0"),
        Message::assistant("reply-0"),
        Message::user(format!("Look ![shot](data:image/png;base64,{huge})")),
        Message::assistant("reply-1"),
    ];
    let (_home, chat, conn) = setup_saved_chat(sid, &messages);

    let first = resume(Request {
        chat: Arc::clone(&chat),
        conn: conn.clone(),
        params: json_params(json!({"session_id": sid, "limit": 2})),
    })
    .await
    .expect("cold resume page 1");
    assert_eq!(first["message_count"], 2);
    assert_eq!(first["total_messages"], 4);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["next_before"], 2);
    assert!(first["messages"][0].get("content").is_none());
    assert_eq!(
        first["messages"][0]["text"],
        "Look [inline image omitted: image/png, ~4 KiB]"
    );

    let second = resume(Request {
        chat,
        conn,
        params: json_params(json!({"session_id": sid, "limit": 2, "before": 2})),
    })
    .await
    .expect("live resume page 2");
    assert_eq!(second["has_more"], false);
    assert!(second["next_before"].is_null());
    assert_eq!(second["messages"][0]["text"], "turn-0");
}

#[tokio::test]
async fn resume_rpc_rejects_bad_params_empty_sessions_and_invalid_ids() {
    let sid = "20261219_100002_b1c2d3";
    let empty_sid = "20261219_100003_e4f5a6";
    let (home, chat, conn) = setup_saved_chat(sid, &[Message::user("hello")]);
    persist_in(home.path(), empty_sid, &[]);

    let cases = [
        (json!({}), SESSION_ID_REQUIRED),
        (json!({"session_id": sid, "limit": -5}), INVALID_PARAMS),
        (json!({"session_id": empty_sid}), RESUME_NOT_FOUND),
        (json!({"session_id": "../bad"}), RESUME_NOT_FOUND),
    ];
    for (params, expected_code) in cases {
        let err = resume(Request {
            chat: Arc::clone(&chat),
            conn: conn.clone(),
            params: json_params(params),
        })
        .await
        .expect_err("invalid resume request must be refused");
        assert_eq!(err.0, expected_code);
    }
    assert!(
        !chat.lock_sessions().contains_key(sid),
        "rejected requests must not restore the session"
    );
}
