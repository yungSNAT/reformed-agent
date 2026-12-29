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

async fn request(
    call: impl std::future::Future,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
) -> String {
    tokio::select! {
        biased;
        _ = call => panic!("expected a waiting call"),
        frame = events.recv() => event(frame.unwrap(), "approval.request"),
    }
}

#[tokio::test]
async fn concurrent_requests_are_independent_and_disconnect_refuses_the_rest() {
    let (terminal, mut events) = listener();
    let params = json!({"command": "test", "timeout": 20});
    let answers = async {
        let first = event(events.recv().await.unwrap(), "approval.request");
        let second = event(events.recv().await.unwrap(), "approval.request");
        assert_ne!(first, second);
        assert_eq!(
            terminal.cards.answer(7, "s", &first, false).await,
            "refused"
        );
        assert_eq!(terminal.cards.answer(7, "s", &first, true).await, "ended");
        assert_eq!(
            event(events.recv().await.unwrap(), "approval.closed"),
            first
        );
        terminal.cards.disconnect(7);
        assert_eq!(terminal.cards.answer(7, "s", &second, true).await, "ended");
    };
    let (one, two, ()) = tokio::join!(terminal.ask(&params), terminal.ask(&params), answers);
    assert!(matches!(one, Some(Answer::Deny)));
    assert!(matches!(two, Some(Answer::Ended)));
    assert!(terminal.ask(&params).await.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn an_answer_cannot_follow_a_redirected_working_folder() {
    use tokio::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let shown = root.path().join("shown");
    let other = root.path().join("other");
    let link = root.path().join("current");
    tokio::fs::create_dir(&shown).await.unwrap();
    tokio::fs::create_dir(&other).await.unwrap();
    symlink(&shown, &link).await.unwrap();
    let (terminal, mut events) = listener();
    let params = json!({"command":"test", "workdir":link});
    let mut call = Box::pin(terminal.ask(&params));
    let id = request(&mut call, &mut events).await;
    tokio::fs::remove_file(&link).await.unwrap();
    symlink(&other, &link).await.unwrap();
    let (status, choice) = tokio::join!(terminal.cards.answer(7, "s", &id, true), call);
    assert_eq!(status, "ended");
    assert!(matches!(choice, Some(Answer::Ended)));
    assert_eq!(terminal.cards.answer(7, "s", &id, true).await, "ended");
}

#[cfg(unix)]
#[tokio::test]
async fn a_redirect_after_confirmation_cannot_change_the_launch_folder() {
    use std::path::PathBuf;
    use tokio::fs::symlink;

    use hermes_core::{AgentError, CommandOutput};

    // Change the alias at the backend boundary. Report the directory instead
    // of running the command, so this test needs neither a shell nor a timer.
    struct Redirect(PathBuf);

    #[async_trait::async_trait]
    impl TerminalBackend for Redirect {
        async fn execute_command(
            &self,
            _: &str,
            _: Option<u64>,
            workdir: Option<&str>,
            _: bool,
            _: bool,
        ) -> Result<CommandOutput, AgentError> {
            let link = self.0.join("current");
            tokio::fs::remove_file(&link).await.unwrap();
            symlink(self.0.join("other"), link).await.unwrap();
            let cwd = tokio::fs::canonicalize(workdir.unwrap()).await.unwrap();
            Ok(CommandOutput {
                exit_code: 0,
                stdout: cwd.display().to_string(),
                stderr: String::new(),
            })
        }

        async fn read_file(
            &self,
            _: &str,
            _: Option<u64>,
            _: Option<u64>,
        ) -> Result<String, AgentError> {
            unreachable!()
        }

        async fn write_file(&self, _: &str, _: &str) -> Result<(), AgentError> {
            unreachable!()
        }

        async fn file_exists(&self, _: &str) -> Result<bool, AgentError> {
            unreachable!()
        }
    }

    let home = tempfile::tempdir().unwrap();
    let shown = home.path().join("shown");
    let link = home.path().join("current");
    tokio::fs::create_dir(&shown).await.unwrap();
    tokio::fs::create_dir(home.path().join("other"))
        .await
        .unwrap();
    symlink(&shown, &link).await.unwrap();
    let (mut terminal, mut events) = listener();
    terminal.backend = Arc::new(Redirect(home.path().to_owned()));
    let params = json!({"command":"chmod 777 guarded", "workdir":link});
    let mut call = Box::pin(terminal.execute(params));
    let id = request(&mut call, &mut events).await;
    let (status, result) = tokio::join!(terminal.cards.answer(7, "s", &id, true), call);
    assert_eq!(status, "allowed");
    let result = result.unwrap();
    let expected = tokio::fs::canonicalize(&shown).await.unwrap();
    assert!(result.contains(expected.to_str().unwrap()), "{result}");
}

#[tokio::test]
async fn expiry_stop_and_dropping_the_call_end_the_card() {
    for mode in ["expiry", "stop", "drop", "interrupt", "retire"] {
        let (terminal, mut events) = listener();
        let params = json!({"command": "test"});
        let mut call = Box::pin(terminal.ask(&params));
        let id = request(&mut call, &mut events).await;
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
                assert_eq!(terminal.cards.answer(7, "s", &id, true).await, "ended");
                assert_eq!(event(events.recv().await.unwrap(), "approval.closed"), id);
                continue;
            }
        }
        assert_eq!(terminal.cards.answer(7, "s", &id, true).await, "ended");
        assert!(matches!(call.await, Some(Answer::Ended)));
        assert_eq!(event(events.recv().await.unwrap(), "approval.closed"), id);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_stalled_or_cancelled_answer_cannot_leave_a_live_grant() {
    for cancel in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let guarded = crate::chat::tools_approval_tests::Guarded::new(home.path());
        let (terminal, mut events) = listener();
        let mut call = Box::pin(terminal.execute(json!({"command":guarded.command()})));
        let id = request(&mut call, &mut events).await;
        let mut reply = Box::pin(terminal.cards.answer(7, "s", &id, true));
        assert!(futures::poll!(&mut reply).is_pending());
        if cancel {
            drop(reply);
        } else {
            tokio::time::advance(CONFIRM_TIMEOUT).await;
            assert_eq!(reply.await, "ended");
        }
        let result = call.await.unwrap();
        assert!(result.contains("ended without a valid answer"), "{result}");
        assert!(guarded.untouched());
        assert_eq!(event(events.recv().await.unwrap(), "approval.closed"), id);
        assert_eq!(terminal.cards.answer(7, "s", &id, true).await, "ended");
    }
}

#[tokio::test]
async fn stopping_or_disconnecting_after_the_click_prevents_confirmation() {
    for mode in ["stop", "disconnect", "retire", "closed"] {
        let (terminal, mut events) = listener();
        let params = json!({"command":"test"});
        let mut call = Box::pin(terminal.ask(&params));
        let id = request(&mut call, &mut events).await;
        let mut reply = Box::pin(terminal.cards.answer(7, "s", &id, true));
        assert!(futures::poll!(&mut reply).is_pending());
        match mode {
            "stop" => terminal.stop.interrupt(None),
            "disconnect" => terminal.cards.disconnect(7),
            "retire" => terminal.generation.retire(),
            _ => events.close(),
        }
        assert!(matches!(call.await, Some(Answer::Ended)));
        assert_eq!(reply.await, "ended");
    }
}

#[test]
fn only_a_folder_on_a_drive_has_an_ordinary_windows_name() {
    let work = r"\\?\C:\Work";
    let same = |name: &str| Some(format!(r"\\?\{name}"));
    assert_eq!(ordinary_name(work, same).as_deref(), Some(r"C:\Work"));
    for folder in [r"\\?\UNC\host\share", r"\\?\Volume{a}\", r"C:\Work"] {
        assert_eq!(ordinary_name(folder, same), None);
    }
    assert_eq!(ordinary_name(r"\\?\C:\Work.", |_| Some(work.into())), None);
    assert_eq!(ordinary_name(work, |_| None), None);
}

#[cfg(windows)]
#[tokio::test]
async fn an_approved_windows_command_starts_in_the_folder_shown() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().to_str().unwrap().replace('\\', "/");
    let (terminal, mut events) = listener();
    // The first command needs an answer. The second prints where `cmd.exe` really runs.
    let params = json!({"command":"chmod 777 absent; cmd.exe //c cd", "workdir":folder});
    let shown = working_folder(&params).unwrap();
    assert!(!shown.starts_with(r"\\"), "{shown}");
    assert_eq!(card(&params).unwrap().1["folder"], shown.as_str());
    let mut call = Box::pin(terminal.execute(params));
    let id = request(&mut call, &mut events).await;
    let (status, result) = tokio::join!(terminal.cards.answer(7, "s", &id, true), call);
    assert_eq!(status, "allowed");
    let result = result.unwrap();
    assert!(result.contains(&shown), "{result}");

    // Windows drops the last dot of an ordinary name, so this folder has none to show.
    let dotted = format!(r"\\?\{shown}\dotted.");
    std::fs::create_dir(&dotted).unwrap();
    assert_eq!(working_folder(&json!({"workdir":dotted})), None);
    std::fs::remove_dir(&dotted).unwrap();
}

#[tokio::test]
async fn an_unavailable_card_is_not_a_user_refusal() {
    let (terminal, mut events) = listener();
    let params = json!({"command":"sudo test"});
    assert!(terminal.ask(&params).await.is_none());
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
    // An explicit path with backslashes still goes through the shared display check.
    let params = json!({"command":guarded.command(), "workdir":r"C:\Work"});
    let ToolError::ExecutionFailed(result) = terminal.execute(params).await.unwrap_err() else {
        panic!("expected an exact display error");
    };
    assert!(
        result.contains("cannot be shown to the user exactly"),
        "{result}"
    );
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
    let root = tempfile::tempdir().unwrap();
    let params = |name: &str| json!({"command":"test", "workdir":root.path().join(name)});
    assert!(card(&params("absent")).is_none());
    for name in ["café", "user@example.com"] {
        std::fs::create_dir(root.path().join(name)).unwrap();
        let params = params(name);
        let folder = working_folder(&params).unwrap();
        if name.is_ascii() {
            assert!(folder.is_ascii());
            assert_ne!(redact_approval_command(&folder), folder);
        } else {
            assert!(!folder.is_ascii());
            assert_eq!(redact_approval_command(&folder), folder);
        }
        assert!(card(&params).is_none());
    }
}
