//! `session/close`: the editor is done with one session but keeps running.
//!
//! The session leaves the manager, so later prompts for it are refused, its
//! running turn is interrupted as by `session/cancel`, and the close answers
//! once that turn has ended (or after [`TURN_WAIT`]). Closing a session that
//! does not exist, or is already closed, succeeds.

use std::time::Duration;

use serde_json::json;

use super::{param_str_any, params_obj, HermesAcpHandler};
use crate::protocol::{AcpRequest, AcpResponse, SessionCapabilities};

/// The session capabilities `initialize` advertises, `close` among them.
pub(super) const SESSION_CAPABILITIES: SessionCapabilities = SessionCapabilities {
    close: true,
    fork: true,
    list: true,
    resume: true,
};

/// How long a close waits for the session's interrupted turn to end.
const TURN_WAIT: Duration = Duration::from_secs(10);

impl HermesAcpHandler {
    pub(super) async fn close_session(&self, request: AcpRequest) -> AcpResponse {
        self.close_session_within(request, TURN_WAIT).await
    }

    async fn close_session_within(&self, request: AcpRequest, limit: Duration) -> AcpResponse {
        let session_id = params_obj(&request.params)
            .and_then(|p| param_str_any(p, &["sessionId", "session_id"]));
        let Some(session_id) = session_id else {
            return AcpResponse::error(
                request.id,
                -32602,
                "Missing session_id/sessionId for session/close",
            );
        };
        let Some(state) = self.session_manager.close_session(session_id) else {
            return AcpResponse::success(request.id, json!({}));
        };
        if state.turn_seq.is_some() {
            if let Some(executor) = &self.prompt_executor {
                executor.cancel_prompt(&state);
            }
            if !self
                .session_manager
                .wait_closed_turn(session_id, limit)
                .await
            {
                tracing::warn!("ACP session {} still busy on close", session_id);
            }
        }
        tracing::info!("Closed ACP session {}", session_id);
        AcpResponse::success(request.id, json!({}))
    }
}

#[cfg(test)]
mod tests;
