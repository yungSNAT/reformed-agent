// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A prompt whose turn a crash cut short, before or whilst it was saved, is still in the
//! history, and a turn saves its instructions only for a connection trusted with them.

use std::path::Path;

use rusqlite::Connection;

use super::admissions_restart_tests::runtime;
use super::admissions_tests::{
    canonical, create, gateway, next_event, silent_model, sql, submit, CLOSED,
};
use super::tools_tests::{model, turn_events};
use super::*;

/// Fails every write to the history, as a full disk does.
const NO_SAVE: &str = "CREATE TRIGGER no_save BEFORE INSERT ON messages
     BEGIN SELECT RAISE(ABORT, 'disk full'); END;";

/// Kill the turn once the model sees the prompt. The first save can fail immediately,
/// stay blocked and fail, or commit late as the runtime drains its blocking tasks.
fn crash_during_prompt_save(home: &Path, blocked: bool, late_save: bool) -> String {
    let sessions = SessionPersistence::new(home);
    let (model, api) = silent_model();
    let rt = runtime();
    let chat = rt.block_on(async { gateway(home, &api) });
    let (conn, _events) = canonical(1);
    let session = rt.block_on(create(&chat, &conn));
    let first = [Message::user("U1")];
    sessions
        .persist_session(&session, &first, None, Some("desktop"), None, None)
        .unwrap();
    let db = Connection::open(sessions.db_path()).unwrap();
    if !late_save {
        db.execute_batch(NO_SAVE).unwrap();
    }
    let held = blocked.then(|| chat.writes.lock().expect("hold the initial write"));
    rt.block_on(async {
        model.set_nonblocking(true).unwrap();
        let model = tokio::net::TcpListener::from_std(model).unwrap();
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let _asked = tokio::time::timeout(Duration::from_secs(30), model.accept())
            .await
            .expect("the model was asked during the failed or delayed write")
            .unwrap();
        assert_eq!(sessions.load_session(&session).unwrap(), first);
    });
    drop(held);
    drop(rt);
    if !late_save {
        db.execute("DROP TRIGGER no_save", []).unwrap();
    }
    let stored = sessions.load_session(&session).unwrap();
    assert_eq!(stored.len(), if late_save { 2 } else { 1 });
    session
}

/// The second prompt is identical to the first. Neither a late write nor another
/// restart adds a copy or runs the model again.
#[test]
fn a_crash_during_an_unsaved_turn_recovers_only_the_missing_prompt() {
    for (blocked, late_save) in [(false, false), (true, false), (true, true)] {
        let home = tempfile::tempdir().unwrap();
        let session = crash_during_prompt_save(home.path(), blocked, late_save);
        let sessions = SessionPersistence::new(home.path());
        let prompts = [Message::user("U1"), Message::user("U1")];
        for connection in [2, 3] {
            runtime().block_on(async {
                let chat = gateway(home.path(), CLOSED);
                let (conn, _events) = canonical(connection);
                let resume = json!({"session_id": session});
                let resumed = chat.call(&conn, "session.resume", resume).await.unwrap();
                assert_eq!(resumed["pending"][0]["status"], "unknown", "{resumed}");
                assert_eq!(resumed["running"], false, "{resumed}");
                assert_eq!(
                    resumed["messages"].as_array().unwrap().len(),
                    2,
                    "{resumed}"
                );
                assert_eq!(sessions.load_session(&session).unwrap(), prompts);
            });
        }
    }
}

/// A recovered prompt still names its images. One whose images cannot be read back stays out
/// of the history: without them it would be a different prompt.
#[test]
fn a_recovered_prompt_names_its_images_or_stays_out() {
    let text = "U1\n\n[Image attached at: shot.png]";
    for images in [r#"[["shot.png","image/png",4]]"#, "unreadable"] {
        let home = tempfile::tempdir().unwrap();
        let session = crash_during_prompt_save(home.path(), false, false);
        let sessions = SessionPersistence::new(home.path());
        let mut expected = sessions.load_session(&session).unwrap();
        let base = serde_json::to_string(&(&expected, text)).unwrap();
        let base = admissions::digest(&base);
        let saved = format!("images = '{images}', prompt_base = '{base}'");
        sql(
            home.path(),
            &format!("UPDATE desktop_admissions SET {saved}"),
        );
        runtime().block_on(async {
            let chat = gateway(home.path(), CLOSED);
            let (conn, _events) = canonical(2);
            let resume = json!({"session_id": session});
            let resumed = chat.call(&conn, "session.resume", resume).await.unwrap();
            assert_eq!(resumed["pending"][0]["status"], "unknown", "{resumed}");
        });
        if images != "unreadable" {
            expected.push(Message::user(text));
        }
        assert_eq!(sessions.load_session(&session).unwrap(), expected);
    }
}

