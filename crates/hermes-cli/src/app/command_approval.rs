// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Asks the person at the terminal interface about a `terminal` command that needs approval.
//!
//! The question and the answer go through [`hermes_tools::gateway_approval`], as a chat's do: the
//! command is refused and kept as a pending request, an approval turns that request into a
//! one-use grant for exactly the same parameters, and the same call then runs again and uses it.
//! A chat needs a new turn for the last step. Here the call waits for the answer, so it can take
//! that step itself.
//!
//! Each call has a session key of its own, so calls that wait together do not refuse each other
//! and an answer cannot reach another call. What the engine denies outright, or cannot show word
//! for word, is refused without a question.

use std::sync::{Arc, Mutex, OnceLock};

use hermes_agent::InterruptController;
use hermes_core::sync::MutexExt;
use hermes_core::traits::tool_call_delegate_depth;
use hermes_core::{TerminalBackend, ToolError, ToolHandler, ToolSchema};
use hermes_environments::local::resolve_path;
use hermes_tools::approval::{approval_state_from_env, resolve_authority_from_env};
use hermes_tools::gateway_approval::{
    approve, clear, notify_with, GatewayApprovalBinding, Resolution, SessionGeneration, PENDING_TTL,
};
use hermes_tools::{TerminalHandler, ToolOverrides};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

/// The one user of a terminal interface.
const USER: &str = "terminal-interface";
const STOPPED: &str = "[stopped by the user before it finished]";
const REFUSED: &str = "The user did not allow this command and it was not executed. Do NOT retry, \
    rephrase, or achieve the same outcome via a different command.";

/// A `terminal` call that waits for an answer. Dropping it refuses the call.
pub(crate) struct ApprovalRequest {
    /// The call's exact parameters.
    pub(crate) params: Value,
    /// Where the command runs.
    pub(crate) folder: String,
    answer: oneshot::Sender<bool>,
}

impl ApprovalRequest {
    /// A request for `params`, and where its answer arrives: `true`, or an error once refused.
    pub(crate) fn new(params: Value, folder: String) -> (Self, oneshot::Receiver<bool>) {
        let (answer, answered) = oneshot::channel();
        let request = Self {
            params,
            folder,
            answer,
        };
        (request, answered)
    }

    pub(crate) fn allow_once(self) {
        let _ = self.answer.send(true);
    }

    /// Whether the call was stopped or has waited too long, so that no answer counts.
    pub(crate) fn is_abandoned(&self) -> bool {
        self.answer.is_closed()
    }
}

/// Where an app's `terminal` calls ask for approval.
#[derive(Clone)]
pub(crate) struct CommandApproval {
    backend: Arc<dyn TerminalBackend>,
    prompts: Arc<Mutex<Option<mpsc::UnboundedSender<ApprovalRequest>>>>,
}

impl CommandApproval {
    /// Asks nobody until [`Self::ask_through`] names a listener.
    pub(crate) fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self {
            backend,
            prompts: Arc::default(),
        }
    }

    /// Sends later requests to `prompts`. With `None`, commands that need approval are refused.
    pub(crate) fn ask_through(&self, prompts: Option<mpsc::UnboundedSender<ApprovalRequest>>) {
        *self.prompts.lock_or_recover() = prompts;
    }

    /// Whether someone is there to ask, and the user has not lifted approval.
    ///
    /// A sub-agent never asks: its call can wait on after its parent gave up on it, and would then
    /// run a command that nobody expects.
    pub(super) fn asks(&self) -> bool {
        self.prompts.lock_or_recover().is_some()
            && !approval_state_from_env().bypass_active
            && tool_call_delegate_depth().unwrap_or_default() == 0
    }

    /// The `terminal` tool that asks, for a session that `stop` ends.
    pub(super) fn overrides(&self, stop: &InterruptController) -> ToolOverrides {
        let terminal: Arc<dyn ToolHandler> = Arc::new(AskingTerminal {
            approval: self.clone(),
            stop: stop.clone(),
        });
        ToolOverrides::from([("terminal".to_string(), terminal)])
    }

    /// The folder that a call with `params` runs in, as the `terminal` tool picks it.
    fn folder(&self, params: &Value) -> String {
        let named = params.get("workdir").and_then(Value::as_str);
        if self.backend.is_local_backend() {
            let here = std::env::current_dir().unwrap_or_default();
            match named.map(resolve_path) {
                None => here.display().to_string(),
                Some(Ok(folder)) => here.join(folder).display().to_string(),
                // The command will not run either.
                Some(Err(_)) => named.unwrap_or_default().to_string(),
            }
        } else {
            named
                .unwrap_or("the default folder of a terminal that is not on this computer")
                .to_string()
        }
    }

    /// Whether the user allows a call with `params`. No listener, a dropped request and silence
    /// all refuse.
    async fn ask(&self, params: Value) -> bool {
        let folder = self.folder(&params);
        let (request, answered) = ApprovalRequest::new(params, folder);
        let sent = self
            .prompts
            .lock_or_recover()
            .as_ref()
            .is_some_and(|prompts| prompts.send(request).is_ok());
        sent && matches!(
            tokio::time::timeout(PENDING_TTL, answered).await,
            Ok(Ok(true))
        )
    }

    async fn run(&self, session_key: String, params: Value) -> Result<String, ToolError> {
        let _entry = PendingEntry(session_key.clone());
        let answer = Arc::new(OnceLock::new());
        let notify = {
            let asked = (self.clone(), params.clone());
            let (session_key, answer) = (session_key.clone(), Arc::clone(&answer));
            notify_with(move |_| {
                let (approval, params) = asked.clone();
                let (session_key, answer) = (session_key.clone(), Arc::clone(&answer));
                async move {
                    let allowed = approval.ask(params).await
                        && approve(&session_key, USER) == Resolution::Resolved;
                    let _ = answer.set(allowed);
                    allowed
                }
            })
        };
        let terminal = TerminalHandler::new(Arc::clone(&self.backend))
            // A binding alone counts the turn as attended, and commands that unattended turns
            // are denied, such as `git push`, would then run without a question.
            .with_authority(resolve_authority_from_env(false, false))
            .with_gateway_approval(GatewayApprovalBinding {
                session_key,
                user_id: USER.to_string(),
                generation: SessionGeneration::default(),
                notify,
            });
        let unasked = terminal.execute(params.clone()).await;
        match answer.get() {
            None => unasked,
            Some(true) => terminal.execute(params).await,
            // Not an error: repeated ones would make the registry block the tool for a while.
            Some(false) => Ok(REFUSED.to_string()),
        }
    }
}

/// Removes what a call left in the approval store, also when the call is stopped.
struct PendingEntry(String);

impl Drop for PendingEntry {
    fn drop(&mut self) {
        clear(&self.0);
    }
}

fn new_session_key() -> String {
    format!("{USER}:{}", uuid::Uuid::new_v4())
}

/// The `terminal` tool, asking where the registered one refuses.
struct AskingTerminal {
    approval: CommandApproval,
    stop: InterruptController,
}

#[async_trait::async_trait]
impl ToolHandler for AskingTerminal {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        tokio::select! {
            biased;
            () = self.stop.interrupted() => Ok(STOPPED.to_string()),
            done = self.approval.run(new_session_key(), params) => done,
        }
    }

    fn schema(&self) -> ToolSchema {
        TerminalHandler::new(Arc::clone(&self.approval.backend)).schema()
    }
}

#[cfg(test)]
#[path = "command_approval_tests.rs"]
mod tests;
