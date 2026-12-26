// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::SessionPersistence;
use hermes_core::Message;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn store_with(word: &str) -> (tempfile::TempDir, SessionPersistence) {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("kept", &[Message::user(word)], None, None, None, None)
        .unwrap();
    (home, store)
}

fn hits(store: &SessionPersistence, word: &str) -> i64 {
    rusqlite::Connection::open(&store.db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?1",
            [word],
            |row| row.get(0),
        )
        .unwrap()
}

/// Runs `call` whilst another connection holds the store's exclusive lock for 11 s: longer
/// than 2 of the 5 s waits rusqlite gives a connection by default, as a save makes 2
/// statements wait before it fails.
fn during_another_write<T>(store: &SessionPersistence, call: impl FnOnce() -> T) -> T {
    let writer = rusqlite::Connection::open(&store.db_path).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(11));
        writer.execute_batch("COMMIT").unwrap();
    });
    let result = call();
    release.join().unwrap();
    result
}

/// Another process's commit or index rebuild holds the lock; a save waits for it.
#[test]
fn a_save_waits_for_another_write_instead_of_failing() {
    let (_home, store) = store_with("alpha");
    during_another_write(&store, || {
        store.persist_session("later", &[Message::user("bravo")], None, None, None, None)
    })
    .expect("a save during another write fails at once");
    assert_eq!(hits(&store, "bravo"), 1);
}

/// A store whose index was dropped, or never made because FTS5 was missing, indexes the
/// messages it already holds when an open creates the index.
#[test]
fn messages_saved_before_the_index_existed_are_indexed_when_it_is_made() {
    let (_home, store) = store_with("charlie");
    rusqlite::Connection::open(&store.db_path)
        .unwrap()
        .execute_batch(
            "DROP TRIGGER messages_ai; DROP TRIGGER messages_ad; DROP TRIGGER messages_au;
             DROP TABLE messages_fts;",
        )
        .unwrap();
    store.ensure_db().unwrap();
    assert_eq!(hits(&store, "charlie"), 1);
}

/// A rebuild that keeps failing is tried once a process, not on every open, and the insert
/// trigger is not restored without it.
#[test]
fn a_failed_insert_trigger_repair_is_not_retried_on_every_open() {
    let (_home, store) = store_with("delta");
    let conn = rusqlite::Connection::open(&store.db_path).unwrap();
    conn.execute_batch("DROP TRIGGER messages_ai").unwrap();
    let mut failing = rusqlite::Connection::open(&store.db_path).unwrap();
    failing.commit_hook(Some(|| true)).unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&failing, &store.db_path).is_err());
    drop(failing);

    // Nor does an open wait for another connection's write.
    let writer = SessionPersistence::connect(&store.db_path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    conn.busy_timeout(Duration::ZERO).unwrap();
    assert!(!SessionPersistence::ensure_fts_schema(&conn, &store.db_path).unwrap());
    writer.execute_batch("COMMIT").unwrap();
    store
        .ensure_db()
        .expect("an open after a failed repair fails");
    let insert_triggers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger' AND name = 'messages_ai'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        insert_triggers, 0,
        "the trigger returned without the rebuild"
    );
    // An index that is gone is made again, whatever failed before.
    conn.execute_batch(
        "DROP TRIGGER messages_ad; DROP TRIGGER messages_au; DROP TABLE messages_fts;",
    )
    .unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&conn, &store.db_path).unwrap());
    assert_eq!(hits(&store, "delta"), 1);
}

/// A reader that holds off the rebuild's commit is not a failed repair: the next open retries.
#[test]
fn a_rebuild_another_reader_holds_off_is_retried() {
    let (_home, store) = store_with("juliett");
    let conn = SessionPersistence::connect(&store.db_path).unwrap();
    conn.busy_timeout(Duration::ZERO).unwrap();
    conn.execute_batch("DROP TRIGGER messages_ai").unwrap();
    let reader = SessionPersistence::connect(&store.db_path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT COUNT(*) FROM messages")
        .unwrap();
    let error = SessionPersistence::ensure_fts_schema(&conn, &store.db_path).unwrap_err();
    assert!(error.to_string().contains("rebuild the index"), "{error}");
    reader.execute_batch("COMMIT").unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&conn, &store.db_path).unwrap());
    assert_eq!(hits(&store, "juliett"), 1);
}

/// Another connection can finish the index between the first look and the write lock. The
/// second look then leaves it alone.
#[test]
fn an_index_finished_before_the_lock_is_not_rebuilt() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};

    let (_home, store) = store_with("kilo");
    let other = SessionPersistence::connect(&store.db_path).unwrap();
    other
        .execute_batch(
            "DROP TRIGGER messages_ai;
             INSERT INTO messages (session_id, role, content, created_at)
             SELECT session_id, role, 'lima', created_at FROM messages;",
        )
        .unwrap();
    let mut opening = SessionPersistence::connect(&store.db_path).unwrap();
    opening
        .authorizer(Some(move |ctx: AuthContext<'_>| {
            if let AuthAction::Transaction {
                operation: TransactionOperation::Begin,
            } = ctx.action
            {
                let _ = other.execute_batch(SessionPersistence::FTS_INSERT_TRIGGER_SQL);
            }
            Authorization::Allow
        }))
        .unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&opening, &store.db_path).unwrap());
    // Only a rebuild would index the message saved without the trigger.
    assert_eq!(hits(&store, "lima"), 0, "a finished index was rebuilt");
}

