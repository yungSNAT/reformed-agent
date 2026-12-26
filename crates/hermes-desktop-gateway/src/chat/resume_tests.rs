// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Exercise the canonical snapshot even when no provider request can run.
use super::admissions_restart_tests::{crash_with_a_prompt_waiting, runtime};
use super::admissions_tests::{canonical, create, gateway, next_event, rows, submit, CLOSED};
use super::*;

#[tokio::test]
async fn a_cold_resume_checks_the_input_before_restoring_the_session() {
    let home = tempfile::tempdir().unwrap();
    let id = "20261127_080000_a1b2c3";
    SessionPersistence::new(home.path())
        .persist_session(
            id,
            &[Message::user("question"), Message::assistant("answer")],
            Some("m"),
            Some("desktop"),
            None,
            None,
        )
        .unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    let resume = |input: Value| {
        chat.call(
            &conn,
            "session.resume",
            json!({"session_id": id, "submission_id": input}),
        )
    };
    for input in [Value::Null, json!(""), json!("é".repeat(65))] {
        let (code, message) = resume(input).await.unwrap_err();
        assert_eq!(code, 4001);
        assert!(message.contains("submission_id"));
        assert!(!chat.lock_sessions().contains_key(id));
    }
    let snapshot = resume(json!("é".repeat(64))).await.unwrap();
    assert_eq!(snapshot["messages"][1]["content"], "answer");
    assert_eq!(snapshot["running"], false);
    assert!(snapshot.get("submission").is_none());
    assert!(chat.lock_sessions().contains_key(id));
    assert!(rows(home.path()).is_empty());
}

#[tokio::test]
async fn an_unreadable_history_is_not_an_empty_or_unknown_turn() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    std::fs::create_dir(home.path().join("sessions.db")).unwrap();
    let (conn, _events) = canonical(1);
    let id = "20261127_080000_a1b2c3";
    let refused = chat
        .call(
            &conn,
            "session.resume",
            json!({"session_id": id, "submission_id": "ours"}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.0, STORAGE_UNAVAILABLE);
    assert!(!chat.lock_sessions().contains_key(id));
    assert!(rows(home.path()).is_empty());
}

fn record_unsaved(chat: &Chat, id: &str) {
    let prompt = Queued {
        owner: 1,
        allow_workspace_instructions: false,
        text: "question".into(),
        images: Vec::new(),
        receipt: "a".into(),
        admission: Some(Box::new(Admission::new(
            chat,
            "a".into(),
            Some("ours".into()),
            "question".into(),
        ))),
        turn_config: Box::default(),
    };
    let store = chat.admissions.get().unwrap();
    store
        .insert(id, &prompt, 1, Some(1), &prompt.turn_config)
        .unwrap();
    store
        .set("a", "completed", None, Some(admissions::UNSAVED_REPLY))
        .unwrap();
}

#[tokio::test]
async fn a_retained_reply_obeys_the_snapshot_input_and_omit_flag() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path(), CLOSED);
    let (conn, _events) = canonical(1);
    let id = create(&chat, &conn).await;
    record_unsaved(&chat, &id);
    let session = chat.lock_sessions()[&id].clone();
    for (key, answer) in [("a", "retained"), ("b", "other")] {
        session.publish(
            json!({"type": "message.complete", "admission_id": key,
            "payload": {"status": "complete", "text": answer}}),
            None,
        );
    }
    let resume = |input: &str, omit| {
        chat.call(
            &conn,
            "session.resume",
            json!({"session_id": id, "submission_id": input, "omit_messages": omit}),
        )
    };
    let omitted = resume("ours", true).await.unwrap();
    assert_eq!(omitted["submission"]["error"], admissions::UNSAVED_REPLY);
    assert!(omitted["submission"].get("unsaved_reply").is_none());
    let other = resume("other", false).await.unwrap();
    assert!(other.get("submission").is_none());
    let restored = resume("ours", false).await.unwrap();
    assert_eq!(restored["submission"]["unsaved_reply"], "retained");
    assert_eq!(restored["messages"], json!([]));
    assert_eq!(rows(home.path()).len(), 1);
}

