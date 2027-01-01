// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Exact boundary, file-identity invalidation and error-propagation tests for
//! pooled SQLite connections and prefix watermarks.

use super::watermark_perf_tests::rich_message_with_all_json_variants;
use super::*;
use hermes_core::{FunctionCall, Message, ToolCall};
use rusqlite::Connection;
use serde_json::json;

fn altered_file_identity(id: FileIdentity) -> FileIdentity {
    #[cfg(unix)]
    {
        FileIdentity {
            dev: id.dev,
            ino: id.ino.wrapping_add(1),
        }
    }
    #[cfg(windows)]
    {
        FileIdentity {
            creation_time: id.creation_time.wrapping_add(1),
            attributes: id.attributes,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        id
    }
}

#[test]
fn byte_estimators_reflect_json_and_every_message_field() {
    assert_eq!(json_approx_bytes(&json!(null)), 16);
    assert_eq!(json_approx_bytes(&json!(true)), 16);
    assert_eq!(json_approx_bytes(&json!(42)), 16);
    assert_eq!(json_approx_bytes(&json!("abcd")), 28);
    assert_eq!(json_approx_bytes(&json!(["ab", 1])), 24 + 26 + 16);
    assert_eq!(json_approx_bytes(&json!({"k": "xy"})), 32 + 1 + 24 + 26);

    let base = Message::user("");
    let base_bytes = PersistedMessage::message_approx_bytes(&base);
    assert_eq!(base_bytes, std::mem::size_of::<PersistedMessage>());

    let mut with_content = base.clone();
    with_content.content = Some("12345".into());
    assert_eq!(
        PersistedMessage::message_approx_bytes(&with_content),
        base_bytes + 5
    );

    let mut with_id = base.clone();
    with_id.tool_call_id = Some("call_1".into());
    assert_eq!(
        PersistedMessage::message_approx_bytes(&with_id),
        base_bytes + 6
    );

    let mut with_name = base.clone();
    with_name.name = Some("tool".into());
    assert_eq!(
        PersistedMessage::message_approx_bytes(&with_name),
        base_bytes + 4
    );

    let mut with_reasoning = base.clone();
    with_reasoning.reasoning_content = Some("think".into());
    assert_eq!(
        PersistedMessage::message_approx_bytes(&with_reasoning),
        base_bytes + 5
    );

    let mut with_call = base;
    with_call.tool_calls = Some(vec![ToolCall {
        id: "id1".into(),
        function: FunctionCall {
            name: "func".into(),
            arguments: "{a:1}".into(),
        },
        extra_content: Some(json!("ok")),
    }]);
    assert_eq!(
        PersistedMessage::message_approx_bytes(&with_call),
        base_bytes + std::mem::size_of::<ToolCall>() + 3 + 4 + 5 + 26
    );
}

#[test]
fn exact_prefix_watermark_detects_field_changes_and_exact_budget_boundary() {
    let base = rich_message_with_all_json_variants();
    let cached = PersistedMessage::from_message(&base);
    assert!(cached.matches(&base));

    let mut left = Message::user("ab");
    left.name = Some("c".into());
    let mut right = Message::user("a");
    right.name = Some("bc".into());
    assert!(!PersistedMessage::from_message(&left).matches(&right));

    let mut diff_role = base.clone();
    diff_role.role = MessageRole::User;
    let mut diff_reasoning = base.clone();
    diff_reasoning.reasoning_content = Some("changed".into());
    let mut diff_extra = base.clone();
    diff_extra.tool_calls.as_mut().unwrap()[0].extra_content = Some(json!({"int_num": 43}));
    for variant in [diff_role, diff_reasoning, diff_extra] {
        assert!(!cached.matches(&variant));
    }

    let exact = PersistedMessage::message_approx_bytes(&base);
    assert!(PrefixWatermark::from_messages(std::slice::from_ref(&base), 1, exact).is_some());
    assert!(PrefixWatermark::from_messages(&[base], 1, exact - 1).is_none());
}

#[test]
fn defense_in_depth_checks_count_and_max_id_independently() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let history = vec![
        Message::user("turn 1"),
        Message::assistant("reply 1"),
        Message::user("turn 2"),
    ];
    store
        .persist_session("guard", &history, None, None, None, None)
        .unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    let real_max_id: i64 = conn
        .query_row(
            "SELECT MAX(id) FROM messages WHERE session_id = 'guard' AND active = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();

    // Wrong max_id with matching prefix_len == db_count must fall back to Replace.
    let wrong_max_id =
        PrefixWatermark::from_messages(&history, real_max_id + 99, MAX_WATERMARK_BYTES)
            .expect("fits");
    assert!(matches!(
        SessionPersistence::flush_messages_to_session_db_cached(
            &conn,
            "guard",
            &history,
            Some(&wrong_max_id)
        )
        .unwrap(),
        WatermarkUpdate::Replace(Some(_))
    ));

    // Wrong prefix_len with matching max_id == db_max_id must also fall back to Replace.
    let wrong_count =
        PrefixWatermark::from_messages(&history[..2], real_max_id, MAX_WATERMARK_BYTES)
            .expect("fits");
    assert!(matches!(
        SessionPersistence::flush_messages_to_session_db_cached(
            &conn,
            "guard",
            &history,
            Some(&wrong_count)
        )
        .unwrap(),
        WatermarkUpdate::Replace(Some(_))
    ));
}

#[test]
fn try_append_enforces_exact_max_watermark_bytes_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let seed = [Message::user("seed")];
    store
        .persist_session("exact-fit", &seed, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    let added_msg = Message::assistant("fit");
    let added_bytes = PersistedMessage::message_approx_bytes(&added_msg);
    store
        .lock_pool()
        .as_mut()
        .unwrap()
        .watermarks
        .get_mut("exact-fit")
        .unwrap()
        .approx_bytes = MAX_WATERMARK_BYTES - added_bytes;
    let grown = [Message::user("seed"), added_msg];
    store
        .persist_session("exact-fit", &grown, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| p.watermarks.contains_key("exact-fit")));

    // 1 byte over MAX_WATERMARK_BYTES drops the cached prefix without failing persistence.
    let extra = Message::user("over");
    let extra_bytes = PersistedMessage::message_approx_bytes(&extra);
    store
        .lock_pool()
        .as_mut()
        .unwrap()
        .watermarks
        .get_mut("exact-fit")
        .unwrap()
        .approx_bytes = MAX_WATERMARK_BYTES - extra_bytes + 1;
    let over = [Message::user("seed"), Message::assistant("fit"), extra];
    store
        .persist_session("exact-fit", &over, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| !p.watermarks.contains_key("exact-fit")));
}