/// When neither the history nor the journal can keep a prompt, the turn fails before the
/// model sees it, so a crash cannot lose a prompt that was already being answered.
#[test]
fn a_prompt_that_nothing_can_keep_is_not_sent_to_the_model() {
    let home = tempfile::tempdir().unwrap();
    let (model, api) = silent_model();
    runtime().block_on(async {
        let chat = gateway(home.path(), &api);
        let store = chat.admissions.get().unwrap();
        assert!(store.set_prompt_base("absent", None).is_err());
        let (conn, mut events) = canonical(1);
        let session = create(&chat, &conn).await;
        let sessions = SessionPersistence::new(home.path());
        sessions
            .persist_session(
                &session,
                &[Message::user("U0")],
                None,
                Some("desktop"),
                None,
                None,
            )
            .unwrap();
        let db = Connection::open(sessions.db_path()).unwrap();
        db.execute_batch(NO_SAVE).unwrap();
        sql(
            home.path(),
            "CREATE TRIGGER no_marker BEFORE UPDATE OF prompt_base ON desktop_admissions
             BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        );
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let done = next_event(&mut events, "message.complete").await;
        assert_eq!(done["payload"]["status"], "error", "{done}");
    });
    model.set_nonblocking(true).unwrap();
    assert!(model.accept().is_err(), "the model was never asked");
}

/// A prompt is in its session's history before the model is asked, so a gateway that dies
/// during the turn keeps it, and the next one shows it once and does not run it again.
#[test]
fn a_prompt_whose_turn_a_crash_cut_short_is_in_the_history_after_a_restart() {
    let home = tempfile::tempdir().unwrap();
    let said = |snapshot: &Value| -> Vec<(String, String)> {
        let text = |row: &Value, key: &str| row[key].as_str().unwrap().to_string();
        snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (text(row, "role"), text(row, "content")))
            .collect()
    };
    let prompt = [("user".to_string(), "U1".to_string())];
    let session = runtime().block_on(async {
        let (model, api) = silent_model();
        model.set_nonblocking(true).unwrap();
        let model = tokio::net::TcpListener::from_std(model).unwrap();
        let chat = gateway(home.path(), &api);
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let _asked = tokio::time::timeout(Duration::from_secs(10), model.accept())
            .await
            .expect("the model is asked within 10 s")
            .unwrap();
        let resume = json!({"session_id": session});
        let live = chat.call(&conn, "session.resume", resume).await.unwrap();
        assert_eq!(said(&live), prompt, "{live}");
        assert_eq!(live["pending"][0]["status"], "started", "{live}");
        assert!(live["messages"][0]["id"].is_u64());
        assert_eq!(
            live["pending"][0]["prompt_message_id"],
            live["messages"][0]["id"]
        );
        session
    });
    runtime().block_on(async {
        let chat = gateway(home.path(), CLOSED);
        let (conn, _events) = canonical(2);
        let resume = json!({"session_id": session});
        let resumed = chat.call(&conn, "session.resume", resume).await.unwrap();
        assert_eq!(said(&resumed), prompt, "{resumed}");
        assert_eq!(resumed["pending"][0]["status"], "unknown", "{resumed}");
        assert_eq!(resumed["running"], false, "{resumed}");
    });
}

/// The images recorded with a prompt are read back as the types they are. A type that no
/// staged image can have is not read back.
#[tokio::test]
async fn recorded_images_are_read_back_as_the_types_they_are() {
    let home = tempfile::tempdir().unwrap();
    let (_model, api) = silent_model();
    let chat = gateway(home.path(), &api);
    let (conn, _events) = canonical(1);
    let session = create(&chat, &conn).await;
    submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
    let read_back = |mime: &str| {
        let set = format!("UPDATE desktop_admissions SET images = '[[\"a\",\"{mime}\",5]]';");
        sql(home.path(), &set);
        let store = chat.admissions.get().unwrap();
        let images = store.find(&session, "s-1").unwrap().unwrap().images?;
        Some(images.iter().map(|i| (i.mime, i.bytes)).collect::<Vec<_>>())
    };
    for mime in ["image/png", "image/webp"] {
        assert_eq!(read_back(mime), Some(vec![(mime, 5)]));
    }
    assert_eq!(read_back("image/tiff"), None);
}

/// A turn from a connection that may not read the workspace leaves the instructions saved for
/// the session as they are, also when the session began on one that may.
#[tokio::test(flavor = "multi_thread")]
async fn a_less_trusted_connection_leaves_the_saved_instructions_alone() {
    let home = tempfile::tempdir().unwrap();
    let model = model(Vec::new());
    let chat = gateway(home.path(), &model.api);
    let (mut trusted, mut events) = canonical(1);
    trusted.origin = Origin::Local;
    trusted.host_read = true;
    let session = create(&chat, &trusted).await;
    let store = SessionPersistence::new(home.path());
    let saved = || store.get_system_prompt(&session).unwrap();

    submit(&chat, &trusted, &session, "U1", "s-1")
        .await
        .unwrap();
    turn_events(&mut events).await;
    assert!(saved().is_some());

    Connection::open(store.db_path())
        .unwrap()
        .execute("UPDATE sessions SET system_prompt = 'kept'", [])
        .unwrap();
    let (other, mut events) = canonical(2);
    submit(&chat, &other, &session, "U2", "s-2").await.unwrap();
    turn_events(&mut events).await;
    assert_eq!(saved().as_deref(), Some("kept"));
}
