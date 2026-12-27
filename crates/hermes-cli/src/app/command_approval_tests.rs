// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::Duration;

use hermes_core::{AgentError, CommandOutput};
use hermes_tools::ToolRegistry;
use serde_json::json;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::app::bridge_stoppable_tools;

/// Needs approval.
const CONFIRM: &str = "chmod 777 no-such-fixture";

/// Records the commands that reach it and runs nothing.
#[derive(Default)]
struct Recorder {
    ran: Mutex<Vec<String>>,
}

impl Recorder {
    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl TerminalBackend for Recorder {
    async fn execute_command(
        &self,
        command: &str,
        _timeout: Option<u64>,
        _workdir: Option<&str>,
        _background: bool,
        _pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        self.ran.lock().unwrap().push(command.to_string());
        Ok(CommandOutput {
            exit_code: 0,
            stdout: format!("ran {command}"),
            stderr: String::new(),
        })
    }
    async fn read_file(
        &self,
        _path: &str,
        _offset: Option<u64>,
        _limit: Option<u64>,
    ) -> Result<String, AgentError> {
        unreachable!()
    }
    async fn write_file(&self, _path: &str, _content: &str) -> Result<(), AgentError> {
        unreachable!()
    }
    async fn file_exists(&self, _path: &str) -> Result<bool, AgentError> {
        unreachable!()
    }
    async fn poll_process(&self, _session_id: &str) -> Result<Value, AgentError> {
        Ok(json!({}))
    }
}

/// In the background, so a command that runs writes no verification evidence.
fn call(command: &str) -> Value {
    json!({"command": command, "background": true})
}

fn asking() -> (
    CommandApproval,
    Arc<Recorder>,
    UnboundedReceiver<ApprovalRequest>,
) {
    let backend = Arc::new(Recorder::default());
    let approval = CommandApproval::new(backend.clone());
    let (sender, requests) = mpsc::unbounded_channel();
    approval.ask_through(Some(sender));
    (approval, backend, requests)
}

fn error(result: Result<String, ToolError>) -> String {
    result.unwrap_err().to_string()
}

#[tokio::test]
async fn an_allowed_command_runs_once_and_the_next_one_asks_again() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::an_allowed_command_runs_once_and_the_next_one_asks_again",
    ) {
        return;
    }
    let (approval, backend, mut requests) = asking();
    let (output, ()) = tokio::join!(approval.run(new_session_key(), call(CONFIRM)), async {
        let request = requests.recv().await.unwrap();
        assert_eq!(request.params, call(CONFIRM));
        assert!(backend.ran().is_empty(), "ran before the answer");
        request.allow_once();
    });
    let output = output.unwrap();
    assert!(output.contains("ran chmod 777"), "{output}");
    assert_eq!(backend.ran(), [CONFIRM]);

    let (refused, ()) = tokio::join!(approval.run(new_session_key(), call(CONFIRM)), async {
        drop(requests.recv().await.unwrap());
    });
    let refused = error(refused);
    assert!(refused.contains("did not allow this command"), "{refused}");
    assert_eq!(backend.ran(), [CONFIRM]);
}

#[tokio::test]
async fn an_answer_reaches_only_its_own_call() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::an_answer_reaches_only_its_own_call",
    ) {
        return;
    }
    let (approval, backend, mut requests) = asking();
    let (first, second, ()) = tokio::join!(
        approval.run(new_session_key(), call(CONFIRM)),
        approval.run(new_session_key(), call(CONFIRM)),
        async {
            let first = requests.recv().await.unwrap();
            requests.recv().await.unwrap().allow_once();
            drop(first);
        }
    );
    assert!(error(first).contains("did not allow this command"));
    assert!(second.is_ok());
    assert_eq!(backend.ran(), [CONFIRM]);
}

