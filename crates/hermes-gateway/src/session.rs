// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Session management (Requirement 7.3-7.6).
//!
//! Provides per-user and per-chat session tracking with configurable
//! reset policies, cross-platform session continuity, and group-session
//! per-user isolation.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, RwLock as StdRwLock, Weak};

use hermes_core::time::utc_civil;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, RwLock};
use uuid::Uuid;

use hermes_config::session::{SessionResetPolicy, SessionType};
use hermes_core::types::Message;
pub(crate) use hermes_tools::gateway_approval::SessionGeneration;
use hermes_tools::session_browsers::{BrowserLease, BrowserReleaseSlot, BrowserRetirer};

// ---------------------------------------------------------------------------
// Re-export session types from hermes-config for convenience
// ---------------------------------------------------------------------------

pub use hermes_config::session::{
    DailyReset, IdleReset, SessionConfig, SessionResetPolicy as ResetPolicy,
};

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// A conversation session, tracking messages and metadata for a user/chat.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// Unique session identifier.
    pub id: String,

    /// Platform this session belongs to (e.g., "telegram", "discord").
    pub platform: String,

    /// Chat or channel identifier on the platform.
    pub chat_id: String,

    /// User identifier on the platform.
    pub user_id: String,

    /// All messages in this session.
    pub messages: Vec<Message>,

    /// Optional user-visible title for session lists and status surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,

    /// When this session was created.
    #[serde(with = "hermes_core::time::serde_utc")]
    pub created_at: Timestamp,

    /// When this session was last active.
    #[serde(with = "hermes_core::time::serde_utc")]
    pub last_active_at: Timestamp,

    /// The reset policy for this session (may override global defaults).
    pub reset_policy: SessionResetPolicy,

    /// The type of this session (DM, Group, Thread).
    pub session_type: SessionType,
}

impl Session {
    /// Create a new session with the given parameters.
    pub fn new(
        platform: impl Into<String>,
        chat_id: impl Into<String>,
        user_id: impl Into<String>,
        session_type: SessionType,
        reset_policy: SessionResetPolicy,
    ) -> Self {
        let now = Timestamp::now();
        Self {
            id: Uuid::new_v4().to_string(),
            platform: platform.into(),
            chat_id: chat_id.into(),
            user_id: user_id.into(),
            messages: Vec::new(),
            title: None,
            created_at: now,
            last_active_at: now,
            reset_policy,
            session_type,
        }
    }

    /// Touch the session, updating `last_active_at` to now.
    pub fn touch(&mut self) {
        self.last_active_at = Timestamp::now();
    }

    fn reset_history(&mut self) {
        let now = Timestamp::now();
        self.messages.clear();
        self.id = Uuid::new_v4().to_string();
        self.created_at = now;
        self.last_active_at = now;
    }

    /// Check whether this session should be reset based on its reset policy
    /// and the current time.
    pub fn should_reset(&self) -> bool {
        self.should_reset_at(Timestamp::now())
    }

    fn should_reset_at(&self, now: Timestamp) -> bool {
        match &self.reset_policy {
            SessionResetPolicy::None => false,
            SessionResetPolicy::Idle { timeout_minutes } => {
                let elapsed = now.duration_since(self.last_active_at).as_mins();
                elapsed >= *timeout_minutes as i64
            }
            SessionResetPolicy::Daily { at_hour } => {
                // Reset if current hour matches and we haven't reset today
                let now = utc_civil(now);
                now.hour() as u8 == *at_hour && now.date() != utc_civil(self.last_active_at).date()
            }
            SessionResetPolicy::Both {
                daily: DailyReset { at_hour },
                idle: IdleReset { timeout_minutes },
            } => {
                // Reset if either condition is met
                let idle_elapsed = now.duration_since(self.last_active_at).as_mins();
                let now = utc_civil(now);
                idle_elapsed >= *timeout_minutes as i64
                    || (now.hour() as u8 == *at_hour
                        && now.date() != utc_civil(self.last_active_at).date())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SessionContext (dynamic system prompt building)
// ---------------------------------------------------------------------------

/// Dynamic context assembled per-session for prompt construction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionContext {
    pub session_id: String,
    pub platform: String,
    pub user_id: String,
    pub system_prompt_parts: Vec<String>,
    pub metadata: HashMap<String, String>,
}

impl SessionContext {
    pub fn new(session: &Session) -> Self {
        Self {
            session_id: session.id.clone(),
            platform: session.platform.clone(),
            user_id: session.user_id.clone(),
            system_prompt_parts: Vec::new(),
            metadata: HashMap::new(),
        }
    }

    /// Add a section to the system prompt.
    pub fn add_prompt_part(&mut self, part: impl Into<String>) {
        self.system_prompt_parts.push(part.into());
    }

    /// Set a metadata value.
    pub fn set_metadata(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.metadata.insert(key.into(), value.into());
    }

    /// Build the assembled system prompt from all parts.
    pub fn build_session_context_prompt(&self) -> String {
        let mut prompt = String::new();

        prompt.push_str(&format!(
            "[Platform: {} | User: {}]\n\n",
            self.platform, self.user_id
        ));

        for (i, part) in self.system_prompt_parts.iter().enumerate() {
            if i > 0 {
                prompt.push_str("\n\n");
            }
            prompt.push_str(part);
        }

        if !self.metadata.is_empty() {
            prompt.push_str("\n\n[Context metadata]\n");
            for (key, value) in &self.metadata {
                prompt.push_str(&format!("- {}: {}\n", key, value));
            }
        }

        prompt
    }
}

// ---------------------------------------------------------------------------
// PII Redaction
// ---------------------------------------------------------------------------

/// A rule for redacting PII from text.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RedactionRule {
    pub name: String,
    pub pattern: String,
    pub replacement: String,
}

impl RedactionRule {
    pub fn new(
        name: impl Into<String>,
        pattern: impl Into<String>,
        replacement: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            pattern: pattern.into(),
            replacement: replacement.into(),
        }
    }
}

const PII_EMAIL_PATTERN: &str = r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}";
const PII_CREDIT_CARD_PATTERN: &str = r"\b\d{4}[\s-]?\d{4}[\s-]?\d{4}[\s-]?\d{4}\b";
const PII_SSN_PATTERN: &str = r"\b\d{3}-\d{2}-\d{4}\b";
const PII_IP_ADDRESS_PATTERN: &str = r"\b\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3}\b";
const PII_PHONE_PATTERN: &str = r"\+\d[\d\s\-()]{7,}\d";
const CUSTOM_REDACTION_CACHE_CAPACITY: usize = 64;

