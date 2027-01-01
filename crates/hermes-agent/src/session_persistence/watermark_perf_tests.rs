// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Regression tests for prefix-watermark incremental session flushing,
//! external-writer invalidation, LRU eviction, and lifecycle invalidation.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::*;
use hermes_core::{FunctionCall, Message, ToolCall};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::Connection;
use serde_json::json;

pub(super) fn rich_message_with_all_json_variants() -> Message {
    let mut msg = Message::assistant_with_tool_calls(
        Some("Assistant payload covering nested tool metadata and reasoning fields.".into()),
        vec![ToolCall {
            id: "call_json_variants_0123456789".into(),
            function: FunctionCall {
                name: "inspect".into(),
                arguments: r#"{"path":"crates/hermes-agent/src/session_persistence.rs"}"#.into(),
            },
            extra_content: Some(json!({
                "null_field": null,
                "bool_true": true,
                "bool_false": false,
                "int_num": 42,
                "float_num": 3.5,
                "short_str": "abc",
                "med_str": "0123456789abcdef",
                "arr": [1, "two", null, [true, false]],
                "obj": {"nested": "value"}
            })),
        }],
    );
    msg.reasoning_content = Some("0123456789abcdef0123456789abcdef_tail".into());
    msg
}

fn attach_prefix_read_counter(store: &SessionPersistence) -> Arc<AtomicUsize> {
    let prefix_reads = Arc::new(AtomicUsize::new(0));
    let reads_ref = Arc::clone(&prefix_reads);
    let mut guard = store.lock_pool();
    let pooled = guard.as_mut().expect("pool initialized");
    pooled
        .conn
        .authorizer(Some(move |ctx: AuthContext<'_>| {
            if let AuthAction::Read {
                table_name: "messages",
                column_name: "reasoning_content",
            } = ctx.action
            {
                reads_ref.fetch_add(1, Ordering::SeqCst);
            }
            Authorization::Allow
        }))
        .unwrap();
    prefix_reads
}

fn clear_authorizer(store: &SessionPersistence) {
    let mut guard = store.lock_pool();
    if let Some(pooled) = guard.as_mut() {
        let _ = pooled
            .conn
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    }
}

fn assert_watermarks_cleared(store: &SessionPersistence, context: &str) {
    let guard = store.lock_pool();
    if let Some(pooled) = guard.as_ref() {
        assert!(
            pooled.watermarks.is_empty() && pooled.total_watermark_bytes == 0,
            "{context}: watermarks were not cleared"
        );
    }
}

fn seed_rich_history() -> Vec<Message> {
    vec![
        Message::system("system prompt"),
        Message::user("short"),
        Message::user(""),
        Message::assistant_with_tool_calls(
            None,
            vec![ToolCall {
                id: "call_no_extra".into(),
                function: FunctionCall {
                    name: "ping".into(),
                    arguments: "{}".into(),
                },
                extra_content: None,
            }],
        ),
        rich_message_with_all_json_variants(),
        Message::tool_result_with_name("call_json_variants_0123456789", "inspect", "ok"),
    ]
}

#[test]
fn watermark_fast_path_skips_historical_row_reads_on_match_and_append() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let mut history = seed_rich_history();
    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    let prefix_reads = attach_prefix_read_counter(&store);

    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    assert_eq!(prefix_reads.load(Ordering::SeqCst), 0);

    for turn in 0..10 {
        history.push(Message::user(format!("Turn {turn} prompt")));
        history.push(Message::assistant(format!(
            "Turn {turn} response exercising incremental watermark appends cleanly"
        )));
        store
            .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
            .unwrap();
    }
    assert_eq!(prefix_reads.load(Ordering::SeqCst), 0);
    assert_eq!(store.load_session("wm").unwrap(), history);
    clear_authorizer(&store);
}

#[test]
fn watermark_fast_path_falls_back_on_middle_edit_and_truncation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let mut history = seed_rich_history();
    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    let prefix_reads = attach_prefix_read_counter(&store);

    history[1].content = Some("shorX".into());
    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    assert!(prefix_reads.load(Ordering::SeqCst) > 0);
    assert_eq!(store.load_session("wm").unwrap(), history);

    prefix_reads.store(0, Ordering::SeqCst);
    history.push(Message::user("post-fallback append"));
    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    assert_eq!(prefix_reads.load(Ordering::SeqCst), 0);

    history.truncate(3);
    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    assert!(prefix_reads.load(Ordering::SeqCst) > 0);
    assert_eq!(store.load_session("wm").unwrap(), history);

    prefix_reads.store(0, Ordering::SeqCst);
    history.push(Message::assistant("after truncate"));
    store
        .persist_session("wm", &history, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();
    assert_eq!(prefix_reads.load(Ordering::SeqCst), 0);
    assert_eq!(store.load_session("wm").unwrap(), history);
    clear_authorizer(&store);
}

