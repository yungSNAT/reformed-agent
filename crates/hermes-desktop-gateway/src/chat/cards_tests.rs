// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::chat::admissions_tests::canonical;
use crate::chat::Outgoing;

fn listener() -> (
    AskingTerminal,
    tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
) {
    let (mut conn, events) = canonical(7);
    let cards = Arc::new(Cards::default());
    cards.listen(&conn);
    assert!(cards.0.lock_or_recover().is_empty());
    conn.origin = Origin::Local;
    cards.listen(&conn);
    assert!(cards.0.lock_or_recover().is_empty());
    conn.host_read = true;
    cards.listen(&conn);
    let terminal = AskingTerminal {
        cards,
        owner: conn.id,
        session: "s".to_owned(),
        generation: SessionGeneration::default(),
        stop: InterruptController::new(),
        backend: Arc::new(hermes_environments::local::LocalBackend::new(10, 8192)),
    };
    (terminal, events)
}

fn event(frame: Outgoing, kind: &str) -> String {
    let frame: Value = serde_json::from_str(&frame.text).unwrap();
    assert_eq!(frame["params"]["type"], kind);
    frame["params"]["payload"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn concurrent_requests_are_independent_and_disconnect_refuses_the_rest() {
    let (terminal, mut events) = listener();
    let params = json!({"command": "test", "timeout": 20});
    let answers = async {
        let first = event(events.recv().await.unwrap(), "approval.request");
        let second = event(events.recv().await.unwrap(), "approval.request");
        assert_ne!(first, second);
        assert_eq!(terminal.cards.answer(7, "s", &first, false), "refused");
        assert_eq!(terminal.cards.answer(7, "s", &first, true), "ended");
        assert_eq!(
            event(events.recv().await.unwrap(), "approval.closed"),
            first
        );
        terminal.cards.disconnect(7);
        assert_eq!(terminal.cards.answer(7, "s", &second, true), "ended");
    };
    let (one, two, ()) = tokio::join!(terminal.ask(&params), terminal.ask(&params), answers);
    assert_eq!((one, two), (Some(false), Some(false)));
    assert_eq!(terminal.ask(&params).await, None);
}

#[cfg(unix)]
#[tokio::test]
async fn an_answer_cannot_follow_a_redirected_working_folder() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let shown = root.path().join("shown");
    let other = root.path().join("other");
    let link = root.path().join("current");
    std::fs::create_dir(&shown).unwrap();
    std::fs::create_dir(&other).unwrap();
    symlink(&shown, &link).unwrap();
    let (terminal, mut events) = listener();
    let params = json!({"command":"test", "workdir":link});
    let mut call = Box::pin(terminal.ask(&params));
    let id = tokio::select! {
        biased;
        _ = &mut call => panic!("expected a waiting call"),
        frame = events.recv() => event(frame.unwrap(), "approval.request"),
    };
    std::fs::remove_file(&link).unwrap();
    symlink(&other, &link).unwrap();
    assert_eq!(terminal.cards.answer(7, "s", &id, true), "allowed");
    assert_eq!(call.await, Some(false));
    assert_eq!(terminal.cards.answer(7, "s", &id, true), "ended");
}

#[tokio::test]
async fn expiry_stop_and_dropping_the_call_end_the_card() {
    for mode in ["expiry", "stop", "drop", "interrupt", "retire"] {
        let (terminal, mut events) = listener();
        let params = json!({"command": "test"});
        let mut call = Box::pin(terminal.ask(&params));
        let id = tokio::select! {
            biased;
            _ = &mut call => panic!("expected a waiting call"),
            frame = events.recv() => event(frame.unwrap(), "approval.request"),
        };
        match mode {
            "expiry" => {
                let mut clients = terminal.cards.0.lock_or_recover();
                clients
                    .get_mut(&7)
                    .unwrap()
                    .pending
                    .get_mut(&id)
                    .unwrap()
                    .expires = Instant::now();
            }
            "stop" => terminal.stop.interrupt(None),
            "interrupt" => terminal.cards.interrupt("s"),
            "retire" => terminal.generation.retire(),
            _ => {
                drop(call);
                assert_eq!(terminal.cards.answer(7, "s", &id, true), "ended");
                assert_eq!(event(events.recv().await.unwrap(), "approval.closed"), id);
                continue;
            }
        }
        assert_eq!(terminal.cards.answer(7, "s", &id, true), "ended");
        assert_eq!(call.await, Some(false));
        assert_eq!(event(events.recv().await.unwrap(), "approval.closed"), id);
    }
}

#[test]
fn windows_prefixes_are_only_shortened_for_drive_letters_and_shares() {
    assert_eq!(display_folder(r"\\?\C:\Work"), r"C:\Work");
    assert_eq!(display_folder(r"\\?\UNC\host\share"), r"\\host\share");
    assert_eq!(display_folder(r"\\?\Volume{a}\"), r"\\?\Volume{a}\");
}

#[tokio::test]
async fn an_unavailable_card_is_not_a_user_refusal() {
    let (terminal, mut events) = listener();
    let params = json!({"command":"sudo test"});
    assert_eq!(terminal.ask(&params).await, None);
    assert!(events.try_recv().is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_command_the_desktop_cannot_show_keeps_the_delivery_error() {
    let (terminal, mut events) = listener();
    let home = tempfile::tempdir().unwrap();
    let guarded = crate::chat::tools_approval_tests::Guarded::new(home.path());
    let params = json!({"command":format!("{} # sudo", guarded.command())});
    let ToolError::ExecutionFailed(result) = terminal.execute(params).await.unwrap_err() else {
        panic!("expected the gateway delivery error");
    };
    assert!(result.contains("could not be sent to the user"), "{result}");
    assert!(guarded.untouched());
    assert!(events.try_recv().is_err());
}

#[test]
fn only_displayable_parameters_reach_the_card() {
    let (_, shown) = card(&json!({"command": "test", "timeout":10})).unwrap();
    assert_eq!(shown["settings"], r#"{"timeout":10}"#);
    assert!(card(&json!({"command":"test", "stdin_data":"input"})).is_none());
    assert!(card(&json!({"command":"test", "workdir":false})).is_none());
    assert!(card(&json!({"command":"sudo test"})).is_none());
}
