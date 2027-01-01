// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Unit tests for session parsing, Markdown AST rendering, and streaming translation.

use serde_json::json;

use crate::markdown::InlineNode;
use crate::markdown::MAX_INPUT_BYTES;
use crate::markdown::MarkdownBlock;
use crate::markdown::render_markdown;
use crate::rpc::GatewayNotification;

use super::DEFAULT_SESSION_LIMIT;
use super::MAX_SESSION_LIMIT;
use super::MessageRole;
use super::MessageStatus;
use super::StreamAccumulator;
use super::StreamEvent;
use super::clamp_session_limit;
use super::parse_session_history;
use super::parse_session_list;
use super::parse_setup_status;
use super::parse_submit_ack;

#[test]
fn a_prompt_shows_how_many_images_it_had_and_not_their_paths() {
    let id = "0123456789abcdef0123456789abcdef";
    let unix = format!("[Image attached at: /home/heron/images/upload_{id}.png]");
    let windows = format!("[Image attached at: C:\\My files\\images\\upload_{id}.jpg]");
    let own = "see\n\n[Image attached at: src/upload_notes.rs]";
    let short = "see\n\n[Image attached at: /images/upload_0123.png]";
    let odd = format!(
        "see\n\n[Image attached at: /images/upload_{}.png]",
        "z".repeat(32)
    );
    let mixed = format!("see\n\n{unix}\nmore");
    let cases = [
        (format!("look\n\n{unix}"), "look\n\nAttached: 1 image"),
        (
            format!("a\n\nb\n\n{unix}\n{windows}"),
            "a\n\nb\n\nAttached: 2 images",
        ),
        // The person's own words stay as they are.
        (own.to_owned(), own),
        (short.to_owned(), short),
        (odd.clone(), &odd),
        (mixed.clone(), &mixed),
        (unix.clone(), &unix),
        ("ends\n\n".to_owned(), "ends\n\n"),
    ];
    for (text, shown) in &cases {
        let history = parse_session_history(
            "s1",
            json!({
                "session_id": "s1",
                "messages": [
                    { "role": "user", "content": text },
                    { "role": "assistant", "content": text },
                ],
                "pending": [{ "status": "started", "input_id": "p1", "text": text }],
            }),
        )
        .expect("history should parse");
        let contents: Vec<&str> = history
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(contents, [*shown, text, *shown]);
    }
}

#[test]
fn the_list_names_a_chat_by_its_words_and_not_by_the_path_of_an_image() {
    let row = |preview: &str| {
        json!({
            "id": preview, "title": "", "preview": preview, "started_at": 1, "updated_at": 1,
            "message_count": 1, "source": "desktop"
        })
    };
    let page = parse_session_list(json!({
        "sessions": [
            row("look [Image attached at: C:\\Users\\heron\\images\\upload_0123"),
            row("an [Image of a heron]"),
        ],
        "next_offset": null
    }))
    .expect("the list should parse");
    let previews: Vec<&str> = page.sessions.iter().map(|s| s.preview.as_str()).collect();
    assert_eq!(previews, ["look", "an [Image of a heron]"]);
}

#[test]
fn clamps_session_limits_and_parses_session_lists() {
    assert_eq!(clamp_session_limit(None), DEFAULT_SESSION_LIMIT);
    assert_eq!(clamp_session_limit(Some(0)), 1);
    assert_eq!(clamp_session_limit(Some(999)), MAX_SESSION_LIMIT);

    let page = parse_session_list(json!({
        "sessions": [
            {
                "id": "sess-1",
                "title": "Cedar Chat",
                "preview": "Cedar prompt",
                "started_at": 100,
                "updated_at": 200,
                "message_count": 2,
                "source": "desktop"
            }
        ],
        "next_offset": 1
    }))
    .expect("valid session list must parse");
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].id, "sess-1");
    assert_eq!(page.next_offset, Some(1));

    assert!(parse_session_list(json!("invalid")).is_err());
}

