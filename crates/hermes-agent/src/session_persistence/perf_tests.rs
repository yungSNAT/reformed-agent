// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Regression tests for secondary SQLite indexes, WAL durability settings, and
//! pooled connection lifecycle handling.

use super::*;
use hermes_core::{Message, MessageRole, UsageStats};
use rusqlite::{params, Connection};

const LEGACY_SCHEMA_SQL: &str = "CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    model TEXT,
    platform TEXT DEFAULT 'cli',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    title TEXT,
    message_count INTEGER DEFAULT 0,
    system_prompt TEXT,
    parent_session_id TEXT,
    model_config TEXT,
    end_reason TEXT,
    ended_at TEXT,
    rewind_count INTEGER NOT NULL DEFAULT 0,
    spent_usd REAL NOT NULL DEFAULT 0,
    budget_pending INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT,
    tool_call_id TEXT,
    name TEXT,
    tool_calls TEXT,
    reasoning_content TEXT,
    created_at TEXT NOT NULL,
    active INTEGER NOT NULL DEFAULT 1,
    FOREIGN KEY (session_id) REFERENCES sessions(id)
);
CREATE TABLE state_meta (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE request_usage (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    provider TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL DEFAULT '',
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens INTEGER NOT NULL DEFAULT 0,
    cache_write_tokens INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_messages_session ON messages(session_id);
CREATE INDEX idx_request_usage_session ON request_usage(session_id, id);
CREATE INDEX idx_messages_session_active ON messages(session_id, active, id);
INSERT INTO sessions (id, model, platform, created_at, updated_at, message_count)
    VALUES ('legacy-1', 'gpt-5', 'cli', '2026-01-01T00:00:00Z', '2026-01-01T00:01:00Z', 1);
INSERT INTO messages (session_id, role, content, created_at, active)
    VALUES ('legacy-1', 'user', 'legacy index upgrade needle', '2026-01-01T00:00:00Z', 1);";

fn query_plan(conn: &Connection, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let plan_sql = format!("EXPLAIN QUERY PLAN {sql}");
    let mut stmt = conn.prepare(&plan_sql).unwrap();
    stmt.query_map(args, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

fn plan_contains(plan: &[String], needle: &str) -> bool {
    plan.iter().any(|step| step.contains(needle))
}

fn seed_index_plan_sessions(conn: &Connection) {
    for i in 0..40 {
        let ts = format!("2026-05-01T10:{:02}:00Z", i % 60);
        let parent = (i > 0 && i % 5 == 0).then(|| format!("s-{:03}", i - 1));
        let end_reason = (i % 5 == 4).then_some("compression");
        conn.execute(
            "INSERT INTO sessions (id, model, platform, created_at, updated_at, parent_session_id, end_reason)
             VALUES (?1, 'gpt-5', 'desktop', ?2, ?2, ?3, ?4)",
            params![format!("s-{i:03}"), ts, parent, end_reason],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, created_at, active)
             VALUES (?1, 'user', 'hello', ?2, 1)",
            params![format!("s-{i:03}"), ts],
        )
        .unwrap();
    }
}

fn pooled_sync_mode(store: &SessionPersistence) -> i64 {
    let guard = store.lock_pool();
    guard
        .as_ref()
        .expect("pool initialized")
        .conn
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn legacy_db_without_secondary_indexes_upgrades_cleanly_in_one_transaction() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("sessions.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(LEGACY_SCHEMA_SQL).unwrap();
    assert!(!SessionPersistence::base_schema_ready(&conn).unwrap());
    drop(conn);

    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();

    let conn = Connection::open(&db_path).unwrap();
    assert!(SessionPersistence::base_schema_ready(&conn).unwrap());
    for idx in [
        "idx_messages_session_active_role",
        "idx_sessions_created_id",
        "idx_sessions_parent",
        "idx_sessions_updated",
        "idx_sessions_interactive_updated",
    ] {
        let present: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                [idx],
                |row| row.get(0),
            )
            .unwrap();
        assert!(present, "missing upgraded index {idx}");
    }

    let loaded = store.load_session("legacy-1").unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].role, MessageRole::User);
    assert_eq!(
        loaded[0].content.as_deref(),
        Some("legacy index upgrade needle")
    );
    let fts_hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH 'needle'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(fts_hits, 1);
}

#[test]
fn explain_query_plan_uses_list_and_interactive_indexes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    seed_index_plan_sessions(&conn);

    let list_sql = format!(
        "SELECT p.id, p.title, p.platform, p.created_at, p.updated_at, p.message_count,
                (SELECT substr(ltrim(m.content, ' ' || char(9, 10, 13)), 1, ?3)
                 FROM messages m
                 WHERE m.session_id = p.id AND m.role = 'user' AND m.active = 1
                 ORDER BY m.id LIMIT 1)
         FROM (SELECT * FROM sessions WHERE COALESCE(platform, '') <> 'tool'
                 AND COALESCE(end_reason, '') <> 'compression'
                 AND NOT {CHAT_PLATFORM_ROW}
               ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2) p
         ORDER BY p.created_at DESC, p.id DESC"
    );
    let list_plan = query_plan(&conn, &list_sql, &[&21i64, &0i64, &120i64]);
    assert!(
        plan_contains(&list_plan, "idx_sessions_created_id"),
        "{list_plan:?}"
    );
    assert!(
        plan_contains(&list_plan, "idx_messages_session_active_role"),
        "{list_plan:?}"
    );
    assert!(!plan_contains(&list_plan, "TEMP B-TREE"), "{list_plan:?}");

    let recent_interactive_sql = format!(
        "SELECT s.id, s.updated_at FROM sessions s
         WHERE s.platform IN ('cli', 'tui', 'desktop')
           AND COALESCE(s.end_reason, '') <> 'compression'
           AND NOT {CHAT_PLATFORM_ROW}
           AND EXISTS (SELECT 1 FROM messages m WHERE m.session_id = s.id
                       AND m.role = 'user' AND m.active = 1)"
    );
    let interactive_plan = query_plan(&conn, &recent_interactive_sql, &[]);
    assert!(
        plan_contains(&interactive_plan, "idx_sessions_interactive_updated"),
        "{interactive_plan:?}"
    );
    assert!(
        plan_contains(
            &interactive_plan,
            "COVERING INDEX idx_messages_session_active_role"
        ),
        "{interactive_plan:?}"
    );
}