#[test]
fn cross_process_external_writer_invalidates_watermark_without_data_loss_or_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let writer_a = SessionPersistence::new(tmp.path());
    let writer_b = SessionPersistence::new(tmp.path());

    let mut history = vec![Message::user("turn 1"), Message::assistant("reply 1")];
    persist_simple(&writer_a, "shared", &history);
    persist_simple(&writer_a, "other", &[Message::user("untouched")]);

    // Stale watermark_data_version inside an otherwise current pool must clear all watermarks.
    writer_a
        .lock_pool()
        .as_mut()
        .unwrap()
        .watermark_data_version = Some(-1);
    persist_simple(&writer_a, "shared", &history);
    assert!(writer_a
        .lock_pool()
        .as_ref()
        .is_some_and(|p| !p.watermarks.contains_key("other")));

    let mut external_history = history.clone();
    external_history.push(Message::user("external turn"));
    persist_simple(&writer_b, "shared", &external_history);

    history.push(Message::user("turn 2 from a"));
    persist_simple(&writer_a, "shared", &history);
    assert_eq!(writer_a.load_session("shared").unwrap(), history);
    assert_eq!(writer_b.load_session("shared").unwrap(), history);

    let raw = Connection::open(writer_a.db_path()).unwrap();
    raw.execute(
        "UPDATE messages SET content = 'tampered-externally' WHERE session_id = 'shared' AND content = 'reply 1'",
        [],
    )
    .unwrap();
    drop(raw);

    history.push(Message::assistant("reply 2 from a"));
    persist_simple(&writer_a, "shared", &history);
    assert_eq!(writer_a.load_session("shared").unwrap(), history);
}

fn persist_simple(store: &SessionPersistence, sid: &str, msgs: &[Message]) {
    store
        .persist_session(sid, msgs, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
}

#[test]
fn watermark_cache_is_bounded_and_respects_lru_recency() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());

    for idx in 0..MAX_WATERMARK_SESSIONS {
        persist_simple(
            &store,
            &format!("sess-{idx:03}"),
            &[Message::user(format!("msg {idx}"))],
        );
    }
    // Refresh sess-000 via Unchanged and sess-001 via Append; sess-002 becomes oldest.
    persist_simple(&store, "sess-000", &[Message::user("msg 0")]);
    persist_simple(
        &store,
        "sess-001",
        &[Message::user("msg 1"), Message::assistant("reply 1")],
    );
    persist_simple(&store, "sess-new", &[Message::user("new")]);

    {
        let guard = store.lock_pool();
        let pooled = guard.as_ref().expect("pool populated");
        assert_eq!(pooled.watermarks.len(), MAX_WATERMARK_SESSIONS);
        assert!(
            pooled.watermarks.contains_key("sess-000")
                && pooled.watermarks.contains_key("sess-001")
        );
        assert!(!pooled.watermarks.contains_key("sess-002"));
    }

    let msgs = vec![Message::user("msg 2"), Message::assistant("follow up")];
    persist_simple(&store, "sess-002", &msgs);
    assert_eq!(store.load_session("sess-002").unwrap(), msgs);
}

#[test]
fn rewind_and_restore_invalidate_cached_watermarks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let turns = vec![
        Message::user("turn 1"),
        Message::assistant("reply 1"),
        Message::user("turn 2"),
        Message::assistant("reply 2"),
    ];
    store
        .persist_session("life", &turns, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    let rewound = store.rewind_active_user_turns("life", 1).unwrap().unwrap();
    assert_watermarks_cleared(&store, "after rewind");
    assert_eq!(store.load_session("life").unwrap().len(), 2);

    let branch = vec![
        Message::user("turn 1"),
        Message::assistant("reply 1"),
        Message::user("replacement turn 2"),
    ];
    store
        .persist_session("life", &branch, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    assert_eq!(store.load_session("life").unwrap(), branch);

    assert_eq!(
        store
            .restore_rewound_since("life", rewound.target_message_id)
            .unwrap(),
        2
    );
    assert_watermarks_cleared(&store, "after restore");
    store
        .persist_session("life", &branch, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    assert_eq!(store.load_session("life").unwrap(), branch);
}

fn import_one_session(store: &SessionPersistence, id: &str) {
    let imported = [(
        Message::user("imported turn"),
        "2026-01-01T00:00:00Z".to_string(),
    )];
    store
        .import_sessions(|imp| {
            imp.add_session(&ImportedSession {
                id,
                model: Some("gpt-5"),
                platform: Some("cli"),
                title: None,
                system_prompt: None,
                model_config: None,
                parent_session_id: None,
                created_at: "2026-01-01T00:00:00Z",
                updated_at: "2026-01-01T00:00:00Z",
                ended_at: None,
                end_reason: None,
                messages: &imported,
            })
        })
        .unwrap();
}

#[test]
fn delete_vacuum_and_import_clear_cached_watermarks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    persist_simple(&store, "life", &[Message::user("a")]);
    assert!(store.delete_session("life").unwrap());
    assert_watermarks_cleared(&store, "after delete_session");

    let recreated = vec![Message::user("fresh session")];
    persist_simple(&store, "life", &recreated);
    assert_eq!(store.load_session("life").unwrap(), recreated);

    persist_simple(&store, "empty-life", &[]);
    assert!(store.delete_session_if_empty("empty-life").unwrap());
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| !p.watermarks.contains_key("empty-life")));
    store.vacuum().unwrap();
    assert_watermarks_cleared(&store, "after vacuum");

    persist_simple(&store, "pre-imp", &[Message::user("x")]);
    import_one_session(&store, "imp-1");
    assert!(store.lock_pool().is_none(), "import_sessions releases pool");
    assert_eq!(store.load_session("imp-1").unwrap().len(), 1);
    import_one_session(&store, "imp-2");
    let moved = tmp.path().join("published.db");
    std::fs::rename(store.db_path(), &moved).unwrap();
    assert!(moved.is_file());
}