/// Saves a chat's conversation in `home` as session `id`, as v0.25.4 and later 0.25 releases
/// store one that a reset moved there.
fn save_a_moved_chat(home: &std::path::Path, id: &str) {
    let store = SessionPersistence::new(home);
    let result = hermes_core::AgentResult {
        messages: vec![Message::user("earlier")],
        ..Default::default()
    };
    store
        .persist_agent_result(id, &result, None, Some("telegram"))
        .unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE sessions SET end_reason = 'session_reset',
                 model_config = json_object('_conversation', id) WHERE id = ?1",
            [id],
        )
        .unwrap();
    let saved = store.load_session(id).unwrap();
    assert_eq!(saved, [Message::user("earlier")]);
}

/// A chat's conversation, moved to a UUID by a reset, opens on neither wire and has no history.
#[tokio::test]
async fn a_chat_platforms_conversation_does_not_open() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    save_a_moved_chat(home.path(), &id);
    let chat = gateway(home.path(), CLOSED);
    let (desktop, _events) = canonical(1);
    let (outbox, _more) = tokio::sync::mpsc::unbounded_channel();
    for (conn, code) in [(desktop, 4001), (Conn::new(2, outbox, false), 4007)] {
        let refused = chat
            .call(&conn, "session.resume", json!({"session_id": id}))
            .await
            .unwrap_err();
        assert_eq!(refused.0, code, "{refused:?}");
        let page = chat.call(&conn, "session.list", json!({})).await.unwrap();
        assert_eq!(page, json!({"sessions": [], "next_offset": null}));
    }
    assert!(chat.history(&id).is_none());
    assert!(!chat.lock_sessions().contains_key(&id));
}

/// A prompt that waited for a chat's conversation when the gateway stopped is settled and not
/// run. The conversation is not live, so it can be neither resumed nor sent another prompt, and a
/// refused client hears nothing of it.
#[test]
fn a_restart_does_not_open_a_chat_platforms_conversation() {
    let home = tempfile::tempdir().unwrap();
    let id = crash_with_a_prompt_waiting(home.path());
    save_a_moved_chat(home.path(), &id);
    runtime().block_on(async {
        let chat = gateway(home.path(), CLOSED);
        let settled = [
            ("s-1".into(), "unknown".into(), Some(1)),
            ("s-2".into(), "failed".into(), None),
        ];
        assert_eq!(rows(home.path()), settled);
        let (desktop, mut events) = canonical(1);
        let (outbox, mut more) = tokio::sync::mpsc::unbounded_channel();
        let terminal = Conn::new(2, outbox, false);
        let prompt = json!({"session_id": id, "text": "U3"});
        for (conn, codes) in [(&desktop, [4001, 4001]), (&terminal, [4007, 4001])] {
            let resumed = chat.call(conn, "session.resume", json!({"session_id": id}));
            let refused = resumed.await.unwrap_err();
            assert_eq!(refused.0, codes[0], "{refused:?}");
            let sent = chat.call(conn, "prompt.submit", prompt.clone());
            let refused = sent.await.unwrap_err();
            assert_eq!(refused.0, codes[1], "{refused:?}");
        }
        assert!(events.try_recv().is_err() && more.try_recv().is_err());
        // The client that sent the waiting prompt is told why it did not run.
        let receipt = submit(&chat, &desktop, &id, "U2", "s-2").await.unwrap();
        assert_eq!(receipt["outcome"], "failed", "{receipt}");
        assert_eq!(receipt["error"], "its conversation is from a chat platform");
        assert_eq!(rows(home.path()), settled);
    });
}

/// A turn reads whose conversation it continues, so one from a chat platform never reaches the
/// model, even when its session is live.
#[tokio::test]
async fn a_turn_does_not_continue_a_chat_platforms_conversation() {
    let home = tempfile::tempdir().unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    save_a_moved_chat(home.path(), &id);
    let chat = gateway(home.path(), CLOSED);
    let live = chat.restore_session(&id);
    chat.lock_sessions().insert(id.clone(), live);
    let (conn, mut events) = canonical(1);
    submit(&chat, &conn, &id, "U1", "s-1").await.unwrap();
    let complete = next_event(&mut events, "message.complete").await;
    assert_eq!(complete["payload"]["error"], "session not found");
    let store = SessionPersistence::new(home.path());
    assert_eq!(store.load_session(&id).unwrap(), [Message::user("earlier")]);
}