#[test]
fn explain_query_plan_uses_parent_and_recent_indexes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    seed_index_plan_sessions(&conn);

    let tip_sql = "SELECT c.id, c.model_config, c.platform
         FROM sessions c JOIN sessions p ON p.id = c.parent_session_id
         WHERE c.parent_session_id = ?1 AND p.end_reason = 'compression'";
    assert!(plan_contains(
        &query_plan(&conn, tip_sql, &[&"s-004"]),
        "idx_sessions_parent"
    ));

    let prune_sql = "UPDATE sessions SET parent_session_id = NULL WHERE parent_session_id = ?1";
    assert!(plan_contains(
        &query_plan(&conn, prune_sql, &[&"s-004"]),
        "idx_sessions_parent"
    ));

    let delete_empty_sql = "DELETE FROM sessions
         WHERE id = ?1 AND NULLIF(TRIM(title), '') IS NULL
           AND NOT EXISTS (SELECT 1 FROM messages WHERE messages.session_id = sessions.id)
           AND NOT EXISTS (SELECT 1 FROM sessions child WHERE child.parent_session_id = sessions.id)";
    assert!(plan_contains(
        &query_plan(&conn, delete_empty_sql, &[&"s-004"]),
        "COVERING INDEX idx_sessions_parent"
    ));

    let recent_search_plan = query_plan(
        &conn,
        "SELECT s.id, s.updated_at FROM sessions s
         LEFT JOIN sessions p ON p.id = s.parent_session_id
         WHERE COALESCE(s.platform, '') NOT IN ('tool', 'internal')
         ORDER BY s.updated_at DESC LIMIT ?1",
        &[&128i64],
    );
    assert!(plan_contains(&recent_search_plan, "idx_sessions_updated"));
    assert!(!plan_contains(&recent_search_plan, "TEMP B-TREE"));
}

