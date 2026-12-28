// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Keep an individual terminal call waiting for its one-use approval.

use std::sync::{Arc, OnceLock};

use hermes_core::{ToolError, ToolHandler};
use serde_json::Value;

use crate::gateway_approval::{
    approve, clear, notify_with, GatewayApprovalBinding, Resolution, SessionGeneration,
};
use crate::TerminalHandler;

/// A refusal is a tool result, so repeated refusals do not trip the registry's error limit.
pub const REFUSED: &str =
    "The user did not allow this command and it was not executed. Do NOT retry, \
    rephrase, or achieve the same outcome via a different command.";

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
    Fut: std::future::Future<Output = Option<bool>> + Send + 'static,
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
                let allowed = choice && approve(&key, user) == Resolution::Resolved;
                let _ = answer.set(allowed);
                allowed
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
        Some(true) => terminal.execute(params).await,
        Some(false) => Ok(REFUSED.to_string()),
    }
}

/// Removes what a call left in the approval store, also when the call is stopped.
struct PendingEntry(String);

impl Drop for PendingEntry {
    fn drop(&mut self) {
        clear(&self.0);
    }
}