#[test]
fn parses_session_history_roles_and_sanitizes_markdown_blocks() {
    let history = parse_session_history(
        "fallback-id",
        json!({
            "session_id": "",
            "running": true,
            "messages": [
                { "id": "u1", "role": "user", "content": "Hello" },
                { "role": "assistant", "text": "**Safe** [bad](javascript:alert(1))" },
                { "role": "system", "content": "Sys note" },
                { "role": "error", "content": "Err note" }
            ]
        }),
    )
    .expect("valid history must parse");

    assert_eq!(history.session_id, "fallback-id");
    assert!(history.running);
    assert_eq!(history.message_count, 4);
    assert_eq!(history.messages[0].id, "u1");
    assert_eq!(history.messages[0].role, MessageRole::User);
    assert_eq!(history.messages[1].id, "msg-1");
    assert_eq!(history.messages[1].role, MessageRole::Assistant);
    assert_eq!(history.messages[2].role, MessageRole::System);
    assert_eq!(history.messages[3].role, MessageRole::Error);

    let has_safe_strong = history.messages[1].blocks.iter().any(|block| {
        matches!(
            block,
            MarkdownBlock::Paragraph { children }
                if children.iter().any(|node| matches!(node, InlineNode::Strong { .. }))
        )
    });
    assert!(has_safe_strong, "assistant markdown must parse to AST");
    let has_js_link = history.messages[1].blocks.iter().any(|block| {
        matches!(
            block,
            MarkdownBlock::Paragraph { children }
                if children.iter().any(|node| matches!(node, InlineNode::Link { .. }))
        )
    });
    assert!(!has_js_link, "javascript: link must be stripped from AST");

    assert!(parse_session_history("fallback", json!({})).is_err());
}

#[test]
fn a_persons_own_message_is_not_read_as_markdown() {
    let typed = "x = 1\n# note\ny = a * b * c";
    let history = parse_session_history(
        "s1",
        json!({
            "messages": [
                { "role": "user", "content": typed },
                { "role": "assistant", "content": typed }
            ]
        }),
    )
    .expect("valid history must parse");
    let [mine, reply] = history.messages.as_slice() else {
        panic!("both messages must be listed");
    };
    assert_eq!((mine.content.as_str(), mine.blocks.len()), (typed, 0));
    assert_eq!((reply.content.as_str(), reply.blocks.len()), (typed, 3));
}

#[test]
fn parses_submit_ack_and_setup_status_variants() {
    let ack = parse_submit_ack(
        "s1".to_owned(),
        "sub-1".to_owned(),
        &json!({ "admission_id": "adm-1", "status": "queued" }),
    );
    assert_eq!(ack.admission_id.as_deref(), Some("adm-1"));
    assert_eq!(ack.status, "queued");

    assert_eq!(
        parse_setup_status(
            &json!({ "ready": true, "reason": "ready", "provider_configured": true })
        ),
        Some((true, "ready".to_owned(), true))
    );
    assert_eq!(
        parse_setup_status(&json!({ "ready": false })),
        Some((false, "no_model".to_owned(), false))
    );
    assert_eq!(parse_setup_status(&json!({})), None);
}