#[test]
fn wal_and_delete_modes_keep_full_synchronous_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();
    assert_eq!(pooled_sync_mode(&store), 2);

    let ext = Connection::open(store.db_path()).unwrap();
    let mode: String = ext
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    drop(ext);

    let usage = UsageStats {
        prompt_tokens: 100,
        completion_tokens: 50,
        total_tokens: 150,
        estimated_cost: None,
        cache_read_tokens: 20,
        cache_write_tokens: 10,
    };
    for _ in 0..5 {
        store
            .record_request_usage("wal-sess", "anthropic", "model", &usage)
            .unwrap();
    }
    assert_eq!(pooled_sync_mode(&store), 2);

    store
        .persist_session("wal-old", &[Message::user("old")], None, None, None, None)
        .unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    conn.execute(
        "UPDATE sessions SET updated_at = '2000-01-01T00:00:00Z' WHERE id = 'wal-old'",
        [],
    )
    .unwrap();
    drop(conn);
    assert_eq!(store.prune_sessions(30).unwrap(), 1);
    assert!(
        store.lock_pool().is_none(),
        "prune_sessions must evict pooled handle after deletions"
    );
    assert_eq!(
        store
            .summarize_session_usage("wal-sess")
            .unwrap()
            .request_count,
        5
    );
}

#[test]
fn wal_pruning_keeps_full_synchronous_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store.ensure_db().unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    conn.execute(
        "INSERT INTO sessions (id, created_at, updated_at) VALUES ('old', ?1, ?1)",
        ["2000-01-01T00:00:00Z"],
    )
    .unwrap();
    drop(conn);

    let mut sync = None;
    let removed = store
        .prune_sessions_in_batches(30, 1, |_, writer| {
            sync = Some(
                writer
                    .query_row("PRAGMA synchronous", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
            );
        })
        .unwrap();
    assert_eq!((removed, sync), (1, Some(2)));
    assert!(store.lock_pool().is_none());
}

#[test]
fn pooled_connection_recovers_from_poison_and_recreation() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("sessions.db");
    let store = SessionPersistence::new(tmp.path());
    store
        .persist_session("s1", &[Message::user("hello")], None, None, None, None)
        .unwrap();
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| p.watermarks.contains_key("s1")));

    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = store.pool.lock().unwrap();
        panic!("simulated panic holding pool mutex");
    }));
    assert!(store.pool.is_poisoned());
    // Recovery must clear poison and drop the potentially dirty pre-panic handle/watermarks.
    assert!(store.lock_pool().is_none());
    assert!(!store.pool.is_poisoned());
    assert_eq!(store.load_session("s1").unwrap().len(), 1);
    assert!(store.has_session("s1").unwrap());
    assert!(store.lock_pool().is_some());

    store.evict_pooled_connection();
    assert!(store.lock_pool().is_none());
    std::fs::remove_file(&db_path).unwrap();
    store
        .persist_session(
            "recreated",
            &[Message::user("fresh")],
            None,
            None,
            None,
            None,
        )
        .unwrap();
    assert_eq!(store.load_session("recreated").unwrap().len(), 1);
}

