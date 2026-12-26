// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use crate::chat::{
    admissions_tests::{unclaimed_gateway, CLOSED},
    Conn, Message, SessionPersistence,
};

fn save(store: &SessionPersistence, rows: &[Message]) {
    store
        .persist_session("cold", rows, Some("m"), Some("desktop"), None, None)
        .unwrap();
}

#[tokio::test]
async fn cold_resume_requires_an_active_visible_message() {
    let home = tempfile::tempdir().unwrap();
    let chat = unclaimed_gateway(home.path(), CLOSED);
    let store = SessionPersistence::new(home.path());
    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let conn = Conn::new(1, outbox, false);
    let resume = |id: &str| chat.call(&conn, "session.resume", json!({"session_id": id}));
    let missing = (RESUME_NOT_FOUND, "session not found".to_string());
    assert_eq!(resume("../bad").await.unwrap_err(), missing);
    assert!(!store.db_path().exists());
    assert_eq!(resume("cold").await.unwrap_err(), missing);
    save(
        &store,
        &[
            Message::system("hidden"),
            Message::tool_result("call", "tool"),
            Message::user("old"),
        ],
    );
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    db.execute_batch("UPDATE messages SET active = 0 WHERE content = 'old'")
        .unwrap();
    assert_eq!(resume("cold").await.unwrap_err(), missing);
    assert!(!chat.lock_sessions().contains_key("cold"));
    db.execute_batch("UPDATE messages SET role = 'future', tool_calls = '{' WHERE role = 'tool'")
        .unwrap();
    let reply = resume("cold").await.unwrap();
    assert_eq!(
        reply["messages"],
        json!([{
            "session_id": "cold", "id": 2, "role": "user", "content": "tool", "text": "tool"
        }])
    );
}

#[tokio::test]
async fn cold_resume_checks_even_hidden_rows_after_a_match_before_subscribing() {
    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let conn = Conn::new(1, outbox, false);
    let rows = [Message::assistant("first"), Message::system("last")];
    for assignment in [
        "role = x'ff'",
        "content = x'ff'",
        "tool_call_id = x'ff'",
        "name = x'ff'",
        "tool_calls = x'ff'",
        "reasoning_content = CAST(x'ff' AS TEXT)",
    ] {
        // An incremental save refuses to overwrite a row it cannot read.
        let home = tempfile::tempdir().unwrap();
        let chat = unclaimed_gateway(home.path(), CLOSED);
        let store = SessionPersistence::new(home.path());
        save(&store, &rows);
        assert!(store.has_chat_messages("cold").unwrap());
        let db = rusqlite::Connection::open(store.db_path()).unwrap();
        let id: i64 = db
            .query_row("SELECT id FROM messages WHERE role = 'system'", [], |row| {
                row.get(0)
            })
            .unwrap();
        let sql = format!("UPDATE messages SET {assignment} WHERE role = 'system'");
        assert_eq!(db.execute(&sql, []).unwrap(), 1);
        let expected = saved_rows(&chat, "cold").await.unwrap_err();
        assert_eq!(expected.0, RESUME_STORAGE);
        let result = chat
            .call(&conn, "session.resume", json!({"session_id": "cold"}))
            .await;
        assert_eq!(result.unwrap_err(), expected, "{assignment}");
        assert!(!chat.lock_sessions().contains_key("cold"));
        let error = store
            .persist_session("cold", &rows, Some("m"), Some("desktop"), None, None)
            .unwrap_err()
            .to_string();
        let column = assignment.split_once(' ').unwrap().0;
        assert!(
            error.contains(&format!("message {id}, column {column}")),
            "{error}"
        );
        assert!(!error.contains("first") && !error.contains("last"));
        assert_eq!(saved_rows(&chat, "cold").await.unwrap_err(), expected);
        // Once the damaged field is repaired the next save can append normally.
        let fix = match column {
            "role" => "'system'",
            "content" => "'last'",
            _ => "NULL",
        };
        let repair = format!("UPDATE messages SET {column} = {fix} WHERE id = ?1");
        assert_eq!(db.execute(&repair, [id]).unwrap(), 1);
        let mut extended = rows.to_vec();
        extended.push(Message::user("after repair"));
        save(&store, &extended);
        assert_eq!(store.load_session("cold").unwrap(), extended);
    }
}

// Queue a barrier on a runtime's only blocking worker. The next store read cannot
// start until the sender drops. Reaching the barrier completes all earlier reads.
fn hold_worker() -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || {
        entered.send(()).unwrap();
        let _ = wait.recv();
    });
    (ready, release)
}

