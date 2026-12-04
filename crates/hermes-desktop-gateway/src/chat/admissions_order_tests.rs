//! A model change ordered with a send, and the store when it has no table or cannot be read.

use std::path::Path;

use rusqlite::Connection;

use super::admissions_restart_tests::choose;
use super::admissions_tests::{canonical, create, silent_model, submit, unclaimed_gateway};
use super::*;

/// Tells [`a_model_chosen_whilst_a_send_is_being_recorded_is_recorded_for_it`] a send is at its
/// write.
static AT_WRITE: std::sync::Mutex<Option<std::sync::mpsc::Sender<()>>> =
    std::sync::Mutex::new(None);
/// Lets that send's write go on.
static LET_GO: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>> =
    std::sync::Mutex::new(None);

/// The store's clock, read as a write starts: the first read after the test arms it holds the
/// write until the test lets it go.
fn hold_the_write() -> i64 {
    let at_write = AT_WRITE.lock().unwrap().take();
    if let Some(at_write) = at_write {
        let _ = at_write.send(());
        let let_go = LET_GO.lock().unwrap().take().unwrap();
        let _ = let_go.recv_timeout(Duration::from_secs(10));
    }
    1_800_000_000
}

/// The model recorded for submission `input_id`.
fn recorded_model(home: &Path, input_id: &str) -> Option<String> {
    Connection::open(home.join("desktop_admissions.db"))
        .unwrap()
        .query_row(
            "SELECT model FROM desktop_admissions WHERE input_id = ?1",
            [input_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// A `config.set model` that arrives whilst a send is at its write is ordered with it: the
/// prompt is recorded on the model the session then has, so a restart runs it there.
#[test]
fn a_model_chosen_whilst_a_send_is_being_recorded_is_recorded_for_it() {
    let home = tempfile::tempdir().unwrap();
    let (silent, api) = silent_model();
    let multi = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap();
    multi.block_on(async {
        let chat = unclaimed_gateway(home.path(), &api);
        let mut store = Admissions::claim(home.path()).unwrap();
        store.now = hold_the_write;
        let _ = chat.admissions.set(Arc::new(store));
        let (conn, _events) = canonical(1);
        let session = create(&chat, &conn).await;
        choose(&chat, &conn, &session, "local:first").await;
        submit(&chat, &conn, &session, "U1", "s-1").await.unwrap();
        let (at_write, reached) = std::sync::mpsc::channel();
        let (let_go, held) = std::sync::mpsc::channel();
        *AT_WRITE.lock().unwrap() = Some(at_write);
        *LET_GO.lock().unwrap() = Some(held);
        let send = {
            let (chat, session) = (Arc::clone(&chat), session.clone());
            tokio::spawn(async move {
                let (conn, _events) = canonical(2);
                submit(&chat, &conn, &session, "U2", "s-2").await
            })
        };
        tokio::task::spawn_blocking(move || reached.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .unwrap();
        let mut change = {
            let (chat, session) = (Arc::clone(&chat), session.clone());
            tokio::spawn(async move {
                let (conn, _events) = canonical(3);
                choose(&chat, &conn, &session, "local:chosen").await;
            })
        };
        // Ordered after the send, the change waits for it; unordered, it ends at once. The
        // outcome does not depend on this wait's length: it only gives the change its chance.
        let ended = tokio::time::timeout(Duration::from_millis(300), &mut change).await;
        let_go.send(()).unwrap();
        assert_eq!(send.await.unwrap().unwrap()["status"], "queued");
        match ended {
            Ok(result) => result.unwrap(),
            Err(_) => change.await.unwrap(),
        }
    });
    drop(silent);
    assert_eq!(
        recorded_model(home.path(), "s-2").as_deref(),
        Some("local:chosen")
    );
}

/// `hermes sessions delete` when the store's file exists without its table (a gateway stopped
/// between creating the file and its first statement) has nothing to remove.
#[test]
fn a_session_is_forgotten_when_the_store_has_no_table() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("desktop_admissions.db"), b"").unwrap();
    assert_eq!(admissions::forget(home.path(), "s"), Ok(()));
}

/// A store that cannot be read is reported, not taken for an empty one.
#[test]
fn a_session_is_not_forgotten_when_the_store_cannot_be_read() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("desktop_admissions.db"), [7u8; 200]).unwrap();
    let error = admissions::forget(home.path(), "s").unwrap_err();
    assert!(
        error.starts_with("the session's desktop prompts were not removed"),
        "{error}"
    );
}
