// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Reads a `session.resume` reply about one recorded submission. Every field is untrusted: a
//! reply that disagrees with the record about its session, submission, admission or gateway
//! epoch confirms nothing.

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use crate::markdown::MAX_INPUT_BYTES;
use crate::rpc::RpcClient;
use crate::rpc::RpcError;
use crate::sessions;
use crate::sessions::SessionHistory;
use crate::so_far;

use super::READ_ERROR;
use super::RESUME_ERROR;
use super::RecoveryNotice;
use super::TurnRecord;

const UNKNOWN: &str = "The app could not tell whether your last message arrived. A tool may already have run. \
                       Check the chat before you send the message again.";
const INTERRUPTED: &str = "The previous reply was interrupted. A tool may already have run.";
const FAILED: &str = "The previous reply failed. A tool may already have run.";
const UNSAVED: &str = "The previous reply finished but was not saved.";

const SESSION_NOT_FOUND: i64 = 4001;

/// A turn that still runs on the gateway this window is connected to.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Running {
    pub(super) admission_id: String,
    /// It still waits behind another client's turn.
    pub(super) queued: bool,
}

/// What the gateway says about a recorded turn.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Finished and saved: nothing to show.
    Settled,
    /// Finished, but the reply was not saved; the gateway's retained reply when it has one.
    Unsaved(Option<String>),
    Failed,
    /// Admitted but unfinished when the window closed.
    Interrupted {
        prompt: String,
        running: Option<Running>,
    },
    /// The gateway cannot say whether the turn was delivered.
    Unknown,
    /// The gateway did not answer, or answered about something else.
    Unconfirmed,
    /// The saved record could not be read safely.
    Unreadable,
}

impl Outcome {
    pub(super) fn running(&self) -> Option<&Running> {
        match self {
            Self::Interrupted {
                running: Some(run), ..
            } => Some(run),
            _ => None,
        }
    }

    pub(super) fn is_settled(&self) -> bool {
        matches!(self, Self::Settled | Self::Unsaved(_) | Self::Failed)
    }

    pub(super) fn is_unverified(&self) -> bool {
        matches!(self, Self::Unconfirmed | Self::Unreadable)
    }
}

/// The fixed message for an outcome; `None` shows nothing.
fn wording(outcome: &Outcome) -> Option<&'static str> {
    match outcome {
        // Its chat shows a reply that still runs.
        Outcome::Settled
        | Outcome::Interrupted {
            running: Some(_), ..
        } => None,
        Outcome::Unsaved(_) => Some(UNSAVED),
        Outcome::Failed => Some(FAILED),
        Outcome::Interrupted { .. } => Some(INTERRUPTED),
        Outcome::Unknown => Some(UNKNOWN),
        Outcome::Unconfirmed => Some(RESUME_ERROR),
        Outcome::Unreadable => Some(READ_ERROR),
    }
}

pub(super) fn notice_for(outcome: Outcome) -> Option<RecoveryNotice> {
    let message = wording(&outcome)?;
    let (prompt, reply) = match outcome {
        Outcome::Unsaved(reply) => (None, reply),
        Outcome::Interrupted { prompt, .. } => (Some(prompt), None),
        _ => (None, None),
    };
    Some(RecoveryNotice {
        message: message.to_owned(),
        prompt,
        reply,
    })
}

#[derive(Deserialize)]
struct Snapshot {
    session_id: String,
    replay_epoch: String,
    pending: Vec<Admission>,
    submission: Option<Receipt>,
}

#[derive(Deserialize)]
struct Receipt {
    input_id: String,
    admission_id: String,
    #[serde(rename = "ref")]
    reference: SessionRef,
    status: String,
    outcome: Option<String>,
    error: Option<String>,
    unsaved_reply: Option<String>,
}

#[derive(Deserialize)]
struct SessionRef {
    session_id: String,
}

#[derive(Deserialize)]
struct Admission {
    admission_id: String,
    input_id: Option<String>,
    status: String,
    text: String,
}

/// Retrieves a recorded turn and, if available, the start of the reply.
pub(super) async fn resume(
    client: &RpcClient,
    record: &TurnRecord,
) -> (Outcome, Option<SessionHistory>) {
    let params = json!({
        "session_id": record.session_id,
        "submission_id": record.submission_id,
    });
    let reply = client.request::<Value>("session.resume", params).await;
    // This app's message can wait behind the reply to another one.
    let from_start = match &reply {
        Ok(chat) => so_far::with_start(client, &record.session_id, chat).await,
        Err(_) => None,
    };
    let (outcome, history) = classify(record, reply, client.replay_epoch());
    let from_start =
        from_start.and_then(|chat| sessions::parse_session_history(&record.session_id, chat).ok());
    let history = history.map(|shown| {
        let mut chat = from_start.unwrap_or(shown);
        chat.recovered_admission_id = outcome.running().map(|run| run.admission_id.clone());
        chat
    });
    (outcome, history)
}