#[test]
fn cold_resume_takes_a_racing_live_session_and_reads_after_subscribing() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let home = tempfile::tempdir().unwrap();
            let chat = unclaimed_gateway(home.path(), CLOSED);
            let store = SessionPersistence::new(home.path());
            let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
            let conn = Conn::new(1, outbox, false);
            let mut resume = chat.call(&conn, "session.resume", json!({"session_id": "cold"}));
            let (ready, first) = hold_worker();
            ready.await.unwrap();
            assert!(futures::poll!(&mut resume).is_pending()); // Admission
            assert!(futures::poll!(&mut resume).is_pending()); // Empty probe queued
            let session = chat.restore_session("cold");
            chat.lock_sessions()
                .insert("cold".into(), Arc::clone(&session));
            let (ready, second) = hold_worker();
            drop(first);
            ready.await.unwrap();
            assert!(futures::poll!(&mut resume).is_pending()); // Subscribed, full read queued
            assert_eq!(session.publish(json!({"type": "test"}), None), 1);
            save(&store, &[Message::user("arrived after subscription")]);
            drop(second);
            let reply = resume.await.unwrap();
            assert_eq!(reply["messages"][0]["text"], "arrived after subscription");
        });
}

#[tokio::test]
async fn invalid_resume_cursor_preserves_only_the_prior_subscription() {
    let home = tempfile::tempdir().unwrap();
    let chat = unclaimed_gateway(home.path(), CLOSED);
    let store = SessionPersistence::new(home.path());
    save(
        &store,
        &[Message::system("hidden"), Message::user("visible")],
    );
    let (outbox, mut prior_events) = tokio::sync::mpsc::unbounded_channel();
    let prior = Conn::new(1, outbox, false);
    let (outbox, mut fresh_events) = tokio::sync::mpsc::unbounded_channel();
    let fresh = Conn::new(2, outbox, false);
    let valid = json!({"session_id": "cold", "before": 1});
    let reply = chat
        .call(&prior, "session.resume", valid.clone())
        .await
        .unwrap();
    assert_eq!(reply["total_messages"], 1);
    let session = chat.lock_sessions()["cold"].clone();
    for conn in [&prior, &fresh] {
        let invalid = json!({"session_id": "cold", "before": 2});
        let err = chat
            .call(conn, "session.resume", invalid)
            .await
            .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS);
    }
    assert_eq!(session.publish(json!({"type": "test"}), None), 1);
    assert!(prior_events.try_recv().is_ok());
    assert!(fresh_events.try_recv().is_err());
    chat.call(&fresh, "session.resume", valid).await.unwrap();
    assert_eq!(session.publish(json!({"type": "test"}), None), 2);
    assert!(fresh_events.try_recv().is_ok());
}

#[test]
fn resume_checks_the_cursor_after_a_pending_compression() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(async {
            let home = tempfile::tempdir().unwrap();
            let chat = unclaimed_gateway(home.path(), CLOSED);
            let store = SessionPersistence::new(home.path());
            save(&store, &[Message::user("old"), Message::assistant("reply")]);
            let session = chat.restore_session("cold");
            chat.lock_sessions()
                .insert("cold".into(), Arc::clone(&session));
            let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
            let conn = Conn::new(1, outbox, false);
            let mut resume = chat.call(
                &conn,
                "session.resume",
                json!({"session_id": "cold", "before": 2}),
            );
            let publishing = session.publication.lock().await;
            assert!(futures::poll!(&mut resume).is_pending()); // Admission
            assert!(futures::poll!(&mut resume).is_pending()); // Wait for publication
            let (ready, worker) = hold_worker();
            ready.await.unwrap(); // Any early cursor check has completed.
            assert!(futures::poll!(&mut resume).is_pending());
            save(&store, &[Message::user("compressed")]);
            drop(publishing);
            drop(worker);
            assert_eq!(resume.await.unwrap_err().0, INVALID_PARAMS);
            assert_eq!(session.publish(json!({"type": "test"}), None), 0);
        });
}

#[tokio::test]
async fn a_failed_subscribed_read_keeps_the_subscription() {
    let home = tempfile::tempdir().unwrap();
    let chat = unclaimed_gateway(home.path(), CLOSED);
    let session = chat.restore_session("cold");
    chat.lock_sessions()
        .insert("cold".into(), Arc::clone(&session));
    tokio::fs::create_dir(home.path().join("sessions.db"))
        .await
        .unwrap();
    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let conn = Conn::new(1, outbox, false);
    let result = chat
        .call(&conn, "session.resume", json!({"session_id": "cold"}))
        .await;
    assert_eq!(result.unwrap_err().0, RESUME_STORAGE);
    assert_eq!(session.publish(json!({"type": "test"}), None), 1);
}
