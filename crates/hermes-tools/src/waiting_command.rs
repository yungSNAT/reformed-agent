// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Keep an individual terminal call waiting for its one-use approval.

use std::sync::{Arc, OnceLock};

use hermes_core::{ToolError, ToolHandler};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::gateway_approval::{
    approve, clear, notify_with, GatewayApprovalBinding, Resolution, SessionGeneration,
};
use crate::TerminalHandler;

/// A refusal is a tool result, so repeated refusals do not trip the registry's error limit.
pub const REFUSED: &str =
    "The user did not allow this command and it was not executed. Do NOT retry, \
    rephrase, or achieve the same outcome via a different command.";

const ENDED: &str = "The approval request ended without a valid answer. The command was not executed. Do NOT retry.";

/// A one-use decision about the original call. A desktop reply needs confirmation
/// that the grant was still valid, not just that the click reached the gateway.
pub enum Answer {
    /// The user declined.
    Deny,
    /// The desktop also supplies the confirmation channel and the resolved
    /// directory it showed. Neither comes from the client's answer.
    Once(Option<(oneshot::Sender<()>, String)>),
    /// The request was withdrawn, timed out or lost its original context.
    Ended,
}

impl Answer {
    fn resolve(self, key: &str, user: &str) -> Result<Option<String>, &'static str> {
        match self {
            Self::Deny => Err(REFUSED),
            Self::Ended => Err(ENDED),
            Self::Once(confirmation) => {
                if approve(key, user) != Resolution::Resolved {
                    return Err(if confirmation.is_some() {
                        ENDED
                    } else {
                        REFUSED
                    });
                }
                // A lost reply withdraws the grant before the terminal can consume it.
                if let Some((tx, folder)) = confirmation {
                    tx.send(()).map_err(|()| ENDED)?;
                    return Ok(Some(folder));
                }
                Ok(None)
            }
        }
    }
}

/// The caller supplies a fresh key for each call, including concurrent calls in one turn.
/// The callback only gets a question after the command policy and display checks pass.
/// Never accept replacement parameters from an answer.
/// Return None when the question could not be shown, preserving the gateway error.
pub async fn execute_waiting<Fut>(
    terminal: TerminalHandler,
    session_key: String,
    user: &'static str,
    generation: SessionGeneration,
    params: Value,
    ask: impl Fn() -> Fut + Send + Sync + 'static,
) -> Result<String, ToolError>
where
    Fut: std::future::Future<Output = Option<Answer>> + Send + 'static,
{
    let _entry = PendingEntry(session_key.clone());
    let answer = Arc::new(OnceLock::new());
    let notify = {
        let (key, answer) = (session_key.clone(), Arc::clone(&answer));
        notify_with(move |_| {
            let asked = ask();
            let (key, answer) = (key.clone(), Arc::clone(&answer));
            async move {
                let Some(choice) = asked.await else {
                    return false;
                };
                let decision = choice.resolve(&key, user);
                let approved = decision.is_ok();
                let _ = answer.set(decision);
                approved
            }
        })
    };
    let terminal = terminal.with_gateway_approval(GatewayApprovalBinding {
        session_key,
        user_id: user.to_string(),
        generation,
        notify,
    });
    let unasked = terminal.execute(params.clone()).await;
    match answer.get() {
        None => unasked,
        Some(Ok(folder)) => terminal.execute_in(params, folder.as_deref()).await,
        Some(Err(reason)) => Ok((*reason).to_owned()),
    }
}

/// Removes what a call left in the approval store, also when the call is stopped.
struct PendingEntry(String);

impl Drop for PendingEntry {
    fn drop(&mut self) {
        clear(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_approval::pending_request_id;

    #[test]
    fn a_missing_grant_cannot_confirm_an_answer() {
        let key = "test:waiting-command-no-request";
        let (tx, mut rx) = oneshot::channel();
        let answer = Answer::Once(Some((tx, "/shown".to_owned())));
        assert_eq!(answer.resolve(key, "desktop"), Err(ENDED));
        assert_eq!(rx.try_recv(), Err(oneshot::error::TryRecvError::Closed));
        assert_eq!(Answer::Once(None).resolve(key, "terminal"), Err(REFUSED));
    }

    /// A call whose request ended says so. One stopped whilst it waits leaves nothing to approve.
    #[tokio::test]
    async fn an_ended_or_stopped_call_leaves_nothing_to_approve() {
        let key = "test:waiting-command-ended";
        let asked = Arc::new(tokio::sync::Notify::new());
        for ended in [true, false] {
            let seen = Arc::clone(&asked);
            let backend = hermes_environments::LocalBackend::new(10, 8192);
            let mut call = Box::pin(execute_waiting(
                TerminalHandler::new(Arc::new(backend)),
                key.to_owned(),
                "desktop",
                SessionGeneration::default(),
                serde_json::json!({"command": "chmod 777 absent"}),
                move || {
                    let seen = Arc::clone(&seen);
                    async move {
                        if !ended {
                            seen.notify_one();
                            std::future::pending::<()>().await;
                        }
                        Some(Answer::Ended)
                    }
                },
            ));
            if ended {
                assert_eq!(call.await.unwrap(), ENDED);
            } else {
                tokio::select! {
                    _ = &mut call => panic!("expected a waiting call"),
                    () = asked.notified() => {}
                }
                assert!(pending_request_id(key, "desktop").is_ok());
                drop(call);
            }
            assert_eq!(approve(key, "desktop"), Resolution::NothingPending);
        }
    }
}
