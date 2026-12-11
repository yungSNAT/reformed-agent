//! Gateway session-control primitives.
//!
//! These helpers model the Python gateway's active-session guard without
//! coupling platform adapters to a concrete Rust agent implementation.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::commands::should_bypass_active_session;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionSource {
    pub platform: String,
    pub chat_id: String,
    pub chat_type: String,
    pub user_id: Option<String>,
    pub thread_id: Option<String>,
    pub scope_id: Option<String>,
    pub guild_id: Option<String>,
}

impl SessionSource {
    pub fn new(
        platform: impl Into<String>,
        chat_id: impl Into<String>,
        chat_type: impl Into<String>,
    ) -> Self {
        Self {
            platform: platform.into(),
            chat_id: chat_id.into(),
            chat_type: chat_type.into(),
            user_id: None,
            thread_id: None,
            scope_id: None,
            guild_id: None,
        }
    }

    pub fn with_user(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    pub fn with_thread(mut self, thread_id: impl Into<String>) -> Self {
        self.thread_id = Some(thread_id.into());
        self
    }

    pub fn with_scope(mut self, scope_id: impl Into<String>) -> Self {
        let scope_id = scope_id.into();
        self.guild_id = Some(scope_id.clone());
        self.scope_id = Some(scope_id);
        self
    }

    pub fn with_guild_id(self, guild_id: impl Into<String>) -> Self {
        self.with_scope(guild_id)
    }

    pub fn scope_id(&self) -> Option<&str> {
        self.scope_id
            .as_deref()
            .or(self.guild_id.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

pub fn build_session_key(source: &SessionSource) -> String {
    let mut parts = vec![source.platform.trim(), source.chat_id.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect::<Vec<_>>();
    if let Some(scope_id) = source.scope_id() {
        parts.insert(1, scope_id.to_string());
    }
    if let Some(thread_id) = source
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(thread_id.to_string());
    }
    parts.join(":")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    Text,
    Image,
    File,
    Voice,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MessageEvent {
    pub text: String,
    pub message_type: MessageType,
    pub source: SessionSource,
    pub message_id: Option<String>,
    pub metadata: BTreeMap<String, Value>,
}

impl MessageEvent {
    pub fn text(text: impl Into<String>, source: SessionSource) -> Self {
        Self {
            text: text.into(),
            message_type: MessageType::Text,
            source,
            message_id: None,
            metadata: BTreeMap::new(),
        }
    }

    pub fn is_command(&self) -> bool {
        self.text.trim_start().starts_with('/')
    }

    pub fn get_command(&self) -> Option<String> {
        command_name_from_text(&self.text)
    }

    pub fn get_command_args(&self) -> String {
        let trimmed = self.text.trim_start();
        if !trimmed.starts_with('/') {
            return self.text.clone();
        }
        trimmed
            .split_once(char::is_whitespace)
            .map(|(_, args)| args.trim().to_string())
            .unwrap_or_default()
    }
}

pub fn command_name_from_text(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    let token = trimmed.strip_prefix('/')?.split_whitespace().next()?;
    let command = token.split('@').next().unwrap_or(token).trim();
    if command.is_empty() {
        Some(String::new())
    } else {
        Some(command.to_ascii_lowercase().replace('-', "_"))
    }
}

pub fn event_bypasses_active_session(event: &MessageEvent) -> bool {
    event
        .get_command()
        .as_deref()
        .is_some_and(|command| should_bypass_active_session(Some(command)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessingOutcome {
    Success,
    Failure,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyInputMode {
    Queue,
    Interrupt,
    Steer,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentActivitySummary {
    pub api_call_count: Option<u32>,
    pub max_iterations: Option<u32>,
    pub current_tool: Option<String>,
    pub elapsed: Option<Duration>,
    pub seconds_since_activity: Option<f64>,
}

pub trait ActiveSessionControl: Send + Sync {
    fn interrupt(&self, _message: &str) {}
    /// Interrupt for a message that redirects the turn: returns the steer the turn accepted
    /// but has not delivered, instead of dropping it as a stop does.
    fn redirect(&self, message: &str) -> Option<String> {
        self.interrupt(message);
        None
    }
    fn steer(&self, _message: &str) -> bool {
        false
    }
    /// Steer text the turn accepted but never delivered, taken once the turn has ended.
    fn take_steer(&self) -> Option<String> {
        None
    }
    fn activity_summary(&self) -> Option<AgentActivitySummary> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusyMessageDecision {
    pub handled: bool,
    pub queued: bool,
    pub interrupted: bool,
    pub steered: bool,
    pub ack: Option<String>,
}

impl BusyMessageDecision {
    fn ignored() -> Self {
        Self {
            handled: false,
            queued: false,
            interrupted: false,
            steered: false,
            ack: None,
        }
    }
}

#[derive(Clone)]
struct ActiveSession {
    control: Option<Arc<dyn ActiveSessionControl>>,
    started_at: Instant,
    /// The last message passed to the turn as a steer: a leftover goes out as it would have.
    steered: Option<MessageEvent>,
}

/// Per-session exclusive fence permit held across an active turn drain or `/compress`.
#[derive(Debug)]
pub struct SessionFencePermit {
    session_key: String,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

impl SessionFencePermit {
    pub fn session_key(&self) -> &str {
        &self.session_key
    }
}

/// Waiter returned when a session fence permit is currently held without an active turn
/// (for example during `/compress` or a drain handoff window).
#[derive(Debug)]
pub struct SessionFenceWaiter {
    session_key: String,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl SessionFenceWaiter {
    pub async fn wait(self) -> SessionFencePermit {
        let guard = self.lock.lock_owned().await;
        SessionFencePermit {
            session_key: self.session_key,
            _guard: guard,
        }
    }
}

/// Result of attempting to admit an agent turn under `BusySessionCoordinator`.
#[derive(Debug)]
pub enum TurnAdmission {
    /// Active turn was already running; input was handled (queued/steered/interrupted).
    Handled(BusyMessageDecision),
    /// Fence permit acquired. When `swapped_event` is `Some`, leftover pending work was
    /// popped ahead of the incoming event (which was pushed behind it) and `active` is
    /// left unset so the outer drain replays `swapped_event` under the acquired permit.
    Acquired {
        permit: SessionFencePermit,
        swapped_event: Option<Box<MessageEvent>>,
    },
    /// Permit is held while inactive (e.g. `/compress` or drain handoff); caller must
    /// wait outside the coordinator lock, revalidate generation, then retry with the permit.
    Contended(SessionFenceWaiter),
}

pub struct BusySessionCoordinator {
    active: HashMap<String, ActiveSession>,
    pending: HashMap<String, VecDeque<MessageEvent>>,
    busy_ack_ts: HashMap<String, Instant>,
    session_locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    ack_cooldown: Duration,
}

impl Default for BusySessionCoordinator {
    fn default() -> Self {
        Self::new(Duration::from_secs(30))
    }
}

impl BusySessionCoordinator {
    pub fn new(ack_cooldown: Duration) -> Self {
        Self {
            active: HashMap::new(),
            pending: HashMap::new(),
            busy_ack_ts: HashMap::new(),
            session_locks: HashMap::new(),
            ack_cooldown,
        }
    }

    fn session_lock(&mut self, session_key: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.session_locks
                .entry(session_key.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    pub fn mark_active_at(
        &mut self,
        session_key: impl Into<String>,
        control: Option<Arc<dyn ActiveSessionControl>>,
        now: Instant,
    ) {
        self.active.insert(
            session_key.into(),
            ActiveSession {
                control,
                started_at: now,
                steered: None,
            },
        );
    }

    pub fn mark_active(
        &mut self,
        session_key: impl Into<String>,
        control: Option<Arc<dyn ActiveSessionControl>>,
    ) {
        self.mark_active_at(session_key, control, Instant::now());
    }

    /// Clear active state after a turn completes or is cancelled, moving any undelivered
    /// steer to the front of `pending` without popping the queue.
    pub fn complete_active(&mut self, session_key: &str, _outcome: ProcessingOutcome) {
        // A steer accepted after the turn's last tool result was never delivered: it becomes
        // the next turn, ahead of anything queued meanwhile, as upstream sends it.
        if let Some(ActiveSession {
            control: Some(control),
            steered: Some(mut event),
            ..
        }) = self.active.remove(session_key)
        {
            if let Some(text) = control.take_steer() {
                event.text = text;
                self.pending
                    .entry(session_key.to_string())
                    .or_default()
                    .push_front(event);
            }
        }
        self.busy_ack_ts.remove(session_key);
    }

    /// Pop the next pending message (leftover steer first, then FIFO) for `session_key`.
    pub fn pop_next_pending(&mut self, session_key: &str) -> Option<MessageEvent> {
        self.pop_pending(session_key)
    }

    pub fn finish(
        &mut self,
        session_key: &str,
        outcome: ProcessingOutcome,
    ) -> Option<MessageEvent> {
        self.complete_active(session_key, outcome);
        self.pop_pending(session_key)
    }

    /// Atomically claim the per-session fence for `/compress` only when inactive and idle.
    pub fn try_claim_compress(&mut self, session_key: &str) -> Option<SessionFencePermit> {
        if self.is_active(session_key) || self.pending_len(session_key) > 0 {
            return None;
        }
        let guard = self.session_lock(session_key).try_lock_owned().ok()?;
        Some(SessionFencePermit {
            session_key: session_key.to_string(),
            _guard: guard,
        })
    }

    /// Atomically handle active input or claim the per-session turn fence.
    /// Never queues behind compression or overwrites active state.
    pub fn try_enter_turn(
        &mut self,
        session_key: &str,
        event: MessageEvent,
        mode: BusyInputMode,
    ) -> TurnAdmission {
        if self.is_active(session_key) {
            let decision = self.handle_active_input_at(session_key, event, mode, Instant::now());
            return TurnAdmission::Handled(decision);
        }
        let lock = self.session_lock(session_key);
        match lock.clone().try_lock_owned() {
            Ok(guard) => {
                let permit = SessionFencePermit {
                    session_key: session_key.to_string(),
                    _guard: guard,
                };
                self.acquire_with_permit(permit, event)
            }
            Err(_) => TurnAdmission::Contended(SessionFenceWaiter {
                session_key: session_key.to_string(),
                lock,
            }),
        }
    }

    /// Enter a turn using a permit acquired after waiting outside the coordinator lock.
    pub fn enter_turn_with_permit(
        &mut self,
        permit: SessionFencePermit,
        event: MessageEvent,
        mode: BusyInputMode,
    ) -> TurnAdmission {
        let key = permit.session_key().to_string();
        if self.is_active(&key) {
            drop(permit);
            let decision = self.handle_active_input_at(&key, event, mode, Instant::now());
            return TurnAdmission::Handled(decision);
        }
        self.acquire_with_permit(permit, event)
    }

    /// Mark an outer-drain same-key replay active without reacquiring its owned permit
    /// and without pushing it behind remaining queued messages.
    pub fn enter_owned_turn_with_permit(
        &mut self,
        permit: SessionFencePermit,
        event: MessageEvent,
        mode: BusyInputMode,
    ) -> TurnAdmission {
        let key = permit.session_key().to_string();
        if self.is_active(&key) {
            drop(permit);
            let decision = self.handle_active_input_at(&key, event, mode, Instant::now());
            return TurnAdmission::Handled(decision);
        }
        self.mark_active(key, None);
        TurnAdmission::Acquired {
            permit,
            swapped_event: None,
        }
    }

    fn acquire_with_permit(
        &mut self,
        permit: SessionFencePermit,
        event: MessageEvent,
    ) -> TurnAdmission {
        let key = permit.session_key().to_string();
        if self.pending_len(&key) > 0 {
            self.queue_event(&key, event);
            let swapped_event = self.pop_pending(&key).map(Box::new);
            TurnAdmission::Acquired {
                permit,
                swapped_event,
            }
        } else {
            self.mark_active(key, None);
            TurnAdmission::Acquired {
                permit,
                swapped_event: None,
            }
        }
    }

    pub fn reset_session(&mut self, session_key: &str) -> Option<MessageEvent> {
        self.active.remove(session_key);
        self.busy_ack_ts.remove(session_key);
        if self
            .session_locks
            .get(session_key)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            self.session_locks.remove(session_key);
        }
        self.pending
            .remove(session_key)
            .and_then(|mut queue| queue.pop_front())
    }

    pub fn is_active(&self, session_key: &str) -> bool {
        self.active.contains_key(session_key)
    }

    pub fn attach_control(
        &mut self,
        session_key: &str,
        control: Arc<dyn ActiveSessionControl>,
    ) -> bool {
        let Some(active) = self.active.get_mut(session_key) else {
            return false;
        };
        active.control = Some(control);
        true
    }

    pub fn interrupt_active(&mut self, session_key: &str, message: &str) -> bool {
        let Some(active) = self.active.get(session_key) else {
            return false;
        };
        let Some(control) = active.control.as_ref() else {
            return false;
        };
        control.interrupt(message);
        true
    }

    pub fn pending(&self, session_key: &str) -> Option<&MessageEvent> {
        self.pending
            .get(session_key)
            .and_then(|queue| queue.front())
    }

    pub fn pending_len(&self, session_key: &str) -> usize {
        self.pending
            .get(session_key)
            .map(VecDeque::len)
            .unwrap_or(0)
    }

    pub fn queue_message(&mut self, session_key: &str, event: MessageEvent) {
        self.queue_event(session_key, event);
    }

    fn pop_pending(&mut self, session_key: &str) -> Option<MessageEvent> {
        let queue = self.pending.get_mut(session_key)?;
        let event = queue.pop_front();
        if queue.is_empty() {
            self.pending.remove(session_key);
        }
        event
    }

    fn should_ack_at(&mut self, session_key: &str, now: Instant) -> bool {
        let should = self
            .busy_ack_ts
            .get(session_key)
            .map(|last| now.duration_since(*last) >= self.ack_cooldown)
            .unwrap_or(true);
        if should {
            self.busy_ack_ts.insert(session_key.to_string(), now);
        }
        should
    }

    fn queue_event(&mut self, session_key: &str, event: MessageEvent) {
        self.pending
            .entry(session_key.to_string())
            .or_default()
            .push_back(event);
    }

    pub fn handle_busy_message_at(
        &mut self,
        session_key: &str,
        event: MessageEvent,
        mode: BusyInputMode,
        now: Instant,
    ) -> BusyMessageDecision {
        if event_bypasses_active_session(&event) {
            return BusyMessageDecision::ignored();
        }
        self.handle_active_input_at(session_key, event, mode, now)
    }

    fn queue_with_ack(
        &mut self,
        session_key: &str,
        event: MessageEvent,
        now: Instant,
    ) -> BusyMessageDecision {
        self.queue_event(session_key, event);
        BusyMessageDecision {
            handled: true,
            queued: true,
            interrupted: false,
            steered: false,
            ack: self.should_ack_at(session_key, now).then(|| {
                "Queued for the next turn. I will respond once the current task finishes."
                    .to_string()
            }),
        }
    }

    fn handle_interrupt_input(
        &mut self,
        session_key: &str,
        active: &ActiveSession,
        event: MessageEvent,
        now: Instant,
    ) -> BusyMessageDecision {
        let Some(control) = active.control.as_ref() else {
            return self.queue_with_ack(session_key, event, now);
        };
        // This message redirects the turn rather than stopping it: a steer the
        // turn has not delivered runs first, as upstream keeps it.
        if let (Some(text), Some(mut steered)) =
            (control.redirect(&event.text), active.steered.clone())
        {
            steered.text = text;
            self.pending
                .entry(session_key.to_string())
                .or_default()
                .push_front(steered);
        }
        self.queue_event(session_key, event);
        BusyMessageDecision {
            handled: true,
            queued: true,
            interrupted: true,
            steered: false,
            ack: self
                .should_ack_at(session_key, now)
                .then(|| interrupt_ack(active.started_at, active.control.as_deref(), now)),
        }
    }

    fn handle_active_input_at(
        &mut self,
        session_key: &str,
        event: MessageEvent,
        mode: BusyInputMode,
        now: Instant,
    ) -> BusyMessageDecision {
        let Some(active) = self.active.get(session_key).cloned() else {
            return BusyMessageDecision::ignored();
        };
        match mode {
            BusyInputMode::Queue => self.queue_with_ack(session_key, event, now),
            BusyInputMode::Interrupt => {
                self.handle_interrupt_input(session_key, &active, event, now)
            }
            BusyInputMode::Steer => {
                let steered = active
                    .control
                    .as_ref()
                    .is_some_and(|control| control.steer(&event.text));
                if !steered {
                    return self.queue_with_ack(session_key, event, now);
                }
                if let Some(active) = self.active.get_mut(session_key) {
                    active.steered = Some(event);
                }
                BusyMessageDecision {
                    handled: true,
                    queued: false,
                    interrupted: false,
                    steered: true,
                    ack: self
                        .should_ack_at(session_key, now)
                        .then(|| "Steered the running task with your latest message.".to_string()),
                }
            }
        }
    }

    pub fn handle_busy_message(
        &mut self,
        session_key: &str,
        event: MessageEvent,
        mode: BusyInputMode,
    ) -> BusyMessageDecision {
        self.handle_busy_message_at(session_key, event, mode, Instant::now())
    }
}

fn interrupt_ack(
    started_at: Instant,
    control: Option<&dyn ActiveSessionControl>,
    now: Instant,
) -> String {
    let mut text = "Interrupting current task with your latest message.".to_string();
    let elapsed = now.duration_since(started_at);
    if elapsed >= Duration::from_secs(60) {
        text.push_str(&format!(" Running for {} min.", elapsed.as_secs() / 60));
    }
    if let Some(summary) = control.and_then(|control| control.activity_summary()) {
        if let (Some(done), Some(max)) = (summary.api_call_count, summary.max_iterations) {
            text.push_str(&format!(" Progress: {done}/{max}."));
        }
        if let Some(tool) = summary.current_tool.filter(|s| !s.trim().is_empty()) {
            text.push_str(&format!(" Current tool: {tool}."));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn source(thread_id: &str) -> SessionSource {
        SessionSource::new("telegram", "-1001", "group").with_thread(thread_id)
    }

    fn event(text: &str, thread_id: &str) -> MessageEvent {
        MessageEvent::text(text, source(thread_id))
    }

    fn image_event(path: &str, thread_id: &str) -> MessageEvent {
        let mut event = MessageEvent::text("see image", source(thread_id));
        event.message_type = MessageType::Image;
        event
            .metadata
            .insert("media_path".to_string(), Value::String(path.to_string()));
        event
    }

    #[test]
    fn session_keys_preserve_distinct_topics() {
        assert_eq!(build_session_key(&source("10")), "telegram:-1001:10");
        assert_ne!(
            build_session_key(&source("10")),
            build_session_key(&source("11"))
        );
    }

    #[test]
    fn session_source_scope_id_is_canonical_and_guild_id_is_alias() {
        let scoped = SessionSource::new("relay", "C1", "channel").with_scope("T1");
        assert_eq!(scoped.scope_id.as_deref(), Some("T1"));
        assert_eq!(scoped.guild_id.as_deref(), Some("T1"));
        assert_eq!(scoped.scope_id(), Some("T1"));
        assert_eq!(build_session_key(&scoped), "relay:T1:C1");

        let legacy = SessionSource::new("relay", "C1", "channel").with_guild_id("G1");
        assert_eq!(legacy.scope_id.as_deref(), Some("G1"));
        assert_eq!(legacy.guild_id.as_deref(), Some("G1"));
        assert_eq!(build_session_key(&legacy), "relay:G1:C1");
    }

    #[test]
    fn command_parsing_strips_bot_suffix_and_lowercases() {
        let event = event("/RESET@TigerNanoBot now", "10");
        assert!(event.is_command());
        assert_eq!(event.get_command().as_deref(), Some("reset"));
        assert_eq!(event.get_command_args(), "now");
        assert_eq!(
            command_name_from_text("/reload-mcp").as_deref(),
            Some("reload_mcp")
        );
        assert_eq!(
            command_name_from_text("/path/to/file.py").as_deref(),
            Some("path/to/file.py")
        );
    }

    #[test]
    fn bypass_only_recognized_commands() {
        assert!(event_bypasses_active_session(&event("/stop", "10")));
        assert!(event_bypasses_active_session(&event("/model claude", "10")));
        assert!(event_bypasses_active_session(&event("/reload-mcp", "10")));
        assert!(!event_bypasses_active_session(&event("/foobar", "10")));
        assert!(!event_bypasses_active_session(&event(
            "/path/to/file.py",
            "10"
        )));
    }

    #[derive(Default)]
    struct MockControl {
        interrupts: Mutex<Vec<String>>,
        steer_accepts: bool,
        leftover_steer: Mutex<Option<String>>,
    }

    impl ActiveSessionControl for MockControl {
        fn interrupt(&self, message: &str) {
            self.interrupts.lock().unwrap().push(message.to_string());
            // As `InterruptController::interrupt` does, an interrupt drops a pending steer.
            self.leftover_steer.lock().unwrap().take();
        }

        fn redirect(&self, message: &str) -> Option<String> {
            self.interrupts.lock().unwrap().push(message.to_string());
            self.leftover_steer.lock().unwrap().take()
        }

        fn steer(&self, _message: &str) -> bool {
            self.steer_accepts
        }

        fn take_steer(&self) -> Option<String> {
            self.leftover_steer.lock().unwrap().take()
        }

        fn activity_summary(&self) -> Option<AgentActivitySummary> {
            Some(AgentActivitySummary {
                api_call_count: Some(21),
                max_iterations: Some(60),
                current_tool: Some("terminal".to_string()),
                elapsed: None,
                seconds_since_activity: Some(0.5),
            })
        }
    }

    #[test]
    fn a_steer_the_turn_never_delivered_becomes_the_next_turn() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let control = Arc::new(MockControl {
            steer_accepts: true,
            ..MockControl::default()
        });
        coord.mark_active(&key, Some(control.clone()));
        let steered =
            coord.handle_busy_message(&key, event("use tabs", "10"), BusyInputMode::Steer);
        assert!(steered.steered);
        coord.handle_busy_message(&key, event("queued", "10"), BusyInputMode::Queue);
        // The turn ended before its next tool result, so the agent still holds the steer.
        *control.leftover_steer.lock().unwrap() = Some("use tabs".to_string());

        let next = coord.finish(&key, ProcessingOutcome::Success).unwrap();
        assert_eq!(next.text, "use tabs");
        assert_eq!(next.source, source("10"));
        assert_eq!(coord.pending(&key).unwrap().text, "queued");
        assert!(control.leftover_steer.lock().unwrap().is_none());
    }

    #[test]
    fn a_message_that_interrupts_keeps_a_steer_the_turn_never_delivered() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let control = Arc::new(MockControl {
            steer_accepts: true,
            ..MockControl::default()
        });
        coord.mark_active(&key, Some(control.clone()));
        coord.handle_busy_message(&key, event("use tabs", "10"), BusyInputMode::Steer);
        // The agent still holds the steer when a message interrupts the turn.
        *control.leftover_steer.lock().unwrap() = Some("use tabs".to_string());
        let redirect = coord.handle_busy_message(
            &key,
            event("also check the docs", "10"),
            BusyInputMode::Interrupt,
        );
        assert!(redirect.interrupted);

        let next = coord.finish(&key, ProcessingOutcome::Success).unwrap();
        assert_eq!(next.text, "use tabs");
        assert_eq!(coord.pending(&key).unwrap().text, "also check the docs");
        assert_eq!(coord.pending_len(&key), 1);
    }

    #[test]
    fn a_steer_after_an_interrupting_message_is_also_sent_once() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let control = Arc::new(MockControl {
            steer_accepts: true,
            ..MockControl::default()
        });
        coord.mark_active(&key, Some(control.clone()));
        coord.handle_busy_message(&key, event("use tabs", "10"), BusyInputMode::Steer);
        *control.leftover_steer.lock().unwrap() = Some("use tabs".to_string());
        coord.handle_busy_message(
            &key,
            event("also check the docs", "10"),
            BusyInputMode::Interrupt,
        );
        // Accepted whilst the interrupted turn winds down, and never delivered.
        coord.handle_busy_message(&key, event("keep it short", "10"), BusyInputMode::Steer);
        *control.leftover_steer.lock().unwrap() = Some("keep it short".to_string());

        let mut sent = vec![coord.finish(&key, ProcessingOutcome::Success).unwrap().text];
        while let Some(next) = coord.pop_pending(&key) {
            sent.push(next.text);
        }
        sent.sort();
        assert_eq!(sent, ["also check the docs", "keep it short", "use tabs"]);
    }

    #[test]
    fn a_delivered_steer_is_not_sent_again() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let control = Arc::new(MockControl {
            steer_accepts: true,
            ..MockControl::default()
        });
        coord.mark_active(&key, Some(control));
        coord.handle_busy_message(&key, event("use tabs", "10"), BusyInputMode::Steer);
        assert!(coord.finish(&key, ProcessingOutcome::Success).is_none());
    }

    #[test]
    fn queue_mode_queues_without_interrupt_and_debounces_ack() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let now = Instant::now();
        let control = Arc::new(MockControl::default());
        coord.mark_active_at(&key, Some(control.clone()), now);

        let first =
            coord.handle_busy_message_at(&key, event("follow up", "10"), BusyInputMode::Queue, now);
        assert!(first.handled);
        assert!(first.queued);
        assert!(!first.interrupted);
        assert!(first.ack.unwrap().contains("Queued for the next turn"));
        assert_eq!(coord.pending(&key).unwrap().text, "follow up");
        assert!(control.interrupts.lock().unwrap().is_empty());

        let second = coord.handle_busy_message_at(
            &key,
            event("still there", "10"),
            BusyInputMode::Queue,
            now + Duration::from_secs(1),
        );
        assert!(second.ack.is_none());
        assert_eq!(coord.pending(&key).unwrap().text, "follow up");
        assert_eq!(coord.pending_len(&key), 2);
    }

    #[test]
    fn interrupt_mode_calls_agent_and_includes_status_detail() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let now = Instant::now();
        let control = Arc::new(MockControl::default());
        coord.mark_active_at(&key, Some(control.clone()), now - Duration::from_secs(600));

        let decision = coord.handle_busy_message_at(
            &key,
            event("Are you working?", "10"),
            BusyInputMode::Interrupt,
            now,
        );
        assert!(decision.handled);
        assert!(decision.interrupted);
        assert!(decision.queued);
        assert_eq!(coord.pending(&key).unwrap().text, "Are you working?");
        assert_eq!(
            control.interrupts.lock().unwrap().as_slice(),
            ["Are you working?"]
        );
        let ack = decision.ack.unwrap();
        assert!(ack.contains("Interrupting"));
        assert!(ack.contains("21/60"));
        assert!(ack.contains("terminal"));
        assert!(ack.contains("10 min"));
    }

    #[test]
    fn interrupt_without_control_queues_instead_of_dropping_message() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        coord.mark_active(&key, None);

        let decision = coord.handle_busy_message(
            &key,
            event("do not drop me", "10"),
            BusyInputMode::Interrupt,
        );

        assert!(decision.handled);
        assert!(decision.queued);
        assert!(!decision.interrupted);
        assert_eq!(coord.pending(&key).unwrap().text, "do not drop me");
    }

    #[test]
    fn image_events_are_queued_by_resolved_session_key_not_source_fallback() {
        let mut coord = BusySessionCoordinator::default();
        let resolved_key = "canonical-session-key";
        let source_key = build_session_key(&source("10"));
        let sibling_key = build_session_key(&source("11"));
        coord.mark_active(resolved_key, None);
        coord.mark_active(&sibling_key, None);

        let queued_image = coord.handle_busy_message(
            resolved_key,
            image_event("/tmp/a.png", "10"),
            BusyInputMode::Queue,
        );
        let queued_sibling = coord.handle_busy_message(
            &sibling_key,
            event("plain text", "11"),
            BusyInputMode::Queue,
        );

        assert!(queued_image.queued);
        assert!(queued_sibling.queued);
        assert!(coord.pending(&source_key).is_none());
        assert_eq!(
            coord
                .pending(resolved_key)
                .unwrap()
                .metadata
                .get("media_path"),
            Some(&Value::String("/tmp/a.png".to_string()))
        );
        assert_eq!(coord.pending(&sibling_key).unwrap().text, "plain text");
    }

    #[test]
    fn attached_control_can_be_interrupted_directly() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let control = Arc::new(MockControl::default());
        coord.mark_active(&key, None);

        assert!(coord.attach_control(&key, control.clone()));
        assert!(coord.interrupt_active(&key, "stop now"));
        assert_eq!(control.interrupts.lock().unwrap().as_slice(), ["stop now"]);
    }

    #[test]
    fn steer_mode_skips_queue_when_accepted_and_falls_back_when_rejected() {
        let key = build_session_key(&source("10"));
        let now = Instant::now();

        let mut accepted = BusySessionCoordinator::default();
        accepted.mark_active_at(
            &key,
            Some(Arc::new(MockControl {
                steer_accepts: true,
                ..Default::default()
            })),
            now,
        );
        let steered = accepted.handle_busy_message_at(
            &key,
            event("also check tests", "10"),
            BusyInputMode::Steer,
            now,
        );
        assert!(steered.steered);
        assert!(!steered.queued);
        assert!(accepted.pending(&key).is_none());

        let mut rejected = BusySessionCoordinator::default();
        rejected.mark_active_at(&key, Some(Arc::new(MockControl::default())), now);
        let queued = rejected.handle_busy_message_at(
            &key,
            event("cannot steer", "10"),
            BusyInputMode::Steer,
            now,
        );
        assert!(queued.queued);
        assert!(!queued.steered);
        assert_eq!(rejected.pending(&key).unwrap().text, "cannot steer");
    }

    #[test]
    fn bypass_commands_are_not_consumed_by_busy_guard() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        coord.mark_active(&key, None);
        let decision =
            coord.handle_busy_message(&key, event("/status", "10"), BusyInputMode::Queue);
        assert!(!decision.handled);
        assert!(coord.pending(&key).is_none());
    }

    #[test]
    fn finish_returns_pending_and_clears_active_state() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        coord.mark_active(&key, None);
        coord.handle_busy_message(&key, event("queued", "10"), BusyInputMode::Queue);
        coord.handle_busy_message(&key, event("next", "10"), BusyInputMode::Queue);
        let pending = coord.finish(&key, ProcessingOutcome::Success).unwrap();
        assert_eq!(pending.text, "queued");
        assert!(!coord.is_active(&key));
        assert_eq!(coord.pending(&key).unwrap().text, "next");
    }

    #[test]
    fn reset_session_evicts_active_pending_and_busy_ack_state() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        let now = Instant::now();
        coord.mark_active_at(&key, None, now);
        let queued = coord.handle_busy_message_at(
            &key,
            event("queued before reset", "10"),
            BusyInputMode::Queue,
            now,
        );
        assert!(queued.handled);
        assert!(queued.ack.is_some());

        let pending = coord.reset_session(&key).unwrap();
        assert_eq!(pending.text, "queued before reset");
        assert!(!coord.is_active(&key));
        assert!(coord.pending(&key).is_none());

        let after_reset = coord.handle_busy_message_at(
            &key,
            event("late follow-up", "10"),
            BusyInputMode::Queue,
            now + Duration::from_secs(1),
        );
        assert!(!after_reset.handled);
        assert!(after_reset.ack.is_none());
        assert!(coord.pending(&key).is_none());
    }

    #[test]
    fn reset_session_makes_late_finish_a_noop() {
        let mut coord = BusySessionCoordinator::default();
        let key = build_session_key(&source("10"));
        coord.mark_active(&key, None);
        coord.handle_busy_message(
            &key,
            event("queued before reset", "10"),
            BusyInputMode::Queue,
        );

        assert!(coord.reset_session(&key).is_some());
        assert!(coord.finish(&key, ProcessingOutcome::Cancelled).is_none());
        assert!(!coord.is_active(&key));
        assert!(coord.pending(&key).is_none());
    }

    #[test]
    fn command_args_defaults_and_coordinator_missing_paths() {
        let plain = event("hello world", "10");
        assert_eq!(plain.get_command_args(), "hello world");
        assert_eq!(command_name_from_text("/@bot"), Some(String::new()));

        struct NoopControl;
        impl ActiveSessionControl for NoopControl {}
        let noop = NoopControl;
        assert!(noop.redirect("stop").is_none());
        assert!(!noop.steer("hi"));
        assert!(noop.activity_summary().is_none());

        let mut coord = BusySessionCoordinator::default();
        assert!(!coord.attach_control("missing", Arc::new(NoopControl)));
        assert!(!coord.interrupt_active("missing", "stop"));
        let key = build_session_key(&source("10"));
        coord.mark_active(&key, None);
        assert!(!coord.interrupt_active(&key, "stop"));

        struct ToolControl;
        impl ActiveSessionControl for ToolControl {
            fn activity_summary(&self) -> Option<AgentActivitySummary> {
                Some(AgentActivitySummary {
                    api_call_count: Some(2),
                    max_iterations: Some(10),
                    current_tool: Some("search".into()),
                    ..Default::default()
                })
            }
        }
        let now = Instant::now();
        let ack = interrupt_ack(now, Some(&ToolControl), now);
        assert!(ack.contains("Progress: 2/10.") && ack.contains("Current tool: search."));

        let plain = interrupt_ack(now, None, now);
        assert!(!plain.contains("Progress:"));

        struct EmptyControl;
        impl ActiveSessionControl for EmptyControl {
            fn activity_summary(&self) -> Option<AgentActivitySummary> {
                Some(AgentActivitySummary::default())
            }
        }
        let empty = interrupt_ack(now, Some(&EmptyControl), now);
        assert!(!empty.contains("Progress:") && !empty.contains("Current tool:"));
    }
}