static PII_EMAIL_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(PII_EMAIL_PATTERN).expect("valid email regex"));
static PII_CREDIT_CARD_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(PII_CREDIT_CARD_PATTERN).expect("valid credit card regex"));
static PII_SSN_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(PII_SSN_PATTERN).expect("valid ssn regex"));
static PII_IP_ADDRESS_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(PII_IP_ADDRESS_PATTERN).expect("valid ip address regex"));
static PII_PHONE_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(PII_PHONE_PATTERN).expect("valid phone regex"));

type CustomRedactionCacheEntry = (String, Option<Arc<regex::Regex>>);

static CUSTOM_REDACTION_REGEX_CACHE: LazyLock<StdRwLock<VecDeque<CustomRedactionCacheEntry>>> =
    LazyLock::new(|| StdRwLock::new(VecDeque::new()));

fn builtin_redaction_rule(pattern: &str) -> Option<(&'static regex::Regex, Option<char>)> {
    match pattern {
        PII_EMAIL_PATTERN => Some((&PII_EMAIL_RE, Some('@'))),
        PII_CREDIT_CARD_PATTERN => Some((&PII_CREDIT_CARD_RE, None)),
        PII_SSN_PATTERN => Some((&PII_SSN_RE, Some('-'))),
        PII_IP_ADDRESS_PATTERN => Some((&PII_IP_ADDRESS_RE, Some('.'))),
        PII_PHONE_PATTERN => Some((&PII_PHONE_RE, Some('+'))),
        _ => None,
    }
}

fn cached_custom_redaction_regex(pattern: &str) -> Option<Arc<regex::Regex>> {
    {
        let cache = CUSTOM_REDACTION_REGEX_CACHE
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, compiled)) = cache.iter().find(|(cached, _)| cached == pattern) {
            return compiled.clone();
        }
    }
    let compiled = regex::Regex::new(pattern).ok().map(Arc::new);
    let mut cache = CUSTOM_REDACTION_REGEX_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.retain(|(cached, _)| cached != pattern);
    if cache.len() >= CUSTOM_REDACTION_CACHE_CAPACITY {
        cache.pop_front();
    }
    cache.push_back((pattern.to_string(), compiled.clone()));
    compiled
}

fn apply_redaction<'a>(
    current: Cow<'a, str>,
    re: &regex::Regex,
    replacement: &str,
) -> Cow<'a, str> {
    match re.replace_all(&current, replacement) {
        Cow::Borrowed(_) => current,
        Cow::Owned(replaced) => Cow::Owned(replaced),
    }
}

/// Common built-in redaction rules.
pub fn default_redaction_rules() -> Vec<RedactionRule> {
    // Order matters: more specific patterns first to avoid partial matches
    vec![
        RedactionRule::new("email", PII_EMAIL_PATTERN, "[EMAIL]"),
        RedactionRule::new("credit_card", PII_CREDIT_CARD_PATTERN, "[CREDIT_CARD]"),
        RedactionRule::new("ssn", PII_SSN_PATTERN, "[SSN]"),
        RedactionRule::new("ip_address", PII_IP_ADDRESS_PATTERN, "[IP_ADDR]"),
        RedactionRule::new("phone", PII_PHONE_PATTERN, "[PHONE]"),
    ]
}

/// Apply redaction rules to a text, returning the redacted version.
pub fn redact_pii(text: &str, rules: &[RedactionRule]) -> String {
    let mut result = Cow::Borrowed(text);
    for rule in rules {
        if let Some((re, required_char)) = builtin_redaction_rule(&rule.pattern) {
            if required_char.is_none_or(|ch| result.contains(ch)) {
                result = apply_redaction(result, re, rule.replacement.as_str());
            }
        } else if let Some(re) = cached_custom_redaction_regex(&rule.pattern) {
            result = apply_redaction(result, &re, rule.replacement.as_str());
        }
    }
    result.into_owned()
}

// ---------------------------------------------------------------------------
// SessionManager
// ---------------------------------------------------------------------------