#[tokio::test(start_paused = true)]
async fn silence_refuses_and_a_late_answer_changes_nothing() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::silence_refuses_and_a_late_answer_changes_nothing",
    ) {
        return;
    }
    let (approval, backend, mut requests) = asking();
    let start = tokio::time::Instant::now();
    let refused = error(approval.run(new_session_key(), call(CONFIRM)).await);
    assert!(refused.contains("did not allow this command"), "{refused}");
    let waited = start.elapsed();
    assert!(
        waited >= PENDING_TTL && waited < PENDING_TTL + Duration::from_secs(1),
        "{waited:?}"
    );

    let late = requests.recv().await.unwrap();
    assert!(late.is_abandoned());
    let (next, ()) = tokio::join!(approval.run(new_session_key(), call(CONFIRM)), async {
        let next = requests.recv().await.unwrap();
        assert!(!next.is_abandoned());
        late.allow_once();
        drop(next);
    });
    assert!(next.is_err());
    assert!(backend.ran().is_empty());
}

#[tokio::test]
async fn a_closed_interface_refuses() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::a_closed_interface_refuses",
    ) {
        return;
    }
    let (approval, backend, requests) = asking();
    drop(requests);
    let refused = error(approval.run(new_session_key(), call(CONFIRM)).await);
    assert!(refused.contains("did not allow this command"), "{refused}");
    // The listener left after the call had looked for one.
    approval.ask_through(None);
    let refused = error(approval.run(new_session_key(), call(CONFIRM)).await);
    assert!(refused.contains("did not allow this command"), "{refused}");
    assert!(backend.ran().is_empty());
}

#[tokio::test]
async fn what_the_engine_denies_or_cannot_show_is_refused_unasked() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::what_the_engine_denies_or_cannot_show_is_refused_unasked",
    ) {
        return;
    }
    let (approval, backend, mut requests) = asking();
    for (command, reason) in [
        ("wipefs no-such-fixture", "denied by security policy"),
        // Denied to an unattended turn, as this interface's turns are.
        ("git push origin main", "denied by security policy"),
        ("chmod 777 no\\such", "cannot be shown to the user"),
        ("chmod 777 café", "cannot be shown to the user"),
    ] {
        let refused = error(approval.run(new_session_key(), call(command)).await);
        assert!(refused.contains(reason), "{command}: {refused}");
        assert_eq!(
            requests.try_recv().err(),
            Some(TryRecvError::Empty),
            "{command}"
        );
    }
    assert!(backend.ran().is_empty());

    assert!(approval
        .run(new_session_key(), call("echo hello"))
        .await
        .is_ok());
    assert_eq!(requests.try_recv().err(), Some(TryRecvError::Empty));
    assert_eq!(backend.ran(), ["echo hello"]);
}

#[tokio::test]
async fn a_call_that_is_dropped_whilst_it_waits_leaves_nothing_pending() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::a_call_that_is_dropped_whilst_it_waits_leaves_nothing_pending",
    ) {
        return;
    }
    let (approval, backend, mut requests) = asking();
    let key = new_session_key();
    let pending = || hermes_tools::gateway_approval::pending_request_id(&key, USER);
    let mut waiting = Box::pin(approval.run(key.clone(), call(CONFIRM)));
    tokio::select! {
        biased;
        _ = &mut waiting => panic!("ran without an answer"),
        request = requests.recv() => assert!(request.is_some()),
    }
    assert!(pending().is_ok());
    drop(waiting);
    assert_eq!(pending(), Err(Resolution::NothingPending));
    assert!(backend.ran().is_empty());
}

#[test]
fn the_folder_is_the_one_the_tool_uses() {
    let (approval, _backend, _requests) = asking();
    let remote = "the default folder of a terminal that is not on this computer";
    assert_eq!(approval.folder(&json!({"workdir": "/srv"})), "/srv");
    assert_eq!(approval.folder(&json!({"workdir": ["/srv"]})), remote);

    let config = hermes_config::GatewayConfig::default();
    let local = CommandApproval::new(crate::terminal_backend::build_terminal_backend(&config));
    let here = std::env::current_dir().unwrap().display().to_string();
    assert_eq!(local.folder(&json!({})), here);
}

