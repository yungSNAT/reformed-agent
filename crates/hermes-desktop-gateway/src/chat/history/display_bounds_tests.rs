// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use hermes_agent::SessionPersistence;
use hermes_core::Message;
use serde_json::{json, Map, Value};

use super::display_bounds::{
    bound_inline_images_in_text, bound_row_content, build_resume_page,
    build_resume_page_with_limits, build_resume_reply, paginate_history, parse_page_request,
    prepare_resume_message, HistoryPageRequest, DEFAULT_MAX_INLINE_IMAGE_BYTES,
    MAX_HISTORY_PAGE_SIZE,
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
fn image_padding_ends_before_a_caption_or_another_image() {
    let prefix = "data:image/png;base64,";
    let omitted = "[inline image omitted: image/png, ~1 KiB]";
    for end in ["AAA=", "AA==", "AA%3D%3d", "AA=%3D"] {
        let image = format!("{prefix}AAAA{end}");
        let text = format!("{image}Caption+1 {image}{image}next");
        assert_eq!(
            bound_inline_images_in_text(&text, 7).as_ref(),
            format!("{omitted}Caption+1 {omitted}{omitted}next")
        );
    }
    let small = format!("{prefix}AA==Caption");
    assert!(matches!(
        bound_inline_images_in_text(&small, 4),
        Cow::Borrowed(_)
    ));
}

#[test]
fn escaped_image_payloads_count_towards_the_encoded_limit() {
    // Percent-encoded '0' and 'M' share one hex digit with '=', but neither ends a payload.
    for escaped in ["%30", "%4D"] {
        let image = format!("data:image/png;base64,AA{escaped}A==caption");
        assert_eq!(
            bound_inline_images_in_text(&image, 5),
            "[inline image omitted: image/png, ~1 KiB]caption"
        );
    }
    let image = "data:image/png;base64,%69VB%2B%2fAAA";
    let size = "%69VB%2B%2fAAA".len();
    assert!(matches!(
        bound_inline_images_in_text(image, size),
        Cow::Borrowed(_)
    ));
    let omitted = "[inline image omitted: image/png, ~1 KiB]";
    for suffix in ["%", "%G0", "%0G", "%2", "…"] {
        let text = format!("{image}{suffix}");
        assert_eq!(
            bound_inline_images_in_text(&text, size - 1).as_ref(),
            format!("{omitted}{suffix}")
        );
    }
    let text = format!("![photo](data:image/png;base64,{})", "%41".repeat(1600));
    assert_eq!(
        bound_inline_images_in_text(&text, 4096),
        "[inline image omitted: image/png, ~2 KiB]"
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
fn every_base64_and_subtype_byte_is_taken_into_the_replaced_image() {
    // Missing a base64 byte or the terminal padding would leave a tail.
    for payload in ["AA+AA", "AA/AA", "AA-AA", "AA_AA", "AAAA="] {
        let text = format!("<data:image/png;base64,{payload}>");
        assert_eq!(
            bound_inline_images_in_text(&text, 4).as_ref(),
            "<[inline image omitted: image/png, ~1 KiB]>",
            "payload {payload}"
        );
    }
    for subtype in ["vnd-a", "vnd.a", "svg+a", "vnd_a"] {
        let text = format!("data:image/{subtype};base64,AAAAA");
        assert_eq!(
            bound_inline_images_in_text(&text, 4).as_ref(),
            format!("[inline image omitted: image/{subtype}, ~1 KiB]"),
        );
    }
    // The longest subtype taken, and a payload of padding only, still name a size.
    let longest = "x".repeat(64);
    let text = format!("data:image/{longest};base64,=====");
    assert_eq!(
        bound_inline_images_in_text(&text, 4).as_ref(),
        format!("[inline image omitted: image/{longest}, ~1 KiB]"),
    );
}

#[test]
fn saved_rows_limit_only_string_images_larger_than_four_kib() {
    for row in [json!({}), json!({"content": null}), json!({"content": 42})] {
        let mut actual = row.clone();
        bound_row_content(&mut actual, DEFAULT_MAX_INLINE_IMAGE_BYTES);
        assert_eq!(actual, row);
    }
    for (size, omitted) in [(4096, false), (4097, true)] {
        let url = format!("data:image/png;base64,{}", fake_b64(size));
        let mut row = json!({"content": url});
        bound_row_content(&mut row, DEFAULT_MAX_INLINE_IMAGE_BYTES);
        assert_eq!(
            row["content"],
            if omitted {
                "[inline image omitted: image/png, ~3 KiB]"
            } else {
                &url
            }
        );
    }
}

#[test]
fn prepare_resume_message_bounds_content_and_copies_it_to_text() {
    let huge = fake_b64(5464);
    let row = json!({
        "id": 1,
        "session_id": "s1",
        "role": "user",
        "content": format!("Look: ![s](data:image/png;base64,{huge})"),
    });
    let prepared = prepare_resume_message(row, DEFAULT_MAX_INLINE_IMAGE_BYTES);
    let bounded = "Look: [inline image omitted: image/png, ~4 KiB]";
    assert_eq!(prepared["content"], bounded);
    assert_eq!(prepared["text"], bounded);
}

#[test]
fn a_resume_without_paging_gets_every_row_and_a_cursor_alone_gets_one_page() {
    let total = MAX_HISTORY_PAGE_SIZE + 1;
    let all = build_resume_page(numbered_rows(total), HistoryPageRequest::default()).unwrap();
    assert_eq!(all.messages.len(), total);
    assert!(!all.has_more);
    assert_eq!(all.messages[0]["text"], "msg-0");

    let before_only = HistoryPageRequest {
        limit: None,
        before: Some(total),
    };
    let page = build_resume_page(numbered_rows(total), before_only).unwrap();
    assert_eq!(page.messages.len(), MAX_HISTORY_PAGE_SIZE);
    assert_eq!(page.next_before, Some(1));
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
    )
    .unwrap();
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
    )
    .unwrap();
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
    )
    .unwrap();
    assert!(!p3.has_more, "final page reaches start of history");
    assert_eq!(p3.next_before, None);
    assert_eq!(p3.messages.len(), 1);
    assert_eq!(p3.messages[0]["content"], "msg-0");
}