pub(crate) enum SessionTransition {
    Existing,
    Created,
    PolicyReset(Box<Session>),
}

pub(crate) struct SessionAdmission {
    session: Session,
    pub(crate) transition: SessionTransition,
    pub(crate) browser: Option<BrowserLease>,
    pub(crate) generation: SessionGeneration,
}

#[derive(Debug, Clone)]
pub(crate) struct ResetSessionOutcome {
    pub old_session: Option<Session>,
    pub reset_session: Session,
    pub old_generation: Option<SessionGeneration>,
    pub replacement_generation: SessionGeneration,
}

impl ResetSessionOutcome {
    fn from_existing(entry: &mut SessionEntry) -> Self {
        let old_generation = entry.generation.clone();
        let old_session = entry.reset();
        Self {
            old_session: Some(old_session),
            reset_session: entry.session.clone(),
            old_generation: Some(old_generation),
            replacement_generation: entry.generation.clone(),
        }
    }

    fn from_new(reset_session: Session, replacement_generation: SessionGeneration) -> Self {
        Self {
            old_session: None,
            reset_session,
            old_generation: None,
            replacement_generation,
        }
    }
}

struct SessionEntry {
    session: Session,
    generation: SessionGeneration,
}

impl SessionEntry {
    fn reset(&mut self) -> Session {
        let messages = std::mem::take(&mut self.session.messages);
        let mut previous = self.session.clone();
        previous.messages = messages;
        self.session.reset_history();
        self.generation = SessionGeneration::default();
        previous
    }

    fn replace_context(&mut self, messages: Vec<Message>, title: Option<String>) {
        self.session.messages = messages;
        self.session.title = normalize_session_title(title.as_deref());
        self.session.touch();
        self.generation = SessionGeneration::default();
    }
}

struct SessionBoundary<'a> {
    browsers: Option<&'a BrowserRetirer>,
    reserved_slot: Option<BrowserReleaseSlot<'a>>,
}

impl<'a> SessionBoundary<'a> {
    fn new(browsers: Option<&'a BrowserRetirer>) -> Self {
        Self {
            browsers,
            reserved_slot: None,
        }
    }

    // Called under the session write lock. A full queue leaves the session
    // untouched, so the caller can wait outside the lock and recheck policy.
    fn try_finish(
        &mut self,
        session_key: &str,
        generation: Option<&SessionGeneration>,
    ) -> Result<bool, &'static str> {
        if !self.try_retire_browser(session_key)? {
            return Ok(false);
        }
        if let Some(generation) = generation {
            generation.retire();
        }
        hermes_tools::approval::clear_session(session_key);
        Ok(true)
    }

    fn try_retire_browser(&mut self, session_key: &str) -> Result<bool, &'static str> {
        let Some(browsers) = self.browsers else {
            return Ok(true);
        };
        browsers.ensure_running()?;
        if browsers.try_retire_without_backend(session_key) {
            return Ok(true);
        }
        let slot = match self.reserved_slot.take() {
            Some(slot) => Some(slot),
            None => browsers.try_reserve()?,
        };
        let Some(slot) = slot else {
            return Ok(false);
        };
        slot.retire(session_key);
        Ok(true)
    }

    async fn wait_for_slot(&mut self) -> Result<(), &'static str> {
        if let Some(browsers) = self.browsers {
            self.reserved_slot = Some(browsers.reserve().await?);
        }
        Ok(())
    }

    fn pin(&self, session_key: &str) -> Option<BrowserLease> {
        self.browsers.map(|browsers| browsers.lease(session_key))
    }
}

/// Manages all active sessions, providing creation, retrieval, and
/// cross-platform session continuity.
pub struct SessionManager {
    sessions: Arc<RwLock<HashMap<String, SessionEntry>>>,
    /// Per-session mutation locks so durable rewind serialises against competing
    /// mutations of the same session without blocking unrelated sessions.
    session_locks: RwLock<HashMap<String, Weak<Mutex<()>>>>,
    config: SessionConfig,

    /// Index: (user_id) -> Set of session IDs for cross-platform continuity.
    /// This allows the same user on different platforms to share context.
    user_sessions: RwLock<HashMap<String, Vec<String>>>,

    /// Whether group sessions use per-user isolation.
    group_sessions_per_user: bool,
}

/// Remove up to `user_turns_back` complete user turns from the tail of `messages`,
/// including any trailing assistant/tool messages belonging to those turns.
/// Returns `(removed_messages, removed_user_turns)`.
pub(crate) fn rewind_complete_user_turns(
    messages: &mut Vec<Message>,
    user_turns_back: usize,
) -> (usize, usize) {
    if user_turns_back == 0 || messages.is_empty() {
        return (0, 0);
    }
    let mut user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (m.role == hermes_core::MessageRole::User).then_some(i))
        .collect();
    if user_indices.is_empty() {
        return (0, 0);
    }
    let turns_to_remove = user_turns_back.min(user_indices.len());
    let cut_index = user_indices.remove(user_indices.len() - turns_to_remove);
    let removed = messages.len() - cut_index;
    messages.truncate(cut_index);
    (removed, turns_to_remove)
}