#[test]
fn a_running_chat_shows_the_messages_that_are_not_saved_yet() {
    let long = "a".repeat(MAX_INPUT_BYTES + 1);
    let history = parse_session_history(
        "s1",
        json!({
            "running": true,
            "messages": [{ "id": "user-dup", "role": "user", "content": "saved" }],
            "pending": [
                { "status": "unknown", "admission_id": "a0", "text": "cut off" },
                { "status": "started", "admission_id": "a9", "input_id": "dup", "text": "saved" },
                { "status": "started", "admission_id": "a1", "input_id": "i1", "text": "*now*" },
                { "status": "queued", "admission_id": "a2", "input_id": "", "text": long },
                { "status": "queued", "admission_id": "", "input_id": "", "text": "blank id" },
                { "status": "queued", "admission_id": "a3" },
                { "status": "queued", "text": "no id" }
            ]
        }),
    )
    .expect("valid history must parse");
    let shown: Vec<_> = history
        .messages
        .iter()
        .map(|message| (message.id.as_str(), message.content.len()))
        .collect();
    assert_eq!(
        shown,
        [
            ("user-dup", 5),
            ("user-i1", 5),
            ("user-a2", MAX_INPUT_BYTES)
        ]
    );
    let running = &history.messages[1];
    assert_eq!(running.content, "*now*");
    assert_eq!(running.role, MessageRole::User);
    assert!(running.blocks.is_empty(), "shown as it was typed");
    assert_eq!(running.status, MessageStatus::Complete);
    assert_eq!(history.message_count, 1, "only saved messages count");
}

#[test]
fn a_waiting_message_names_the_reply_that_it_will_get() {
    let history = parse_session_history(
        "s1",
        json!({
            "running": true,
            "messages": [],
            "pending": [
                { "status": "started", "admission_id": "a1", "input_id": "i1", "text": "now" },
                { "status": "queued", "admission_id": "a2", "input_id": "i2", "text": "next" },
                { "status": "queued", "admission_id": "", "input_id": "i3", "text": "no reply id" }
            ]
        }),
    )
    .expect("valid history must parse");
    let page = serde_json::to_value(&history.messages).expect("the page's view");
    let shown = |at: usize| (&page[at]["status"], page[at].get("admission_id"));
    assert_eq!(shown(0), (&json!("complete"), None));
    assert_eq!(shown(1), (&json!("queued"), Some(&json!("a2"))));
    assert_eq!(shown(2), (&json!("complete"), None));
}

fn make_note(
    kind: &str,
    seq: u64,
    admission_id: Option<&str>,
    payload: serde_json::Value,
) -> GatewayNotification {
    GatewayNotification {
        kind: kind.to_owned(),
        session_id: Some("s1".to_owned()),
        seq: Some(seq),
        replay_epoch: Some("ep".to_owned()),
        admission_id: admission_id.map(str::to_owned),
        payload,
    }
}

#[test]
fn streams_start_delta_and_complete_events() {
    let mut acc = StreamAccumulator::default();
    assert_eq!(
        acc.translate(&make_note("session.info", 1, None, json!({}))),
        None
    );

    assert!(matches!(
        acc.translate(&make_note("message.start", 2, Some("adm-1"), json!({}))),
        Some(StreamEvent::MessageStart { message_id, .. }) if message_id == "adm-1"
    ));

    assert!(matches!(
        acc.translate(&make_note(
            "message.delta",
            3,
            Some("adm-1"),
            json!({ "text": "Hi **world**" }),
        )),
        Some(StreamEvent::MessageDelta { blocks, .. }) if !blocks.is_empty()
    ));

    assert!(matches!(
        acc.translate(&make_note(
            "message.complete",
            4,
            Some("adm-1"),
            json!({ "status": "complete" }),
        )),
        Some(StreamEvent::MessageComplete {
            content,
            status: MessageStatus::Complete,
            ..
        }) if content == "Hi **world**"
    ));
}

#[test]
fn a_finished_reply_keeps_what_the_model_wrote_before_its_tool_calls() {
    let resent = "Chec\n\n[connection dropped mid tool-call; reconnecting...]\n\nChecking.";
    for (deltas, last_part, expected) in [
        (
            ["Checking.", "\n\nFound it.\n"],
            " Found it.",
            "Checking.\n\nFound it.\n",
        ),
        (["Checking.", "\n\nFou"], "Found it.", "Found it."),
        (
            ["Checking.", "\n\nFound it."],
            "   ",
            "Checking.\n\nFound it.",
        ),
        ([resent, "\n\nFound it."], "Found it.", "Found it."),
    ] {
        let mut acc = StreamAccumulator::default();
        for text in deltas {
            let _ = acc.translate(&make_note(
                "message.delta",
                1,
                Some("adm-1"),
                json!({ "text": text }),
            ));
        }
        let done = json!({ "status": "complete", "text": last_part });
        let Some(StreamEvent::MessageComplete {
            content, blocks, ..
        }) = acc.translate(&make_note("message.complete", 2, Some("adm-1"), done))
        else {
            panic!("a finished reply must be forwarded");
        };
        assert_eq!(content, expected);
        assert_eq!(blocks, render_markdown(expected).blocks);
    }
}