#[test]
fn paginate_history_refuses_a_cursor_past_the_end_and_stops_at_zero() {
    let rows = numbered_rows(5);
    let page = |before| {
        paginate_history(
            rows.clone(),
            HistoryPageRequest {
                limit: Some(2),
                before: Some(before),
            },
            10,
        )
    };
    let err = page(6).expect_err("a cursor past the last row is refused");
    assert_eq!(err.0, INVALID_PARAMS);
    let at_end = page(5).expect("a cursor at the last row is taken");
    assert_eq!(at_end.messages[0]["content"], "msg-3");
    assert_eq!(at_end.next_before, Some(3));

    let at_zero = page(0).expect("a cursor at the first row is taken");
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
    )
    .unwrap();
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
        parse_page_request(&json_params(json!({"limit": 1, "before": 12})))
            .expect("numeric paging params"),
        HistoryPageRequest {
            limit: Some(1),
            before: Some(12),
        }
    );
    for invalid in [
        json!({"limit": 0}),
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
        paginate_history(Vec::new(), HistoryPageRequest::default(), 10).unwrap(),
        json!({}),
        false,
    );
    assert_eq!(idle["status"], "idle");
    assert_eq!(idle["has_more"], false);
    assert!(idle["next_before"].is_null());

    let working = build_resume_reply(
        "s1",
        paginate_history(Vec::new(), HistoryPageRequest::default(), 10).unwrap(),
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
    let bounded = "Look [inline image omitted: image/png, ~4 KiB]";
    assert_eq!(first["messages"][0]["content"], bounded);
    assert_eq!(first["messages"][0]["text"], bounded);

    let second = resume(Request {
        chat: Arc::clone(&chat),
        conn: conn.clone(),
        params: json_params(json!({"session_id": sid, "limit": 2, "before": 2})),
    })
    .await
    .expect("live resume page 2");
    assert_eq!(second["has_more"], false);
    assert!(second["next_before"].is_null());
    assert_eq!(second["messages"][0]["text"], "turn-0");

    let stale = resume(Request {
        chat,
        conn,
        params: json_params(json!({"session_id": sid, "before": 5})),
    })
    .await
    .expect_err("a cursor past the last message is refused");
    assert_eq!(stale.0, INVALID_PARAMS);
}

#[tokio::test]
async fn canonical_resume_snapshot_bounds_inline_images() {
    let huge = fake_b64(5464);
    let sid = "20261219_100001_c1d2e3";
    let messages = [
        Message::user(format!("Look ![shot](data:image/png;base64,{huge})")),
        Message::assistant("data:image/png;base64,tiny"),
    ];
    let (_home, chat, _legacy) = setup_saved_chat(sid, &messages);
    let (outbox, _rx) = tokio::sync::mpsc::unbounded_channel();
    let conn = Conn::new(2, outbox, true);
    let snapshot = chat
        .call(&conn, "session.resume", json!({"session_id": sid}))
        .await
        .expect("canonical resume");
    assert_eq!(snapshot["message_count"], 2);
    assert_eq!(
        snapshot["messages"][0]["content"],
        "Look [inline image omitted: image/png, ~4 KiB]"
    );
    assert_eq!(
        snapshot["messages"][1]["content"],
        "data:image/png;base64,tiny"
    );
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
        (json!({"session_id": sid, "limit": 0}), INVALID_PARAMS),
        (json!({"session_id": sid, "before": 2}), INVALID_PARAMS),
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