#[test]
fn a_sub_agent_does_not_ask() {
    use hermes_core::traits::with_tool_call_delegate_depth;
    let (approval, _backend, _requests) = asking();
    assert!(approval.asks());
    assert!(with_tool_call_delegate_depth(0, || approval.asks()));
    assert!(!with_tool_call_delegate_depth(1, || approval.asks()));
}

/// Runs `CONFIRM` through the bridged terminal, as a turn does.
fn bridged_run(
    approval: &CommandApproval,
    backend: &Arc<Recorder>,
    stop: &InterruptController,
) -> tokio::task::JoinHandle<String> {
    let tools = ToolRegistry::new();
    let terminal = TerminalHandler::new(backend.clone());
    let schema = terminal.schema();
    tools.register(
        "terminal",
        "terminal",
        schema.clone(),
        Arc::new(terminal),
        Arc::new(|| true),
        Vec::new(),
        true,
        "",
        "",
        None,
    );
    let bridged = bridge_stoppable_tools(&tools, &[schema], stop, approval);
    tokio::spawn(async move {
        let entry = bridged.get("terminal").expect("terminal offered");
        match (entry.handler)(call(CONFIRM)) {
            Ok(output) => output,
            Err(error) => error.to_string(),
        }
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_asks_and_a_stop_withdraws_the_question() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::a_turn_asks_and_a_stop_withdraws_the_question",
    ) {
        return;
    }
    let (approval, backend, mut requests) = asking();
    let stop = InterruptController::new();
    let turn = bridged_run(&approval, &backend, &stop);
    requests.recv().await.unwrap().allow_once();
    let output = turn.await.unwrap();
    assert!(output.contains("ran chmod 777"), "{output}");
    assert_eq!(backend.ran(), [CONFIRM]);

    let turn = bridged_run(&approval, &backend, &stop);
    let request = requests.recv().await.unwrap();
    stop.interrupt(None);
    let output = turn.await.unwrap();
    assert!(output.contains("stopped by the user"), "{output}");
    assert!(request.is_abandoned());
    request.allow_once();
    assert_eq!(backend.ran(), [CONFIRM]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_turn_with_nobody_to_ask_or_nothing_to_ask_uses_the_stock_terminal() {
    if !crate::isolated_test_profile::enter(
        "app::command_approval::tests::a_turn_with_nobody_to_ask_or_nothing_to_ask_uses_the_stock_terminal",
    ) {
        return;
    }
    let (approval, backend, _requests) = asking();
    let stop = InterruptController::new();
    approval.ask_through(None);
    let turn = bridged_run(&approval, &backend, &stop);
    let output = turn.await.unwrap();
    assert!(output.contains("Silence is not consent"), "{output}");
    assert!(backend.ran().is_empty());

    // The user lifted approval for this process.
    let (sender, mut requests) = mpsc::unbounded_channel();
    approval.ask_through(Some(sender));
    std::env::set_var("HERMES_YOLO_MODE", "1");
    std::env::set_var("HERMES_EXEC_ASK", "1");
    let turn = bridged_run(&approval, &backend, &stop);
    let output = turn.await.unwrap();
    assert!(output.contains("ran chmod 777"), "{output}");
    assert_eq!(backend.ran(), [CONFIRM]);
    assert_eq!(requests.try_recv().err(), Some(TryRecvError::Empty));
}

#[test]
fn the_asking_terminal_keeps_the_stock_schema() {
    let (approval, backend, _requests) = asking();
    let overrides = approval.overrides(&InterruptController::new());
    let stock = TerminalHandler::new(backend).schema();
    assert_eq!(overrides["terminal"].schema(), stock);
}