#[test]
fn a_reopened_chat_leaves_out_steps_that_only_called_tools() {
    let history = parse_session_history(
        "s1",
        json!({
            "message_count": 7,
            "messages": [
                { "role": "user", "content": "q" },
                { "role": "assistant", "content": "" },
                { "role": "assistant", "content": " \n" },
                { "role": "assistant", "content": "answer" },
                { "role": "user", "content": "" },
                { "role": "system", "content": "" },
                { "role": "error", "content": " " }
            ]
        }),
    )
    .expect("valid history must parse");
    let shown: Vec<_> = history
        .messages
        .iter()
        .map(|message| (message.id.as_str(), message.content.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("msg-0", "q"),
            ("msg-3", "answer"),
            ("msg-4", ""),
            ("msg-5", ""),
            ("msg-6", " "),
        ]
    );
    assert_eq!(history.message_count, 7);
}

#[test]
fn handles_interrupted_failed_and_bounded_stream_eviction() {
    let mut acc = StreamAccumulator::default();
    let interrupted = make_note(
        "message.complete",
        5,
        None,
        json!({ "content": "Stopped", "status": "interrupted" }),
    );
    assert!(matches!(
        acc.translate(&interrupted),
        Some(StreamEvent::MessageComplete {
            message_id,
            content,
            status: MessageStatus::Interrupted,
            ..
        }) if message_id == "assistant-5" && content == "Stopped"
    ));

    let failed = make_note(
        "message.complete",
        6,
        None,
        json!({ "turn_id": "turn-6", "text": "", "status": "failed", "error": "boom" }),
    );
    assert!(matches!(
        acc.translate(&failed),
        Some(StreamEvent::MessageComplete {
            message_id,
            status: MessageStatus::Failed,
            error: Some(err),
            ..
        }) if message_id == "turn-6" && err == "boom"
    ));

    for idx in 0..34 {
        let id = format!("bulk-start-{idx}");
        let _ = acc.translate(&make_note("message.start", idx, Some(&id), json!({})));
    }
    let overflow = make_note(
        "message.delta",
        99,
        Some("bulk-delta-overflow"),
        json!({ "text": "x" }),
    );
    assert!(acc.translate(&overflow).is_some());
}

#[test]
fn caps_emitted_delta_to_max_input_bytes() {
    let mut acc = StreamAccumulator::default();
    let giant = "a".repeat(MAX_INPUT_BYTES + 64);
    let capped = acc.translate(&make_note(
        "message.delta",
        100,
        Some("capped-msg"),
        json!({ "text": giant }),
    ));
    assert!(matches!(
        capped,
        Some(StreamEvent::MessageDelta { content, .. }) if content.len() == MAX_INPUT_BYTES
    ));
    let tail = acc.translate(&make_note(
        "message.delta",
        101,
        Some("capped-msg"),
        json!({ "text": "overflow-tail" }),
    ));
    assert!(matches!(
        tail,
        Some(StreamEvent::MessageDelta { content, .. }) if content.len() == MAX_INPUT_BYTES
    ));
}