impl SessionManager {
    /// Create a new `SessionManager` with the given config.
    pub fn new(config: SessionConfig) -> Self {
        let group_sessions_per_user = false; // Will be overridden per-platform
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            session_locks: RwLock::new(HashMap::new()),
            config,
            user_sessions: RwLock::new(HashMap::new()),
            group_sessions_per_user,
        }
    }

    /// Create a `SessionManager` with explicit group_sessions_per_user setting.
    pub fn with_group_isolation(config: SessionConfig, group_sessions_per_user: bool) -> Self {
        Self {
            sessions: Arc::new(RwLock::new(HashMap::new())),
            session_locks: RwLock::new(HashMap::new()),
            config,
            user_sessions: RwLock::new(HashMap::new()),
            group_sessions_per_user,
        }
    }

    async fn session_op_lock(&self, session_key: &str) -> Arc<Mutex<()>> {
        let mut locks = self.session_locks.write().await;
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(lock) = locks.get(session_key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(session_key.to_string(), Arc::downgrade(&lock));
        lock
    }

    /// Determine the effective reset policy for a session, applying
    /// per-platform and per-session-type overrides.
    fn effective_reset_policy(
        &self,
        platform: &str,
        session_type: SessionType,
    ) -> SessionResetPolicy {
        // Per-session-type override takes highest precedence
        if let Some(policy) = self.config.session_type_overrides.get(&session_type) {
            return policy.clone();
        }
        // Per-platform override next
        if let Some(policy) = self.config.platform_overrides.get(platform) {
            return policy.clone();
        }
        // Global default
        self.config.reset_policy.clone()
    }

    /// Compose the canonical session key for platform/chat/user.
    pub fn compose_session_key(&self, platform: &str, chat_id: &str, user_id: &str) -> String {
        // Keep Slack shared channels per-user isolated to avoid command/runtime
        // state bleed between users in the same channel.
        if is_slack_shared_channel(platform, chat_id) && !user_id.trim().is_empty() {
            return format!("{}:{}:{}", platform, chat_id, user_id);
        }
        let session_type = Self::infer_session_type(chat_id);
        if self.group_sessions_per_user && session_type == SessionType::Group {
            format!("{}:{}:{}", platform, chat_id, user_id)
        } else {
            format!("{}:{}", platform, chat_id)
        }
    }

    /// Get or create a session for the given platform, chat, and user.
    ///
    /// If a session exists for this (platform, chat_id, user_id) triple,
    /// return it (after checking whether it should be reset).
    /// Otherwise, create a new session.
    pub async fn get_or_create_session(
        &self,
        platform: &str,
        chat_id: &str,
        user_id: &str,
    ) -> Session {
        self.admit_session(platform, chat_id, user_id, None)
            .await
            .expect("admission without a browser cannot fail")
            .session
    }

    /// Report the transition decided under the session write lock.
    pub(crate) async fn admit_session(
        &self,
        platform: &str,
        chat_id: &str,
        user_id: &str,
        browsers: Option<&BrowserRetirer>,
    ) -> Result<SessionAdmission, &'static str> {
        let session_type = Self::infer_session_type(chat_id);
        let reset_policy = self.effective_reset_policy(platform, session_type);
        let session_key = self.compose_session_key(platform, chat_id, user_id);
        let _op = self.session_op_lock(&session_key).await.lock_owned().await;
        let mut boundary = SessionBoundary::new(browsers);

        loop {
            let mut sessions = self.sessions.write().await;
            if let Some(entry) = sessions.get_mut(&session_key) {
                let session = &mut entry.session;
                let transition = if session.should_reset() {
                    if !boundary.try_finish(&session_key, Some(&entry.generation))? {
                        drop(sessions);
                        boundary.wait_for_slot().await?;
                        continue;
                    }
                    let messages = std::mem::take(&mut session.messages);
                    let mut previous = Box::new(session.clone());
                    previous.messages = messages;
                    session.created_at = Timestamp::now();
                    session.last_active_at = Timestamp::now();
                    entry.generation = SessionGeneration::default();
                    SessionTransition::PolicyReset(previous)
                } else {
                    session.touch();
                    SessionTransition::Existing
                };
                return Ok(SessionAdmission {
                    session: session.clone(),
                    transition,
                    browser: boundary.pin(&session_key),
                    generation: entry.generation.clone(),
                });
            }

            let session = Session::new(platform, chat_id, user_id, session_type, reset_policy);
            let mut user_sessions = self.user_sessions.write().await;
            let generation =
                Self::insert_session(&mut sessions, &mut user_sessions, &session_key, &session);
            return Ok(SessionAdmission {
                session,
                transition: SessionTransition::Created,
                browser: boundary.pin(&session_key),
                generation,
            });
        }
    }

    fn insert_session(
        sessions: &mut HashMap<String, SessionEntry>,
        user_sessions: &mut HashMap<String, Vec<String>>,
        session_key: &str,
        session: &Session,
    ) -> SessionGeneration {
        let generation = SessionGeneration::default();
        sessions.insert(
            session_key.to_string(),
            SessionEntry {
                session: session.clone(),
                generation: generation.clone(),
            },
        );
        user_sessions
            .entry(session.user_id.clone())
            .or_default()
            .push(session_key.to_string());
        generation
    }

    /// Reset a session by key, clearing all messages and rotating the logical
    /// session id. Returns the pre-reset and post-reset session snapshots.
    pub async fn reset_session_with_snapshots(
        &self,
        session_id: &str,
    ) -> Option<(Session, Session)> {
        let _op = self.session_op_lock(session_id).await.lock_owned().await;
        let mut sessions = self.sessions.write().await;
        let entry = sessions.get_mut(session_id)?;
        entry.generation.retire();
        hermes_tools::approval::clear_session(session_id);
        Some((entry.reset(), entry.session.clone()))
    }

    pub(crate) async fn reset_session_for_command(
        &self,
        platform: &str,
        chat_id: &str,
        user_id: &str,
        browsers: Option<&BrowserRetirer>,
    ) -> Result<ResetSessionOutcome, &'static str> {
        let session_key = self.compose_session_key(platform, chat_id, user_id);
        let _op = self.session_op_lock(&session_key).await.lock_owned().await;
        let mut boundary = SessionBoundary::new(browsers);
        let mut initial_generation = None;
        loop {
            let mut sessions = self.sessions.write().await;
            let current = sessions.get_mut(&session_key);
            // Waiting for queue capacity must not let this request reset a
            // different conversation in the same chat.
            let generation = current.as_ref().map(|entry| entry.generation.clone());
            if initial_generation.get_or_insert_with(|| generation.clone()) != &generation {
                return Err("Session changed before reset");
            }
            if let Some(entry) = current {
                if boundary.try_finish(&session_key, Some(&entry.generation))? {
                    return Ok(ResetSessionOutcome::from_existing(entry));
                }
                drop(sessions);
                boundary.wait_for_slot().await?;
                continue;
            }
            // Hold the user index before committing so a cancelled first reset
            // cannot clear approvals or retire a lease without creating the session.
            let mut user_sessions = self.user_sessions.write().await;
            if !boundary.try_finish(&session_key, None)? {
                drop(user_sessions);
                drop(sessions);
                boundary.wait_for_slot().await?;
                continue;
            }
            let session_type = Self::infer_session_type(chat_id);
            let reset_policy = self.effective_reset_policy(platform, session_type);
            let session = Session::new(platform, chat_id, user_id, session_type, reset_policy);
            let replacement_generation =
                Self::insert_session(&mut sessions, &mut user_sessions, &session_key, &session);
            return Ok(ResetSessionOutcome::from_new(
                session,
                replacement_generation,
            ));
        }
    }

    /// Keep the admission current for the entire synchronous permission mutation.
    pub(crate) async fn with_current_generation<T>(
        &self,
        session_key: &str,
        expected: Option<SessionGeneration>,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        let sessions = self.sessions.read().await;
        let entry = sessions.get(session_key)?;
        (entry.generation == expected?).then(action)
    }

    pub(crate) fn try_with_current_generation<T>(
        &self,
        session_key: &str,
        expected: &SessionGeneration,
        action: impl FnOnce() -> T,
    ) -> Result<Option<T>, tokio::sync::TryLockError> {
        let sessions = self.sessions.try_read()?;
        Ok(sessions
            .get(session_key)
            .filter(|entry| &entry.generation == expected)
            .map(|_| action()))
    }

    pub(crate) async fn logical_session_id(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
    ) -> Option<String> {
        let sessions = self.sessions.read().await;
        let entry = sessions.get(session_key)?;
        (&entry.generation == generation).then(|| entry.session.id.clone())
    }

    /// Reset a session by key, clearing all messages.
    pub async fn reset_session(&self, session_id: &str) {
        let _ = self.reset_session_with_snapshots(session_id).await;
    }

    /// Add a message to a session.
    pub async fn add_message(&self, session_id: &str, message: Message) {
        let _op = self.session_op_lock(session_id).await.lock_owned().await;
        let mut sessions = self.sessions.write().await;
        if let Some(entry) = sessions.get_mut(session_id) {
            let session = &mut entry.session;
            session.messages.push(message);
            session.last_active_at = Timestamp::now();
        }
    }

    pub(crate) async fn update_turn_messages<T>(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
        update: impl FnOnce(&mut Vec<Message>) -> T,
    ) -> Option<T> {
        let _op = self.session_op_lock(session_key).await.lock_owned().await;
        let mut sessions = self.sessions.write().await;
        let entry = sessions.get_mut(session_key)?;
        if &entry.generation != generation {
            return None;
        }
        entry.session.last_active_at = Timestamp::now();
        Some(update(&mut entry.session.messages))
    }

    pub(crate) async fn rewind_turn_messages<F>(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
        user_turns_back: usize,
        persist: F,
    ) -> Result<Option<usize>, String>
    where
        F: FnOnce(String, usize, Option<String>, usize) -> Result<bool, String> + Send + 'static,
    {
        if user_turns_back == 0 {
            return Ok(Some(0));
        }
        let op_lock = self.session_op_lock(session_key).await;
        let sessions_arc = Arc::clone(&self.sessions);
        let key_owned = session_key.to_string();
        let gen_owned = generation.clone();
        // Run inside a detached task so cancelling the caller future after durable
        // persistence starts cannot skip live transcript finalisation.
        tokio::spawn(async move {
            let _op = op_lock.lock_owned().await;
            let (
                session_id,
                expected_user_turns,
                expected_target_content,
                next,
                removed,
                removed_user_turns,
            ) = {
                let sessions = sessions_arc.read().await;
                let Some(entry) = sessions
                    .get(&key_owned)
                    .filter(|entry| entry.generation == gen_owned)
                else {
                    return Ok(None);
                };
                let expected_user_turns = entry
                    .session
                    .messages
                    .iter()
                    .filter(|m| m.role == hermes_core::MessageRole::User)
                    .count();
                let mut next = entry.session.messages.clone();
                let (removed, removed_user_turns) =
                    rewind_complete_user_turns(&mut next, user_turns_back);
                let expected_target_content = (removed > 0 && removed_user_turns > 0)
                    .then(|| entry.session.messages[next.len()].content.clone())
                    .flatten();
                (
                    entry.session.id.clone(),
                    expected_user_turns,
                    expected_target_content,
                    next,
                    removed,
                    removed_user_turns,
                )
            };
            if removed == 0 || removed_user_turns == 0 {
                return Ok(Some(0));
            }
            let applied = tokio::task::spawn_blocking(move || {
                persist(
                    session_id,
                    expected_user_turns,
                    expected_target_content,
                    removed_user_turns,
                )
            })
            .await
            .map_err(|e| format!("host rewind task failed: {e}"))??;
            if !applied {
                return Err("durable rewind precondition or target did not match".into());
            }
            let mut sessions = sessions_arc.write().await;
            let Some(entry) = sessions
                .get_mut(&key_owned)
                .filter(|entry| entry.generation == gen_owned)
            else {
                return Ok(None);
            };
            entry.session.messages = next;
            entry.session.last_active_at = Timestamp::now();
            Ok(Some(removed))
        })
        .await
        .map_err(|e| format!("rewind task join failed: {e}"))?
    }

    pub(crate) async fn replace_turn_messages_if_unchanged(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
        expected_messages: &[Message],
        replacement: Vec<Message>,
    ) -> Option<bool> {
        let _op = self.session_op_lock(session_key).await.lock_owned().await;
        let mut sessions = self.sessions.write().await;
        let entry = sessions.get_mut(session_key)?;
        if &entry.generation != generation {
            return None;
        }
        if entry.session.messages.as_slice() != expected_messages {
            return Some(false);
        }
        entry.session.messages = replacement;
        entry.session.last_active_at = Timestamp::now();
        Some(true)
    }

    pub(crate) async fn turn_messages(
        &self,
        session_key: &str,
        generation: &SessionGeneration,
    ) -> Option<Vec<Message>> {
        let sessions = self.sessions.read().await;
        let entry = sessions.get(session_key)?;
        (&entry.generation == generation).then(|| entry.session.messages.clone())
    }

    /// Retrieve all messages for a session.
    pub async fn get_messages(&self, session_id: &str) -> Vec<Message> {
        let sessions = self.sessions.read().await;
        sessions
            .get(session_id)
            .map(|entry| entry.session.messages.clone())
            .unwrap_or_default()
    }

    /// Return the number of messages stored for a session without cloning its
    /// transcript.
    pub async fn message_count(&self, session_id: &str) -> usize {
        let sessions = self.sessions.read().await;
        sessions
            .get(session_id)
            .map_or(0, |entry| entry.session.messages.len())
    }

    /// Replace all messages for a session.
    pub async fn replace_messages(&self, session_id: &str, messages: Vec<Message>) -> bool {
        let mut sessions = self.sessions.write().await;
        if let Some(entry) = sessions.get_mut(session_id) {
            let session = &mut entry.session;
            session.messages = messages;
            session.last_active_at = Timestamp::now();
            return true;
        }
        false
    }

    /// Replace messages and title metadata when switching the active chat
    /// context to another known session.
    pub async fn replace_messages_and_title(
        &self,
        session_id: &str,
        messages: Vec<Message>,
        title: Option<String>,
    ) -> bool {
        let mut sessions = self.sessions.write().await;
        if let Some(entry) = sessions.get_mut(session_id) {
            entry.generation.retire();
            hermes_tools::approval::clear_session(session_id);
            entry.replace_context(messages, title);
            return true;
        }
        false
    }

    pub(crate) async fn switch_session_for_command(
        &self,
        session_key: &str,
        expected: Option<SessionGeneration>,
        messages: Vec<Message>,
        title: Option<String>,
        browsers: Option<&BrowserRetirer>,
    ) -> Result<bool, &'static str> {
        let mut boundary = SessionBoundary::new(browsers);
        loop {
            let mut sessions = self.sessions.write().await;
            let Some(entry) = sessions.get_mut(session_key) else {
                return Ok(false);
            };
            if Some(&entry.generation) != expected.as_ref() {
                return Ok(false);
            }
            if boundary.try_finish(session_key, Some(&entry.generation))? {
                entry.replace_context(messages, title);
                return Ok(true);
            }
            drop(sessions);
            boundary.wait_for_slot().await?;
        }
    }

    /// Set or clear the user-visible title for a session.
    pub async fn set_title(&self, session_id: &str, title: impl AsRef<str>) -> Option<String> {
        self.update_session_title(session_id, None, title.as_ref())
            .await
            .flatten()
    }

    pub(crate) async fn set_title_for_generation(
        &self,
        session_id: &str,
        generation: &SessionGeneration,
        title: &str,
    ) -> Option<Option<String>> {
        self.update_session_title(session_id, Some(generation), title)
            .await
    }

    async fn update_session_title(
        &self,
        session_id: &str,
        expected: Option<&SessionGeneration>,
        title: &str,
    ) -> Option<Option<String>> {
        let mut sessions = self.sessions.write().await;
        let entry = sessions.get_mut(session_id)?;
        if expected.is_some_and(|generation| &entry.generation != generation) {
            return None;
        }
        let normalized = normalize_session_title(Some(title));
        entry.session.title = normalized.clone();
        entry.session.last_active_at = Timestamp::now();
        Some(normalized)
    }

    /// Return the user-visible title for a session, if one is set.
    pub async fn get_title(&self, session_id: &str) -> Option<String> {
        let sessions = self.sessions.read().await;
        sessions
            .get(session_id)
            .and_then(|entry| entry.session.title.clone())
    }

    /// Pop the latest message from a session.
    pub async fn pop_last_message(&self, session_id: &str) -> Option<Message> {
        let mut sessions = self.sessions.write().await;
        sessions.get_mut(session_id).and_then(|entry| {
            let popped = entry.session.messages.pop();
            if popped.is_some() {
                entry.session.touch();
            }
            popped
        })
    }

    /// Get a session by its ID.
    pub async fn get_session(&self, session_id: &str) -> Option<Session> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).map(|entry| entry.session.clone())
    }

    /// Find all sessions for a given user across all platforms
    /// (cross-platform session continuity).
    pub async fn get_user_sessions(&self, user_id: &str) -> Vec<Session> {
        let user_sessions = self.user_sessions.read().await;
        let session_ids = user_sessions.get(user_id).cloned().unwrap_or_default();
        drop(user_sessions);

        let sessions = self.sessions.read().await;
        session_ids
            .iter()
            .filter_map(|id| sessions.get(id).map(|entry| entry.session.clone()))
            .collect()
    }

    /// Search a user's visible sessions by title, UUID id, or canonical gateway key.
    pub async fn search_user_sessions(
        &self,
        user_id: &str,
        query: &str,
        limit: usize,
    ) -> Vec<Session> {
        let query = query.trim();
        if query.is_empty() || limit == 0 {
            return Vec::new();
        }

        let needle = query.to_ascii_lowercase();
        let normalized_needle = normalize_session_search_text(query);
        let user_sessions = self.get_user_sessions(user_id).await;
        let mut matches = user_sessions
            .into_iter()
            .filter(|session| {
                let key =
                    self.compose_session_key(&session.platform, &session.chat_id, &session.user_id);
                session_matches_query(session, &key, &needle, &normalized_needle)
            })
            .collect::<Vec<_>>();
        matches.sort_by_key(|session| std::cmp::Reverse(session.last_active_at));
        matches.truncate(limit);
        matches
    }

    /// Get the global messages from all sessions for a user across platforms
    /// (cross-platform session continuity).
    pub async fn get_cross_platform_messages(&self, user_id: &str) -> Vec<Message> {
        let user_sessions = self.get_user_sessions(user_id).await;
        let mut all_messages: Vec<Message> = Vec::new();
        for session in &user_sessions {
            all_messages.extend(session.messages.clone());
        }
        // Sort by created_at to maintain chronological order
        all_messages
    }

    /// Remove a session entirely.
    pub async fn remove_session(&self, session_id: &str) {
        let mut sessions = self.sessions.write().await;
        if let Some(entry) = sessions.remove(session_id) {
            entry.generation.retire();
            hermes_tools::approval::clear_session(session_id);
            // Clean up user_sessions index
            let mut user_sessions = self.user_sessions.write().await;
            user_sessions
                .get_mut(&entry.session.user_id)
                .into_iter()
                .for_each(|ids| ids.retain(|id| id != session_id));
        }
    }

    /// Return the number of active sessions.
    pub async fn session_count(&self) -> usize {
        self.sessions.read().await.len()
    }

    /// Check whether a session should be reset and perform reset if needed.
    /// Called periodically or before each interaction.
    pub async fn check_and_reset_if_needed(&self, session_id: &str) -> bool {
        let mut sessions = self.sessions.write().await;
        if let Some(entry) = sessions.get_mut(session_id) {
            let session = &mut entry.session;
            if session.should_reset() {
                session.messages.clear();
                session.created_at = Timestamp::now();
                session.last_active_at = Timestamp::now();
                entry.generation.retire();
                hermes_tools::approval::clear_session(session_id);
                entry.generation = SessionGeneration::default();
                return true;
            }
        }
        false
    }

    /// Build a `SessionContext` for the given session, populating it with
    /// metadata from the session's state.
    pub async fn build_session_context(&self, session_id: &str) -> Option<SessionContext> {
        let sessions = self.sessions.read().await;
        sessions.get(session_id).map(|entry| {
            let session = &entry.session;
            let mut ctx = SessionContext::new(session);
            ctx.set_metadata("session_type", format!("{:?}", session.session_type));
            ctx.set_metadata("message_count", session.messages.len().to_string());
            ctx.set_metadata("created_at", hermes_core::time::rfc3339(session.created_at));
            if let Some(title) = &session.title {
                ctx.set_metadata("title", title.clone());
            }
            ctx
        })
    }

    /// Flush all in-memory sessions (e.g., before shutdown or persistence).
    ///
    /// Returns all sessions that were flushed.
    pub async fn flush_memories(&self) -> Vec<Session> {
        let mut sessions = self.sessions.write().await;
        let all = sessions
            .drain()
            .map(|(key, entry)| {
                entry.generation.retire();
                hermes_tools::approval::clear_session(&key);
                entry.session
            })
            .collect();

        let mut user_sessions = self.user_sessions.write().await;
        user_sessions.clear();

        all
    }

    /// Return all current session snapshots with their canonical keys.
    pub async fn all_sessions(&self) -> Vec<(String, Session)> {
        let sessions = self.sessions.read().await;
        sessions
            .iter()
            .map(|(key, entry)| (key.clone(), entry.session.clone()))
            .collect()
    }

    /// Expire idle sessions according to their reset policy.
    ///
    /// Returns the removed session snapshots with their canonical keys.
    pub async fn expire_idle_session_snapshots(&self) -> Vec<(String, Session)> {
        let mut sessions = self.sessions.write().await;
        let op_locks = self.session_locks.read().await;
        let stale_ids: Vec<String> = sessions
            .iter()
            .filter(|(id, entry)| {
                entry.session.should_reset() && op_locks.get(*id).and_then(Weak::upgrade).is_none()
            })
            .map(|(id, _)| id.clone())
            .collect();
        drop(op_locks);
        if stale_ids.is_empty() {
            return Vec::new();
        }
        let mut user_sessions = self.user_sessions.write().await;
        let mut expired = Vec::with_capacity(stale_ids.len());
        for id in stale_ids {
            let entry = sessions
                .remove(&id)
                .expect("stale id came from sessions under the same write lock");
            entry.generation.retire();
            let session = entry.session;
            hermes_tools::approval::clear_session(&id);
            user_sessions
                .get_mut(&session.user_id)
                .into_iter()
                .for_each(|ids| ids.retain(|existing| existing != &id));
            expired.push((id, session));
        }

        expired
    }

    pub(crate) async fn idle_session_generations(&self) -> Vec<(String, SessionGeneration)> {
        self.sessions
            .read()
            .await
            .iter()
            .filter(|(_, entry)| entry.session.should_reset())
            .map(|(key, entry)| (key.clone(), entry.generation.clone()))
            .collect()
    }

    pub(crate) async fn expire_idle_session_with_browser(
        &self,
        key: &str,
        generation: &SessionGeneration,
        browsers: &BrowserRetirer,
    ) -> Result<Option<Session>, &'static str> {
        let _op = self.session_op_lock(key).await.lock_owned().await;
        let mut boundary = SessionBoundary::new(Some(browsers));
        loop {
            let mut sessions = self.sessions.write().await;
            let Some(entry) = sessions.get(key) else {
                return Ok(None);
            };
            let session = &entry.session;
            if &entry.generation != generation || !session.should_reset() {
                return Ok(None);
            }
            let mut user_sessions = self.user_sessions.write().await;
            if !boundary.try_finish(key, Some(&entry.generation))? {
                drop(user_sessions);
                drop(sessions);
                boundary.wait_for_slot().await?;
                continue;
            }
            user_sessions
                .get_mut(&session.user_id)
                .into_iter()
                .for_each(|ids| ids.retain(|id| id != key));
            return Ok(sessions.remove(key).map(|entry| entry.session));
        }
    }

    /// Expire idle sessions according to their reset policy.
    ///
    /// Returns the number of removed sessions.
    pub async fn expire_idle_sessions(&self) -> usize {
        self.expire_idle_session_snapshots().await.len()
    }

    /// Infer whether a chat_id represents a group chat or a direct message.
    fn infer_session_type(chat_id: &str) -> SessionType {
        let trimmed = chat_id.trim();
        if trimmed.starts_with('-') || trimmed.ends_with("@g.us") || has_group_chat_prefix(trimmed)
        {
            SessionType::Group
        } else {
            SessionType::Dm
        }
    }
}