#[test]
fn pooled_connection_evicts_corrupt_db_and_releases_tempdir_on_drop() {
    let bad_dir = tempfile::tempdir().unwrap();
    let bad_store = SessionPersistence::new(bad_dir.path());
    bad_store
        .persist_session("ok", &[Message::user("ok")], None, None, None, None)
        .unwrap();
    assert!(bad_store.get_session_model("ok").unwrap().is_some());
    std::fs::write(bad_store.db_path(), b"not a sqlite database file").unwrap();
    assert!(bad_store.get_session_model("ok").is_err());
    assert!(bad_store.lock_pool().is_none());

    let wal_tmp = tempfile::tempdir().unwrap();
    {
        let wal_store = SessionPersistence::new(wal_tmp.path());
        wal_store.ensure_db().unwrap();
        let conn = Connection::open(wal_store.db_path()).unwrap();
        conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        })
        .unwrap();
        drop(conn);
        wal_store
            .persist_session("wal-drop", &[Message::user("bye")], None, None, None, None)
            .unwrap();
    }
    wal_tmp
        .close()
        .expect("TempDir cleanup must succeed with zero leaked SQLite handles");
}

#[test]
fn uncommitted_transaction_and_panic_evict_pooled_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    store
        .persist_session("s1", &[Message::user("hello")], None, None, None, None)
        .unwrap();

    store
        .with_ensured_db(|pooled| {
            pooled
                .conn
                .execute_batch(
                    "BEGIN IMMEDIATE; INSERT INTO state_meta (key, value) VALUES ('rogue', '1');",
                )
                .unwrap();
            assert!(!pooled.conn.is_autocommit());
            Ok(())
        })
        .unwrap();
    assert!(store.lock_pool().is_none());
    assert_eq!(store.get_meta("rogue").unwrap(), None);

    for _ in 0..2 {
        store
            .with_existing_conn("open", |conn| {
                conn.execute_batch(
                    "BEGIN IMMEDIATE; INSERT INTO state_meta (key, value) VALUES ('rogue2', '2');",
                )
                .unwrap();
                Ok(())
            })
            .unwrap();
        assert!(store.lock_pool().is_none());
    }
    assert_eq!(store.get_meta("rogue2").unwrap(), None);

    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _: Result<(), AgentError> = store.with_ensured_db(|pooled| {
            pooled
                .conn
                .execute_batch(
                    "BEGIN IMMEDIATE; INSERT INTO state_meta (key, value) VALUES ('panicked', '3');",
                )
                .unwrap();
            panic!("simulated panic during transaction");
        });
    }));
    assert!(store.lock_pool().is_none());
    assert_eq!(store.get_meta("panicked").unwrap(), None);
    assert_eq!(store.load_session("s1").unwrap().len(), 1);
}

#[test]
fn failed_transaction_evicts_pool_and_clears_watermarks() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(tmp.path());
    let initial = vec![Message::user("turn 1"), Message::assistant("reply 1")];
    store
        .persist_session("tx-fail", &initial, Some("gpt-5"), Some("cli"), None, None)
        .unwrap();
    assert!(store
        .lock_pool()
        .as_ref()
        .is_some_and(|p| p.watermarks.contains_key("tx-fail")));

    let next = vec![
        Message::user("turn 1"),
        Message::assistant("reply 1"),
        Message::user("should rollback"),
    ];
    let err = store
        .persist_session_with_capture(
            "tx-fail",
            &[],
            &next,
            Some("gpt-5"),
            Some("cli"),
            None,
            |_, _| Err(AgentError::Io("capture hook failed".into())),
        )
        .unwrap_err();
    assert!(err.to_string().contains("capture hook failed"));
    assert!(store.lock_pool().is_none());
    assert_eq!(store.load_session("tx-fail").unwrap(), initial);

    let replacement = vec![Message::user("turn 1"), Message::assistant("new reply")];
    store
        .persist_session(
            "tx-fail",
            &replacement,
            Some("gpt-5"),
            Some("cli"),
            None,
            None,
        )
        .unwrap();
    assert_eq!(store.load_session("tx-fail").unwrap(), replacement);
}