#[test]
fn preserves_persistence_warning_and_correlates_shared_turn_completion() {
    let mut acc = StreamAccumulator::default();
    let start = acc.translate(&make_note(
        "message.start",
        10,
        None,
        json!({ "turn_id": "turn-shared-1" }),
    ));
    assert!(matches!(
        start,
        Some(StreamEvent::MessageStart { message_id, .. }) if message_id == "turn-shared-1"
    ));

    let delta = acc.translate(&make_note(
        "message.delta",
        11,
        None,
        json!({ "turn_id": "turn-shared-1", "text": "Unsaved **reply**" }),
    ));
    assert!(matches!(
        delta,
        Some(StreamEvent::MessageDelta { message_id, .. }) if message_id == "turn-shared-1"
    ));

    let complete = acc.translate(&make_note(
        "message.complete",
        12,
        None,
        json!({
            "text": "Unsaved **reply**",
            "status": "complete",
            "warning": "The reply was not saved: disk full",
            "reply_saved": false
        }),
    ));
    assert!(matches!(
        complete,
        Some(StreamEvent::MessageComplete {
            message_id,
            content,
            status: MessageStatus::Complete,
            warning: Some(warn),
            reply_saved: false,
            ..
        }) if message_id == "turn-shared-1"
            && content == "Unsaved **reply**"
            && warn.contains("disk full")
    ));
}

#[test]
fn falls_back_to_sequence_id_for_anonymous_delta() {
    let mut acc = StreamAccumulator::default();
    let anon_delta = acc.translate(&make_note(
        "message.delta",
        13,
        None,
        json!({ "text": "x" }),
    ));
    assert!(matches!(
        anon_delta,
        Some(StreamEvent::MessageDelta { message_id, .. }) if message_id == "assistant-13"
    ));
}

#[test]
fn skips_active_turn_tracking_when_session_id_is_missing() {
    let mut acc = StreamAccumulator::default();
    let mut start_note = make_note(
        "message.start",
        20,
        None,
        json!({ "turn_id": "turn-empty" }),
    );
    start_note.session_id = None;
    let start = acc.translate(&start_note);
    assert!(matches!(
        start,
        Some(StreamEvent::MessageStart {
            session_id,
            message_id,
            ..
        }) if session_id.is_empty() && message_id == "turn-empty"
    ));

    let mut complete_note = make_note(
        "message.complete",
        21,
        None,
        json!({ "text": "Done", "status": "complete" }),
    );
    complete_note.session_id = None;
    let complete = acc.translate(&complete_note);
    assert!(matches!(
        complete,
        Some(StreamEvent::MessageComplete {
            session_id,
            message_id,
            ..
        }) if session_id.is_empty() && message_id == "assistant-21"
    ));
}

fn tool_call(acc: &mut StreamAccumulator, note: &GatewayNotification) -> Option<serde_json::Value> {
    acc.translate(note)
        .map(|event| serde_json::to_value(event).expect("a stream event must serialise"))
}

#[test]
fn a_tool_call_names_its_reply_from_the_admission_or_the_active_turn() {
    let mut acc = StreamAccumulator::default();
    let payload = json!({ "tool_id": "t-1", "name": "read_file", "context": "/tmp/a" });
    let mut expected = json!({
        "kind": "tool_call",
        "session_id": "s1",
        "message_id": "adm-1",
        "tool_id": "t-1",
        "name": "read_file",
        "context": "/tmp/a",
        "state": "running",
        "result": ""
    });

    let admitted = make_note("tool.start", 1, Some("adm-1"), payload.clone());
    assert_eq!(tool_call(&mut acc, &admitted), Some(expected.clone()));
    let unnamed = make_note("tool.start", 2, None, payload);
    assert_eq!(tool_call(&mut acc, &unnamed), None, "no reply is known");

    let turn = json!({ "turn_id": "turn-1" });
    let _ = acc.translate(&make_note("message.start", 3, None, turn));
    expected["message_id"] = json!("turn-1");
    assert_eq!(tool_call(&mut acc, &unnamed), Some(expected));

    let _ = acc.translate(&make_note("message.complete", 4, None, json!({})));
    assert_eq!(tool_call(&mut acc, &unnamed), None, "the turn has ended");
}