#[test]
fn pooled_db_auxiliary_paths_clear_watermarks_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    assert!((1..=2).contains(&store.fts_index_count().unwrap()));
    assert!((1..=2).contains(&store.optimize_fts().unwrap()));

    store
        .persist_session(
            "rec",
            &[Message::user("hello")],
            Some("gpt-5"),
            None,
            None,
            None,
        )
        .unwrap();
    assert!(store
        .update_session_lineage("rec", None, Some("done"), None, None)
        .unwrap());
    store
        .recover_local_prompt(
            "rec",
            vec![Message::user("hello")],
            "recovered".into(),
            Some("gpt-5"),
        )
        .unwrap();
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| p.watermarks.is_empty()));
    assert_eq!(store.load_session("rec").unwrap().len(), 2);

    // Dropping FTS tables on the pooled handle exercises the 0-index count/optimize return value.
    store
        .lock_pool()
        .as_mut()
        .unwrap()
        .conn
        .execute_batch(
            "DROP TABLE IF EXISTS messages_fts; DROP TABLE IF EXISTS messages_fts_trigram;",
        )
        .unwrap();
    assert_eq!(store.fts_index_count().unwrap(), 0);
    assert_eq!(store.optimize_fts().unwrap(), 0);
}

#[test]
fn pooled_db_file_identity_invalidation_and_corrupt_db() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();
    let before_id = store.lock_pool().as_ref().unwrap().file_id;
    assert!(store.with_existing_conn("read", |_| Ok(true)).unwrap());
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| p.schema_data_version.is_some() && p.file_id == before_id));

    if let Some(id) = before_id {
        store.lock_pool().as_mut().unwrap().file_id = Some(altered_file_identity(id));
        assert!(!store.is_pooled_schema_current(store.lock_pool().as_ref()));
        assert!(store.with_existing_conn("reopen", |_| Ok(true)).unwrap());
        assert!(store
            .lock_pool()
            .as_ref()
            .is_some_and(|p| p.schema_data_version.is_none() && p.file_id == before_id));
    }

    #[cfg(unix)]
    {
        store.ensure_db().unwrap();
        std::fs::remove_file(store.db_path()).unwrap();
        assert!(!store.is_pooled_schema_current(store.lock_pool().as_ref()));
    }

    store.evict_pooled_connection();
    std::fs::write(store.db_path(), b"not a sqlite database").unwrap();
    assert!(store.with_ensured_db_no_repair(|_| Ok(())).is_err());
}

