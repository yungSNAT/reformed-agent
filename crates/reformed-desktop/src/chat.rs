//! Pure conversation state model for Reformed Agent Desktop (D3b).
//!
//! Independent of egui and gateway transport details so every lifecycle, replay,
//! streaming and submission invariant is deterministic and unit-testable.

use std::collections::VecDeque;

/// Maximum messages retained in the visible transcript before the oldest is evicted.
pub const MAX_TRANSCRIPT_MESSAGES: usize = 200;
const MAX_COMPLETED_ADMISSIONS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageStatus {
    Streaming,
    Complete,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: String,
    pub role: Role,
    pub content: String,
    pub status: MessageStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionLifecycle {
    Disconnected,
    CreatingSession {
        run: u64,
        epoch: String,
        request_id: String,
    },
    Replaying {
        run: u64,
        session_id: String,
        epoch: String,
        request_id: String,
    },
    Ready {
        run: u64,
        session_id: String,
        epoch: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitState {
    Idle,
    Submitting {
        op_id: String,
        run: u64,
        session_id: String,
        epoch: String,
        prompt: String,
    },
    Streaming {
        op_id: String,
        run: u64,
        session_id: String,
        epoch: String,
        prompt: String,
    },
    Uncertain {
        op_id: String,
        session_id: String,
        epoch: String,
        prompt: String,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitRejected {
    NotReady,
    InFlight,
    UncertainOutcome,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    Timeout(String),
    Transport(String),
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitReceipt {
    pub terminal: bool,
    pub failed: bool,
    pub error: Option<String>,
}

/// Off-paint gateway command emitted by a pure state transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEffect {
    CreateSession {
        run: u64,
        epoch: String,
        request_id: String,
    },
    ReplayEvents {
        run: u64,
        session_id: String,
        epoch: String,
        last_seen: u64,
        request_id: String,
    },
    SubmitPrompt {
        run: u64,
        session_id: String,
        epoch: String,
        op_id: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEvent {
    pub run: u64,
    pub session_id: Option<String>,
    pub seq: Option<u64>,
    pub replay_epoch: Option<String>,
    pub kind: GatewayEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayEventKind {
    MessageStart {
        turn_id: Option<String>,
        admission_id: Option<String>,
    },
    MessageDelta {
        turn_id: Option<String>,
        admission_id: Option<String>,
        text: String,
    },
    MessageComplete {
        turn_id: Option<String>,
        admission_id: Option<String>,
        text: String,
        status: String,
        error: Option<String>,
    },
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayBatch {
    pub events: Vec<GatewayEvent>,
    pub latest_seq: u64,
    pub truncated: bool,
    pub epoch: Option<String>,
}

/// Read-only view of the conversation state for the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSnapshot {
    pub lifecycle: SessionLifecycle,
    pub submit: SubmitState,
    pub transcript: Vec<ChatMessage>,
    pub last_seq: u64,
    pub last_error: Option<String>,
    pub confirmed_seq: u64,
    pub confirmed_prompt: Option<String>,
}

impl ChatSnapshot {
    pub fn can_submit(&self) -> bool {
        can_submit_pair(&self.lifecycle, &self.submit)
    }
}

fn can_submit_pair(lifecycle: &SessionLifecycle, submit: &SubmitState) -> bool {
    matches!(lifecycle, SessionLifecycle::Ready { .. })
        && matches!(submit, SubmitState::Idle | SubmitState::Failed { .. })
}

#[derive(Debug, Clone)]
pub struct ChatState {
    lifecycle: SessionLifecycle,
    active_run: u64,
    known_session: Option<(String, String)>,
    last_seq: u64,
    transcript: VecDeque<ChatMessage>,
    max_messages: usize,
    active_assistant_id: Option<String>,
    completed_admissions: VecDeque<String>,
    composer: String,
    submit: SubmitState,
    last_error: Option<String>,
    id_prefix: String,
    next_id: u64,
    confirmed_seq: u64,
    confirmed_prompt: Option<String>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self::with_max_messages(MAX_TRANSCRIPT_MESSAGES)
    }
}

impl ChatState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_messages(max_messages: usize) -> Self {
        Self {
            lifecycle: SessionLifecycle::Disconnected,
            active_run: 0,
            known_session: None,
            last_seq: 0,
            transcript: VecDeque::new(),
            max_messages: max_messages.max(1),
            active_assistant_id: None,
            completed_admissions: VecDeque::new(),
            composer: String::new(),
            submit: SubmitState::Idle,
            last_error: None,
            id_prefix: "desktop".to_owned(),
            next_id: 0,
            confirmed_seq: 0,
            confirmed_prompt: None,
        }
    }

    pub fn with_id_prefix(mut self, prefix: String) -> Self {
        if !prefix.is_empty() {
            self.id_prefix = prefix;
        }
        self
    }

    pub fn lifecycle(&self) -> &SessionLifecycle {
        &self.lifecycle
    }

    pub fn submit_state(&self) -> &SubmitState {
        &self.submit
    }

    pub fn session_id(&self) -> Option<&str> {
        self.known_session.as_ref().map(|(id, _)| id.as_str())
    }

    pub fn replay_epoch(&self) -> Option<&str> {
        self.known_session.as_ref().map(|(_, epoch)| epoch.as_str())
    }

    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    pub fn transcript(&self) -> &VecDeque<ChatMessage> {
        &self.transcript
    }

    pub fn composer(&self) -> &str {
        &self.composer
    }

    pub fn set_composer(&mut self, text: impl Into<String>) {
        self.composer = text.into();
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn can_submit(&self) -> bool {
        can_submit_pair(&self.lifecycle, &self.submit)
    }

    pub fn snapshot(&self) -> ChatSnapshot {
        ChatSnapshot {
            lifecycle: self.lifecycle.clone(),
            submit: self.submit.clone(),
            transcript: self.transcript.iter().cloned().collect(),
            last_seq: self.last_seq,
            last_error: self.last_error.clone(),
            confirmed_seq: self.confirmed_seq,
            confirmed_prompt: self.confirmed_prompt.clone(),
        }
    }

    fn alloc_id(&mut self, tag: &str) -> String {
        self.next_id += 1;
        format!("{}-{tag}-{:016x}", self.id_prefix, self.next_id)
    }

    /// Handles a gateway connection for `run` with `epoch`.
    ///
    /// Enforces Invariants A (one active create), B (reconnect != create) and epoch invalidation.
    pub fn on_connected(&mut self, run: u64, epoch: String) -> Option<ChatEffect> {
        if run == 0 || run < self.active_run {
            return None;
        }
        match &self.lifecycle {
            SessionLifecycle::CreatingSession {
                run: cur_run,
                epoch: cur_epoch,
                ..
            }
            | SessionLifecycle::Replaying {
                run: cur_run,
                epoch: cur_epoch,
                ..
            }
            | SessionLifecycle::Ready {
                run: cur_run,
                epoch: cur_epoch,
                ..
            } if *cur_run == run && *cur_epoch == epoch => return None,
            _ => {}
        }

        self.active_run = run;
        self.last_error = None;

        if let Some((session_id, known_epoch)) = self.known_session.clone() {
            if known_epoch == epoch {
                self.mark_stale_run_submission_uncertain(
                    run,
                    "Connection changed before reply was confirmed.".to_owned(),
                );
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
            self.invalidate_for_new_epoch();
        }

        let request_id = self.alloc_id("crt");
        self.lifecycle = SessionLifecycle::CreatingSession {
            run,
            epoch: epoch.clone(),
            request_id: request_id.clone(),
        };
        Some(ChatEffect::CreateSession {
            run,
            epoch,
            request_id,
        })
    }

    fn invalidate_for_new_epoch(&mut self) {
        self.known_session = None;
        self.last_seq = 0;
        self.transcript.clear();
        self.active_assistant_id = None;
        self.completed_admissions.clear();
        self.submit = SubmitState::Idle;
    }

    fn mark_stale_run_submission_uncertain(&mut self, new_run: u64, reason: String) {
        let next = match &self.submit {
            SubmitState::Submitting {
                op_id,
                run,
                session_id,
                epoch,
                prompt,
            }
            | SubmitState::Streaming {
                op_id,
                run,
                session_id,
                epoch,
                prompt,
            } if *run != new_run => Some(SubmitState::Uncertain {
                op_id: op_id.clone(),
                session_id: session_id.clone(),
                epoch: epoch.clone(),
                prompt: prompt.clone(),
                reason,
            }),
            _ => None,
        };
        if let Some(uncertain) = next {
            self.submit = uncertain;
        }
    }

    /// Handles a transport disconnect for `run`. Retains session, cursor and transcript for
    /// same-epoch recovery and marks any in-flight submission as uncertain.
    pub fn on_disconnected(&mut self, run: u64, reason: String) {
        if run == 0 || run != self.active_run {
            return;
        }
        self.lifecycle = SessionLifecycle::Disconnected;
        self.last_error = Some(reason.clone());
        self.mark_stale_run_submission_uncertain(0, reason);
    }

    /// Applies the result of `session.create` only if `(run, epoch, request_id)` still owns it.
    pub fn on_session_created(
        &mut self,
        run: u64,
        epoch: &str,
        request_id: &str,
        result: Result<String, String>,
    ) -> bool {
        let owns = matches!(
            &self.lifecycle,
            SessionLifecycle::CreatingSession {
                run: r,
                epoch: e,
                request_id: rid,
            } if *r == run && e == epoch && rid == request_id
        );
        if !owns {
            return false;
        }
        match result {
            Ok(session_id) => {
                self.known_session = Some((session_id.clone(), epoch.to_owned()));
                self.last_seq = 0;
                self.lifecycle = SessionLifecycle::Ready {
                    run,
                    session_id,
                    epoch: epoch.to_owned(),
                };
                self.last_error = None;
            }
            Err(reason) => {
                self.lifecycle = SessionLifecycle::Disconnected;
                self.last_error = Some(reason);
            }
        }
        true
    }

    /// Applies the result of `session.events.since` only if `(run, session_id, epoch, request_id)`
    /// still owns it. May return a fresh `CreateSession` effect if the gateway reported a new epoch.
    pub fn on_replay_result(
        &mut self,
        run: u64,
        session_id: &str,
        epoch: &str,
        request_id: &str,
        result: Result<ReplayBatch, String>,
    ) -> Option<ChatEffect> {
        let owns = matches!(
            &self.lifecycle,
            SessionLifecycle::Replaying {
                run: r,
                session_id: sid,
                epoch: e,
                request_id: rid,
            } if *r == run && sid == session_id && e == epoch && rid == request_id
        );
        if !owns {
            return None;
        }
        match result {
            Err(reason) => {
                self.lifecycle = SessionLifecycle::Disconnected;
                self.last_error = Some(reason);
                None
            }
            Ok(mut batch) => {
                if let Some(batch_epoch) = batch.epoch.as_deref().filter(|e| !e.is_empty()) {
                    if batch_epoch != epoch {
                        let new_epoch = batch_epoch.to_owned();
                        self.invalidate_for_new_epoch();
                        let new_req = self.alloc_id("crt");
                        self.lifecycle = SessionLifecycle::CreatingSession {
                            run,
                            epoch: new_epoch.clone(),
                            request_id: new_req.clone(),
                        };
                        return Some(ChatEffect::CreateSession {
                            run,
                            epoch: new_epoch,
                            request_id: new_req,
                        });
                    }
                }

                batch.events.sort_by_key(|ev| ev.seq.unwrap_or(u64::MAX));
                if batch.truncated {
                    let id = self.alloc_id("sys");
                    self.push_message(ChatMessage {
                        id,
                        role: Role::System,
                        content: "Some earlier events were missed during reconnect.".to_owned(),
                        status: MessageStatus::Complete,
                    });
                    if let Some(first_seq) = batch.events.iter().filter_map(|e| e.seq).min() {
                        if first_seq > self.last_seq + 1 {
                            self.last_seq = first_seq - 1;
                        }
                    } else if batch.latest_seq > self.last_seq {
                        self.last_seq = batch.latest_seq;
                    }
                }

                for mut ev in batch.events {
                    if let Some(seq) = ev.seq {
                        if seq > self.last_seq + 1 {
                            self.lifecycle = SessionLifecycle::Disconnected;
                            self.last_error = Some(format!(
                                "Replay gap: expected event {}, got {seq}.",
                                self.last_seq + 1
                            ));
                            return None;
                        }
                    }
                    ev.run = run;
                    if ev.session_id.is_none() {
                        ev.session_id = Some(session_id.to_owned());
                    }
                    self.apply_contiguous_event(ev, false);
                }

                self.lifecycle = SessionLifecycle::Ready {
                    run,
                    session_id: session_id.to_owned(),
                    epoch: epoch.to_owned(),
                };
                self.last_error = None;
                None
            }
        }
    }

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

    fn apply_contiguous_event(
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

    fn push_message(&mut self, message: ChatMessage) {
        while self.transcript.len() >= self.max_messages {
            self.transcript.pop_front();
        }
        self.transcript.push_back(message);
    }
}
