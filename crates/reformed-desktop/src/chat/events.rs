//! Event application, streaming and submission transitions for [`ChatState`].

use super::types::{
    ChatEffect, ChatMessage, GatewayEvent, GatewayEventKind, MessageStatus, Role, SessionLifecycle,
    SubmitError, SubmitReceipt, SubmitRejected, SubmitState, MAX_COMPLETED_ADMISSIONS,
};
use super::ChatState;

impl ChatState {
    /// Initiates a prompt submission, enforcing Invariant D independently of UI state.
    pub fn submit(&mut self) -> Result<ChatEffect, SubmitRejected> {
        let (run, session_id, epoch) = match &self.lifecycle {
            SessionLifecycle::Ready {
                run,
                session_id,
                epoch,
            } => (*run, session_id.clone(), epoch.clone()),
            _ => return Err(SubmitRejected::NotReady),
        };
        match &self.submit {
            SubmitState::Idle | SubmitState::Failed { .. } => {}
            SubmitState::Submitting { .. } | SubmitState::Streaming { .. } => {
                return Err(SubmitRejected::InFlight);
            }
            SubmitState::Uncertain { .. } => return Err(SubmitRejected::UncertainOutcome),
        }
        let prompt = self.composer.clone();
        if prompt.trim().is_empty() {
            return Err(SubmitRejected::Empty);
        }
        let op_id = self.alloc_id("sub");
        self.last_error = None;
        self.submit = SubmitState::Submitting {
            op_id: op_id.clone(),
            run,
            session_id: session_id.clone(),
            epoch: epoch.clone(),
            prompt: prompt.clone(),
        };
        Ok(ChatEffect::SubmitPrompt {
            run,
            session_id,
            epoch,
            op_id,
            text: prompt,
        })
    }

    /// Explicitly resolves an uncertain submission back to `Idle` whilst keeping the composer draft.
    pub fn resolve_uncertainty(&mut self) {
        if matches!(self.submit, SubmitState::Uncertain { .. }) {
            self.submit = SubmitState::Idle;
        }
    }

    /// Applies the result of `prompt.submit` only if `(run, session_id, epoch, op_id)` still owns it.
    pub fn on_submit_result(
        &mut self,
        run: u64,
        session_id: &str,
        epoch: &str,
        op_id: &str,
        result: Result<SubmitReceipt, SubmitError>,
    ) -> bool {
        if run == 0 || run != self.active_run {
            return false;
        }
        if !matches!(&self.known_session, Some((sid, ep)) if sid == session_id && ep == epoch) {
            return false;
        }
        let prompt = match &self.submit {
            SubmitState::Submitting {
                op_id: cur,
                session_id: sid,
                epoch: ep,
                prompt,
                ..
            }
            | SubmitState::Streaming {
                op_id: cur,
                session_id: sid,
                epoch: ep,
                prompt,
                ..
            }
            | SubmitState::Uncertain {
                op_id: cur,
                session_id: sid,
                epoch: ep,
                prompt,
                ..
            } if cur == op_id && sid == session_id && ep == epoch => prompt.clone(),
            _ => return false,
        };

        match result {
            Ok(receipt) => {
                self.confirm_submitted_prompt(op_id, &prompt);
                if receipt.terminal {
                    if receipt.failed {
                        let reason = receipt
                            .error
                            .unwrap_or_else(|| "The turn failed.".to_owned());
                        self.last_error = Some(reason.clone());
                        self.submit = SubmitState::Failed { reason };
                    } else {
                        self.submit = SubmitState::Idle;
                    }
                } else if !matches!(self.submit, SubmitState::Streaming { .. }) {
                    self.submit = SubmitState::Streaming {
                        op_id: op_id.to_owned(),
                        run,
                        session_id: session_id.to_owned(),
                        epoch: epoch.to_owned(),
                        prompt,
                    };
                }
            }
            Err(SubmitError::Timeout(reason) | SubmitError::Transport(reason)) => {
                self.last_error = Some(reason.clone());
                self.submit = SubmitState::Uncertain {
                    op_id: op_id.to_owned(),
                    session_id: session_id.to_owned(),
                    epoch: epoch.to_owned(),
                    prompt,
                    reason,
                };
            }
            Err(SubmitError::Rejected(reason)) => {
                self.last_error = Some(reason.clone());
                self.submit = SubmitState::Failed { reason };
            }
        }
        true
    }

    /// Processes a live gateway event, enforcing run/session/epoch ownership, deduplication
    /// and gap detection (requesting replay from `last_seq` on any gap).
    pub fn on_event(&mut self, event: GatewayEvent) -> Option<ChatEffect> {
        self.apply_contiguous_event(event, true)
    }

    pub(super) fn apply_contiguous_event(
        &mut self,
        event: GatewayEvent,
        allow_gap_replay: bool,
    ) -> Option<ChatEffect> {
        if event.run == 0 || event.run != self.active_run {
            return None;
        }
        let (active_session, active_epoch) = self.known_session.as_ref()?;
        if event.session_id.as_deref() != Some(active_session.as_str()) {
            return None;
        }
        if let Some(ev_epoch) = event.replay_epoch.as_deref().filter(|e| !e.is_empty()) {
            if ev_epoch != active_epoch {
                return None;
            }
        }

        if let Some(seq) = event.seq {
            if seq <= self.last_seq {
                return None;
            }
            if seq > self.last_seq + 1 {
                if !allow_gap_replay || matches!(self.lifecycle, SessionLifecycle::Replaying { .. })
                {
                    return None;
                }
                let session_id = active_session.clone();
                let epoch = active_epoch.clone();
                let run = self.active_run;
                let request_id = self.alloc_id("rpl");
                self.lifecycle = SessionLifecycle::Replaying {
                    run,
                    session_id: session_id.clone(),
                    epoch: epoch.clone(),
                    request_id: request_id.clone(),
                };
                return Some(ChatEffect::ReplayEvents {
                    run,
                    session_id,
                    epoch,
                    last_seen: self.last_seq,
                    request_id,
                });
            }
        }

        self.apply_event_kind(event.kind, event.seq);
        if let Some(seq) = event.seq {
            self.last_seq = seq;
        }
        None
    }