#[test]
fn a_finished_tool_call_is_failed_only_when_it_reports_an_error() {
    let mut acc = StreamAccumulator::default();
    for (field, text, state) in [
        ("summary", "3 lines", "done"),
        ("summary", r#"{"errors":0}"#, "done"),
        ("summary", r#"{"error":"","output":"ok"}"#, "done"),
        ("summary", r#"{"content":"{\"error\":\"quoted\"}"}"#, "done"),
        ("summary", r#"a log with "error":"text" in it"#, "done"),
        ("summary", r#"{"error":"no such file"}"#, "failed"),
        (
            "summary",
            r#"{"available_files":[],"error":"no such file","success":false}"#,
            "failed",
        ),
        ("summary", "Error: the tool stopped", "failed"),
        ("error", "stopped before it finished", "failed"),
    ] {
        let payload = json!({ "tool_id": "t-1", "name": "read_file", field: text });
        let note = make_note("tool.complete", 1, Some("adm-1"), payload);
        let event = tool_call(&mut acc, &note).expect("a finished call must be forwarded");
        assert_eq!(event["state"], state, "{text}");
        assert_eq!(event["result"], text);
    }

    let bare = json!({ "tool_id": "t-1" });
    let note = make_note("tool.complete", 2, Some("adm-1"), bare);
    let event = tool_call(&mut acc, &note).expect("a finish without a result must be forwarded");
    assert_eq!(event["state"], "done");
    assert_eq!(event["result"], "");
}

#[test]
fn the_gateways_verdict_on_a_tool_call_outranks_its_text() {
    let mut acc = StreamAccumulator::default();
    for (is_error, text, state) in [
        (json!(true), "The disk is full", "failed"),
        (json!(true), r#"{"success":false}"#, "failed"),
        (
            json!(false),
            "Error: is the first word of this file",
            "done",
        ),
        (json!(null), "Error: the tool stopped", "failed"),
        (json!("true"), "3 lines", "done"),
    ] {
        let payload = json!({ "tool_id": "t-1", "summary": text, "is_error": is_error });
        let note = make_note("tool.complete", 1, Some("adm-1"), payload);
        let event = tool_call(&mut acc, &note).expect("a finished call must be forwarded");
        assert_eq!(event["state"], state, "{text}");
        assert_eq!(event["result"], text);
    }
}

#[test]
fn drops_a_tool_call_without_an_id_and_bounds_long_text() {
    let mut acc = StreamAccumulator::default();
    for payload in [json!({ "name": "todo" }), json!({ "tool_id": "" })] {
        let note = make_note("tool.start", 1, Some("adm-1"), payload);
        assert_eq!(tool_call(&mut acc, &note), None);
    }

    // Each character takes 3 bytes, so every limit falls inside one.
    let long = "\u{20ac}".repeat(2000);
    let payload = json!({ "tool_id": long, "name": long, "context": long, "summary": long });
    let note = make_note("tool.complete", 2, Some("adm-1"), payload);
    let event = tool_call(&mut acc, &note).expect("a long call must be forwarded");
    for (field, chars) in [
        ("tool_id", 42),
        ("name", 21),
        ("context", 266),
        ("result", 533),
    ] {
        assert_eq!(event[field], "\u{20ac}".repeat(chars), "{field}");
    }

    // The longest text the gateway sends arrives whole, even at 4 bytes a character.
    let context = "\u{1f600}".repeat(200);
    let summary = "\u{1f600}".repeat(400);
    let payload = json!({ "tool_id": "t-1", "context": context, "summary": summary });
    let note = make_note("tool.complete", 3, Some("adm-1"), payload);
    let event = tool_call(&mut acc, &note).expect("the longest call must be forwarded");
    assert_eq!(event["context"], context);
    assert_eq!(event["result"], summary);
}