fn has_group_chat_prefix(chat_id: &str) -> bool {
    let bytes = chat_id.as_bytes();
    if bytes.len() < 5 || !bytes[..5].eq_ignore_ascii_case(b"group") {
        return false;
    }
    match bytes.get(5) {
        None => true,
        Some(b) => b.is_ascii_digit() || matches!(b, b':' | b'_' | b'-' | b'.' | b'/'),
    }
}

fn is_slack_shared_channel(platform: &str, chat_id: &str) -> bool {
    platform.eq_ignore_ascii_case("slack")
        && matches!(
            chat_id.trim().as_bytes().first(),
            Some(b'C' | b'c' | b'G' | b'g')
        )
}

fn normalize_session_title(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|title| !title.is_empty())
        .map(ToOwned::to_owned)
}

fn normalize_session_search_text(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

fn session_matches_query(
    session: &Session,
    key: &str,
    needle: &str,
    normalized_needle: &str,
) -> bool {
    let mut haystacks = vec![
        session.id.as_str(),
        session.platform.as_str(),
        session.chat_id.as_str(),
        key,
    ];
    if let Some(title) = &session.title {
        haystacks.push(title.as_str());
    }

    haystacks.iter().any(|haystack| {
        let lower = haystack.to_ascii_lowercase();
        lower.contains(needle)
            || (!normalized_needle.is_empty()
                && normalize_session_search_text(haystack).contains(normalized_needle))
    })
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_message_count;
#[cfg(test)]
mod tests_privacy;
#[cfg(test)]
mod tests_redact_regex;
#[cfg(test)]
mod tests_store;