    fn apply_event_kind(&mut self, kind: GatewayEventKind, seq: Option<u64>) {
        match kind {
            GatewayEventKind::MessageStart {
                turn_id,
                admission_id,
            } => {
                self.promote_pending_submission(admission_id.as_deref());
                let msg_id = admission_id
                    .or(turn_id)
                    .unwrap_or_else(|| format!("assistant-{}", seq.unwrap_or(0)));
                self.ensure_assistant_message(&msg_id);
                self.active_assistant_id = Some(msg_id);
            }
            GatewayEventKind::MessageDelta {
                turn_id,
                admission_id,
                text,
            } => {
                self.promote_pending_submission(admission_id.as_deref());
                let msg_id = admission_id
                    .or(turn_id)
                    .or_else(|| self.active_assistant_id.clone())
                    .unwrap_or_else(|| format!("assistant-{}", seq.unwrap_or(0)));
                let msg = self.ensure_assistant_message(&msg_id);
                msg.content.push_str(&text);
                self.active_assistant_id = Some(msg_id);
            }
            GatewayEventKind::MessageComplete {
                turn_id,
                admission_id,
                text,
                status,
                error,
            } => {
                let is_completed_prior = admission_id
                    .as_deref()
                    .is_some_and(|aid| self.completed_admissions.iter().any(|c| c == aid));
                self.promote_pending_submission(admission_id.as_deref());
                let msg_id = admission_id
                    .clone()
                    .or(turn_id)
                    .or_else(|| self.active_assistant_id.clone())
                    .unwrap_or_else(|| format!("assistant-{}", seq.unwrap_or(0)));
                if let Some(aid) = admission_id {
                    self.record_completed_admission(aid);
                }
                if status == "complete" {
                    let msg = self.ensure_assistant_message(&msg_id);
                    if msg.content.is_empty() && !text.is_empty() {
                        msg.content = text;
                    }
                    msg.status = MessageStatus::Complete;
                    self.active_assistant_id = None;
                    if !is_completed_prior {
                        self.submit = SubmitState::Idle;
                        self.last_error = None;
                    }
                } else {
                    if let Some(msg) = self.transcript.iter_mut().find(|m| m.id == msg_id) {
                        if msg.content.is_empty() && !text.is_empty() {
                            msg.content = text;
                        }
                        msg.status = MessageStatus::Failed;
                    }
                    let reason = error.unwrap_or_else(|| format!("Turn ended with {status}."));
                    let err_id = self.alloc_id("err");
                    self.push_message(ChatMessage {
                        id: err_id,
                        role: Role::Error,
                        content: reason.clone(),
                        status: MessageStatus::Failed,
                    });
                    self.active_assistant_id = None;
                    if !is_completed_prior {
                        self.last_error = Some(reason.clone());
                        self.submit = SubmitState::Failed { reason };
                    }
                }
            }
            GatewayEventKind::Other => {}
        }
    }

    fn record_completed_admission(&mut self, admission_id: String) {
        if self.completed_admissions.iter().any(|c| c == &admission_id) {
            return;
        }
        while self.completed_admissions.len() >= MAX_COMPLETED_ADMISSIONS {
            self.completed_admissions.pop_front();
        }
        self.completed_admissions.push_back(admission_id);
    }

    fn promote_pending_submission(&mut self, event_admission_id: Option<&str>) {
        if let Some(aid) = event_admission_id {
            if self.completed_admissions.iter().any(|c| c == aid) {
                return;
            }
        }
        let promoted = match &self.submit {
            SubmitState::Submitting {
                op_id,
                session_id,
                epoch,
                prompt,
                ..
            }
            | SubmitState::Uncertain {
                op_id,
                session_id,
                epoch,
                prompt,
                ..
            } => Some((
                op_id.clone(),
                session_id.clone(),
                epoch.clone(),
                prompt.clone(),
            )),
            _ => None,
        };
        if let Some((op_id, session_id, epoch, prompt)) = promoted {
            self.confirm_submitted_prompt(&op_id, &prompt);
            self.submit = SubmitState::Streaming {
                op_id,
                run: self.active_run,
                session_id,
                epoch,
                prompt,
            };
        }
    }

    fn confirm_submitted_prompt(&mut self, op_id: &str, prompt: &str) {
        let user_id = format!("user-{op_id}");
        if !self.transcript.iter().any(|m| m.id == user_id) {
            self.push_message(ChatMessage {
                id: user_id,
                role: Role::User,
                content: prompt.to_owned(),
                status: MessageStatus::Complete,
            });
        }
        if self.composer == prompt {
            self.composer.clear();
        }
        self.confirmed_seq += 1;
        self.confirmed_prompt = Some(prompt.to_owned());
    }

    fn ensure_assistant_message(&mut self, id: &str) -> &mut ChatMessage {
        if let Some(pos) = self.transcript.iter().position(|m| m.id == id) {
            return &mut self.transcript[pos];
        }
        self.push_message(ChatMessage {
            id: id.to_owned(),
            role: Role::Assistant,
            content: String::new(),
            status: MessageStatus::Streaming,
        });
        self.transcript.back_mut().expect("message was just pushed")
    }

    pub(super) fn push_message(&mut self, message: ChatMessage) {
        while self.transcript.len() >= self.max_messages {
            self.transcript.pop_front();
        }
        self.transcript.push_back(message);
    }
}