/// Classifies a `session.resume` reply for `record` on a connection announcing `epoch`, with the
/// session history for a running turn or an interrupted turn saved before a restart.
pub(super) fn classify(
    record: &TurnRecord,
    reply: Result<Value, RpcError>,
    epoch: &str,
) -> (Outcome, Option<SessionHistory>) {
    let value = match reply {
        Ok(value) => value,
        // The gateway holds neither the session nor a saved row of it, so it can never confirm
        // this turn. Any other failure may pass.
        Err(RpcError::Rpc { code, message })
            if code == SESSION_NOT_FOUND && message == "session_not_found" =>
        {
            return (Outcome::Unknown, None);
        }
        Err(_) => return (Outcome::Unconfirmed, None),
    };
    let outcome = Snapshot::deserialize(&value).map_or(Outcome::Unconfirmed, |snapshot| {
        snapshot.assess(record, epoch)
    });
    let history = match &outcome {
        Outcome::Interrupted { running, .. } => {
            sessions::parse_session_history(&record.session_id, value)
                .ok()
                .filter(|history| {
                    running.is_some() || (!history.running && !history.messages.is_empty())
                })
        }
        _ => None,
    };
    (outcome, history)
}

impl Snapshot {
    fn assess(mut self, record: &TurnRecord, epoch: &str) -> Outcome {
        let Some(admission) = self.matching_admission(record, epoch) else {
            return Outcome::Unconfirmed;
        };
        let same_gateway = record.gateway_epoch.as_deref() == Some(self.replay_epoch.as_str());
        let terminal = self
            .submission
            .filter(|_| same_gateway && admission.is_none())
            .and_then(Receipt::terminal);
        if let Some(outcome) = terminal {
            return outcome;
        }
        match admission {
            Some(found) if matches!(found.status.as_str(), "unknown" | "queued" | "started") => {
                found.interrupted(same_gateway)
            }
            _ => Outcome::Unknown,
        }
    }

    /// At most one pending admission for this submission, in this session on this gateway, and
    /// a receipt that agrees with both. `None` when anything disagrees.
    fn matching_admission(
        &mut self,
        record: &TurnRecord,
        epoch: &str,
    ) -> Option<Option<Admission>> {
        let ours = Some(record.submission_id.as_str());
        let mut matching = self
            .pending
            .drain(..)
            .filter(|admission| admission.input_id.as_deref() == ours);
        let admission = matching.next();
        let duplicated = matching.next().is_some();
        let receipt_conflicts = self
            .submission
            .as_ref()
            .is_some_and(|receipt| receipt.conflicts(record, admission.as_ref()));
        let agrees = self.session_id == record.session_id && self.replay_epoch == epoch;
        (agrees && !duplicated && !receipt_conflicts).then_some(admission)
    }
}

impl Receipt {
    fn conflicts(&self, record: &TurnRecord, admission: Option<&Admission>) -> bool {
        self.input_id != record.submission_id
            || self.reference.session_id != record.session_id
            || self.admission_id.is_empty()
            || admission.is_some_and(|found| found.admission_id != self.admission_id)
    }

    fn terminal(self) -> Option<Outcome> {
        if self.status != "terminal" {
            return None;
        }
        match self.outcome.as_deref() {
            Some("completed") if self.error.as_deref() == Some("reply_not_saved") => {
                let reply = self.unsaved_reply.filter(|text| !text.is_empty());
                Some(Outcome::Unsaved(reply.map(bounded)))
            }
            Some("completed") => Some(Outcome::Settled),
            Some("failed") => Some(Outcome::Failed),
            _ => None,
        }
    }
}

impl Admission {
    /// Only an admission still queued or started on the same gateway is rejoined.
    fn interrupted(self, same_gateway: bool) -> Outcome {
        let active = same_gateway && self.status != "unknown" && !self.admission_id.is_empty();
        let running = active.then_some(Running {
            admission_id: self.admission_id,
            queued: self.status == "queued",
        });
        Outcome::Interrupted {
            prompt: bounded(self.text),
            running,
        }
    }
}

fn bounded(text: String) -> String {
    sessions::bound_utf8(&text, MAX_INPUT_BYTES).to_owned()
}

#[cfg(test)]
#[path = "assess_tests.rs"]
mod tests;