#[test]
fn evict_watermarks_to_budget_enforces_exact_byte_and_keep_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();
    let mut guard = store.lock_pool();
    let pooled = guard.as_mut().unwrap();
    let mk = |bytes: usize, last_used: u64| PrefixWatermark {
        messages: vec![PersistedMessage::from_message(&Message::user("m"))],
        approx_bytes: bytes,
        max_id: 1,
        last_used,
    };

    pooled
        .watermarks
        .insert("a".into(), mk(MAX_WATERMARK_BYTES / 2, 1));
    pooled.watermarks.insert(
        "b".into(),
        mk(MAX_WATERMARK_BYTES - MAX_WATERMARK_BYTES / 2, 2),
    );
    pooled.total_watermark_bytes = MAX_WATERMARK_BYTES;
    pooled.evict_watermarks_to_budget("b");
    assert_eq!(pooled.watermarks.len(), 2);

    pooled.total_watermark_bytes = MAX_WATERMARK_BYTES + 1;
    pooled.evict_watermarks_to_budget("a");
    assert!(pooled.watermarks.contains_key("a") && !pooled.watermarks.contains_key("b"));

    pooled.total_watermark_bytes = MAX_WATERMARK_BYTES + 1;
    pooled.evict_watermarks_to_budget("other");
    assert_eq!(pooled.watermarks.len(), 1);
}

#[test]
fn upsert_and_recover_propagate_write_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let seed = vec![Message::user("hello")];
    store
        .persist_session("rec-err", &seed, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();

    let conn = Connection::open(store.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER block_upsert BEFORE INSERT ON sessions
         BEGIN SELECT RAISE(ABORT, 'upsert blocked'); END;",
    )
    .unwrap();
    let err = store
        .persist_session("blocked-id", &seed, None, None, None, None)
        .unwrap_err();
    assert!(err.to_string().contains("upsert blocked") && store.lock_pool().is_none());

    conn.execute_batch(
        "DROP TRIGGER block_upsert;
         CREATE TRIGGER block_sess_upd BEFORE UPDATE ON sessions
         BEGIN SELECT RAISE(ABORT, 'session upd blocked'); END;",
    )
    .unwrap();
    let err = store
        .recover_local_prompt("rec-err", seed, "more".into(), Some("gpt-5"))
        .unwrap_err();
    assert!(err.to_string().contains("session upd blocked"));
    conn.execute_batch("DROP TRIGGER block_sess_upd").unwrap();
}

#[test]
fn fast_path_append_and_desktop_result_propagate_write_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let seed = vec![Message::user("hello")];
    store
        .persist_session("rec-err", &seed, Some("gpt-5"), Some("desktop"), None, None)
        .unwrap();

    // Create trigger on the pooled connection so data_version stays unchanged and fast-path append runs.
    store
        .lock_pool()
        .as_mut()
        .unwrap()
        .conn
        .execute_batch(
            "CREATE TRIGGER block_msg_ins BEFORE INSERT ON messages
             BEGIN SELECT RAISE(ABORT, 'msg insert blocked'); END;",
        )
        .unwrap();
    let err = store
        .persist_session(
            "rec-err",
            &[Message::user("hello"), Message::assistant("next")],
            Some("gpt-5"),
            Some("desktop"),
            None,
            None,
        )
        .unwrap_err();
    assert!(err.to_string().contains("msg insert blocked"));

    let conn = Connection::open(store.db_path()).unwrap();
    conn.execute_batch(
        "DROP TRIGGER block_msg_ins;
         CREATE TRIGGER block_model_cfg BEFORE UPDATE OF model_config ON sessions
         BEGIN SELECT RAISE(ABORT, 'prompt settings blocked'); END;",
    )
    .unwrap();
    let result = AgentResult {
        messages: vec![Message::system("sys"), Message::user("hi")],
        ..AgentResult::default()
    };
    let err = store
        .persist_desktop_result("desk-err", &result, "gpt-5".into())
        .unwrap_err();
    assert!(err.to_string().contains("prompt settings blocked"));
    conn.execute_batch("DROP TRIGGER block_model_cfg").unwrap();
}

#[test]
fn prompt_edit_preserves_retained_ids_and_refreshes_watermark_max_id() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let mut msgs = vec![
        Message::system("old prompt"),
        Message::user("keep user"),
        Message::assistant("keep reply"),
    ];
    store
        .persist_session("pe", &msgs, None, None, None, None)
        .unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    let max_id = || -> i64 {
        conn.query_row(
            "SELECT MAX(id) FROM messages WHERE session_id = 'pe' AND active = 1",
            [],
            |row| row.get(0),
        )
        .unwrap()
    };
    let before = max_id();
    msgs[0] = Message::system("new prompt");
    store
        .persist_session("pe", &msgs, None, None, None, None)
        .unwrap();
    assert_eq!(max_id(), before);
    assert_eq!(
        store.lock_pool().as_ref().unwrap().watermarks["pe"].max_id,
        before
    );
}