/// An explicit index check waits for a concurrent save.
#[test]
fn the_index_check_waits_for_another_write() {
    let (_home, store) = store_with("echo");
    let conn = SessionPersistence::connect(&store.db_path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM messages", [], |row| {
        row.get::<_, i64>(0)
    })
    .unwrap();
    let exists = during_another_write(&store, || SessionPersistence::fts_table_exists(&conn));
    assert!(exists.expect("the check fails during another write"));
}

#[test]
fn opening_a_healthy_session_does_not_read_the_search_index() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let (_home, store) = store_with("willow");
    let mut reader = SessionPersistence::connect(&store.db_path).unwrap();
    reader
        .authorizer(Some(|ctx: AuthContext<'_>| match ctx.action {
            AuthAction::Read {
                table_name: "messages_fts",
                ..
            } => Authorization::Deny,
            _ => Authorization::Allow,
        }))
        .unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&reader, &store.db_path).unwrap());
    reader.execute_batch("DROP TRIGGER messages_ai").unwrap();
    let err = SessionPersistence::ensure_fts_schema(&reader, &store.db_path).unwrap_err();
    assert!(err
        .to_string()
        .contains("Failed to inspect messages_fts availability"));
    store.ensure_db().unwrap();
    assert_eq!(hits(&store, "willow"), 1);
}

/// A locked index can report just 'vtable constructor failed'. Keep the SQLite code
/// so a failed resume can be distinguished from a missing index.
#[test]
fn a_locked_index_reports_the_sqlite_code_and_recovers_after_commit() {
    let (_home, store) = store_with("foxtrot");
    let reader = SessionPersistence::connect(&store.db_path).unwrap();
    reader.busy_timeout(Duration::ZERO).unwrap();
    // Load the schema before taking the lock, leaving the index unopened.
    reader
        .execute_batch("SELECT 1 FROM messages LIMIT 0")
        .unwrap();
    let writer = SessionPersistence::connect(&store.db_path).unwrap();
    writer.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let error = SessionPersistence::fts_table_exists(&reader).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("Failed to inspect messages_fts availability"),
        "{message}"
    );
    assert!(
        message.ends_with(&format!(
            "(SQLite extended code {})",
            rusqlite::ffi::SQLITE_BUSY
        )),
        "{message}"
    );
    writer.execute_batch("COMMIT").unwrap();
    assert!(SessionPersistence::fts_table_exists(&reader).unwrap());
    assert_eq!(hits(&store, "foxtrot"), 1);
}

/// Turns that open a new store together can find its index whilst another adds the triggers.
/// SQLite fails an open that keeps meeting schema changes with SQLITE_SCHEMA, at once.
#[test]
fn an_index_another_connection_is_still_making_opens() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

    let (_home, store) = store_with("golf");
    let other = SessionPersistence::connect(&store.db_path).unwrap();
    other.busy_timeout(Duration::ZERO).unwrap();
    other
        .execute_batch(
            "DROP TRIGGER messages_ai;
             INSERT INTO messages (session_id, role, content, created_at)
             SELECT session_id, role, 'hotel', created_at FROM messages;",
        )
        .unwrap();
    let mut opening = SessionPersistence::connect(&store.db_path).unwrap();
    // FTS5 reads its settings as it opens the index: the other connection changes the schema
    // then, unless this one holds the write lock.
    let [locked, changed] = [(); 2].map(|()| Arc::new(AtomicUsize::new(0)));
    let (held, clashed) = (Arc::clone(&locked), Arc::clone(&changed));
    opening
        .authorizer(Some(move |ctx: AuthContext<'_>| {
            if let AuthAction::Read {
                table_name: "messages_fts_config",
                ..
            } = ctx.action
            {
                if other.execute_batch("BEGIN IMMEDIATE").is_err() {
                    held.fetch_add(1, Ordering::Relaxed);
                } else {
                    let step = clashed.fetch_add(1, Ordering::Relaxed);
                    let _ =
                        other.execute_batch(&format!("CREATE TABLE step_{step} (id INT); COMMIT"));
                }
            }
            Authorization::Allow
        }))
        .unwrap();
    assert!(SessionPersistence::ensure_fts_schema(&opening, &store.db_path).unwrap());
    assert_eq!(
        changed.load(Ordering::Relaxed),
        0,
        "opened without the lock"
    );
    assert_ne!(locked.load(Ordering::Relaxed), 0, "nothing met the open");
    assert_eq!(hits(&store, "golf"), 1);
    assert_eq!(hits(&store, "hotel"), 1, "the unindexed message is lost");
}
