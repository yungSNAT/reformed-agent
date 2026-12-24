//! Bound Slack Block Kit approval prompt state and callback verification.

use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use hermes_core::errors::GatewayError;
use hermes_tools::approval::{self, ApprovalChoice, GatewayApprovalRequest};

use super::approval_callback::{parse_callback, validate_binding, validate_choice_and_token};
use super::approval_cards::{
    escape_slack_mrkdwn, render_slack_approval_card, SlackApprovalCard, SlackApprovalCardOptions,
    SlackApprovalChoice, SlackApprovalRenderMode,
};
use super::session_title::require_non_empty_field;
use super::{InteractivePayload, SlackAdapter};

/// Default lifetime (5 minutes) for an interactive Slack approval prompt.
pub const DEFAULT_SLACK_APPROVAL_TTL_MS: i64 = 5 * 60 * 1_000;

/// Maximum number of active approval prompts retained in memory per store.
pub const MAX_PENDING_SLACK_APPROVALS: usize = 1_024;

/// Binding metadata constraining who and where a Slack approval card may be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackApprovalTarget {
    pub channel_id: String,
    pub thread_ts: Option<String>,
    pub authorized_actors: BTreeSet<String>,
    pub expected_bot_id: Option<String>,
    pub ttl_ms: i64,
}

impl SlackApprovalTarget {
    /// Creates a target bound to `channel_id` and one initial `authorized_actor`.
    #[must_use]
    pub fn new(channel_id: impl Into<String>, authorized_actor: impl Into<String>) -> Self {
        let mut authorized_actors = BTreeSet::new();
        let actor = authorized_actor.into();
        let trimmed = actor.trim();
        if !trimmed.is_empty() {
            authorized_actors.insert(trimmed.to_owned());
        }
        Self {
            channel_id: channel_id.into(),
            thread_ts: None,
            authorized_actors,
            expected_bot_id: None,
            ttl_ms: DEFAULT_SLACK_APPROVAL_TTL_MS,
        }
    }

    /// Binds the approval card strictly to `thread_ts`.
    #[must_use]
    pub fn with_thread_ts(mut self, thread_ts: impl Into<String>) -> Self {
        self.thread_ts = Some(thread_ts.into());
        self
    }

    /// Adds an additional authorized Slack actor user ID.
    #[must_use]
    pub fn with_authorized_actor(mut self, actor: impl Into<String>) -> Self {
        let actor = actor.into();
        let trimmed = actor.trim();
        if !trimmed.is_empty() {
            self.authorized_actors.insert(trimmed.to_owned());
        }
        self
    }

    /// Requires callbacks to originate from messages authored by `bot_id`.
    #[must_use]
    pub fn with_expected_bot_id(mut self, bot_id: impl Into<String>) -> Self {
        self.expected_bot_id = Some(bot_id.into());
        self
    }

    /// Overrides the prompt expiry lifetime in milliseconds.
    #[must_use]
    pub fn with_ttl_ms(mut self, ttl_ms: i64) -> Self {
        self.ttl_ms = ttl_ms;
        self
    }
}

/// Reason a Slack interactive callback was rejected by approval verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SlackApprovalRejection {
    NotApprovalAction,
    InvalidPayload,
    ContainerMismatch,
    BotMismatch,
    UnknownOrReplayedPrompt,
    ExpiredPrompt,
    ChannelMismatch,
    ThreadMismatch,
    MessageTsMismatch,
    UnauthorizedActor,
    UnofferedChoice,
    InvalidToken,
}

impl fmt::Display for SlackApprovalRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::NotApprovalAction => "interactive payload is not an approval action",
            Self::InvalidPayload => "interactive approval payload is malformed",
            Self::ContainerMismatch => "Slack container metadata does not match message or channel",
            Self::BotMismatch => "message bot_id does not match expected bot",
            Self::UnknownOrReplayedPrompt => "approval prompt is unknown or was already consumed",
            Self::ExpiredPrompt => "approval prompt has expired",
            Self::ChannelMismatch => "callback channel does not match bound channel",
            Self::ThreadMismatch => "callback thread does not match bound thread",
            Self::MessageTsMismatch => "callback message ts does not match bound prompt message",
            Self::UnauthorizedActor => "actor is not authorized to resolve this approval prompt",
            Self::UnofferedChoice => "requested approval choice was not offered on this card",
            Self::InvalidToken => "approval button token does not match offered choice",
        };
        f.write_str(message)
    }
}

impl std::error::Error for SlackApprovalRejection {}

/// Verified, single-use approval decision extracted from a Slack callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackVerifiedApprovalAction {
    pub prompt_id: String,
    pub session_key: String,
    pub request_id: String,
    pub choice: ApprovalChoice,
    pub actor_id: String,
    pub channel_id: String,
    pub thread_ts: Option<String>,
    pub message_ts: String,
}

/// Result of verifying a Slack `block_actions` payload against stored prompts.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum SlackApprovalVerification {
    Verified(SlackVerifiedApprovalAction),
    Rejected(SlackApprovalRejection),
}

/// Outcome of handling a Slack approval callback against gateway approval queues.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum SlackApprovalInteractionOutcome {
    Resolved {
        action: SlackVerifiedApprovalAction,
        resolved_count: usize,
    },
    Rejected(SlackApprovalRejection),
}

/// Receipt returned when a Slack Block Kit approval card is posted and bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackSentApprovalCard {
    pub message_ts: String,
    pub prompt_id: String,
    pub render_mode: SlackApprovalRenderMode,
    pub offered_choices: BTreeSet<SlackApprovalChoice>,
}

#[derive(Debug, Clone)]
pub(super) struct StoredApprovalPrompt {
    pub(super) session_key: String,
    pub(super) request_id: String,
    pub(super) channel_id: String,
    pub(super) thread_ts: Option<String>,
    pub(super) message_ts: String,
    pub(super) expected_bot_id: Option<String>,
    pub(super) authorized_actors: BTreeSet<String>,
    pub(super) offered_choices: BTreeSet<SlackApprovalChoice>,
    pub(super) button_tokens: BTreeMap<SlackApprovalChoice, String>,
    pub(super) expires_at_ms: i64,
}

struct ValidatedTarget {
    channel_id: String,
    thread_ts: Option<String>,
    expected_bot_id: Option<String>,
    authorized_actors: BTreeSet<String>,
    ttl_ms: i64,
}

fn validate_optional_field(
    field: &str,
    value: Option<&str>,
) -> Result<Option<String>, GatewayError> {
    value
        .map(|raw| require_non_empty_field(field, raw).map(str::to_owned))
        .transpose()
}

fn validate_target(target: &SlackApprovalTarget) -> Result<ValidatedTarget, GatewayError> {
    let channel_id = require_non_empty_field("approval channel_id", &target.channel_id)?.to_owned();
    let thread_ts = validate_optional_field("approval thread_ts", target.thread_ts.as_deref())?;
    let expected_bot_id = validate_optional_field(
        "approval expected_bot_id",
        target.expected_bot_id.as_deref(),
    )?;
    let authorized_actors: BTreeSet<String> = target
        .authorized_actors
        .iter()
        .map(|actor| actor.trim())
        .filter(|actor| !actor.is_empty() && *actor != "*")
        .map(str::to_owned)
        .collect();
    if authorized_actors.is_empty() {
        return Err(GatewayError::Auth(
            "Slack approval card requires at least one authorized actor".into(),
        ));
    }
    if target.ttl_ms <= 0 {
        return Err(GatewayError::Platform(
            "Slack approval card ttl_ms must be positive".into(),
        ));
    }
    Ok(ValidatedTarget {
        channel_id,
        thread_ts,
        expected_bot_id,
        authorized_actors,
        ttl_ms: target.ttl_ms,
    })
}

/// Thread-safe bounded store binding Slack approval cards to their prompt
/// `ts`, channel, thread, authorized actors, offered choices, and expiry.
#[derive(Debug)]
pub struct SlackApprovalCardStore {
    entries: Mutex<BTreeMap<String, StoredApprovalPrompt>>,
    max_pending: usize,
}

impl Default for SlackApprovalCardStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SlackApprovalCardStore {
    /// Creates an empty store with [`MAX_PENDING_SLACK_APPROVALS`] capacity.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_pending(MAX_PENDING_SLACK_APPROVALS)
    }

    /// Creates an empty store bounded to `max_pending` active prompts (at least 1).
    #[must_use]
    pub fn with_max_pending(max_pending: usize) -> Self {
        Self {
            entries: Mutex::new(BTreeMap::new()),
            max_pending: max_pending.max(1),
        }
    }

    fn lock_entries(
        &self,
    ) -> Result<MutexGuard<'_, BTreeMap<String, StoredApprovalPrompt>>, GatewayError> {
        self.entries
            .lock()
            .map_err(|_| GatewayError::Platform("Slack approval card store lock poisoned".into()))
    }

    /// Registers a posted approval card so incoming callbacks can be verified.
    pub fn register(
        &self,
        card: &SlackApprovalCard,
        target: &SlackApprovalTarget,
        message_ts: &str,
        request: &GatewayApprovalRequest,
        now_ms: i64,
    ) -> Result<(), GatewayError> {
        let validated = validate_target(target)?;
        let message_ts = require_non_empty_field("approval message_ts", message_ts)?.to_owned();
        let prompt_id = validate_card_for_register(card, request)?;
        let mut entries = self.lock_entries()?;
        entries.retain(|_, prompt| prompt.expires_at_ms > now_ms);
        if !entries.contains_key(prompt_id) && entries.len() >= self.max_pending {
            if let Some(evict_key) = entries
                .iter()
                .min_by_key(|(_, prompt)| prompt.expires_at_ms)
                .map(|(key, _)| key.clone())
            {
                entries.remove(&evict_key);
            }
        }
        entries.insert(
            prompt_id.to_owned(),
            StoredApprovalPrompt {
                session_key: request.session_key.trim().to_owned(),
                request_id: request.request_id.trim().to_owned(),
                channel_id: validated.channel_id,
                thread_ts: validated.thread_ts,
                message_ts,
                expected_bot_id: validated.expected_bot_id,
                authorized_actors: validated.authorized_actors,
                offered_choices: card.offered_choices.clone(),
                button_tokens: card.button_tokens.clone(),
                expires_at_ms: now_ms.saturating_add(validated.ttl_ms),
            },
        );
        Ok(())
    }

    /// Verifies and atomically consumes a matching Slack approval callback.
    ///
    /// Rejected unauthorized or mismatched callbacks leave pending non-expired
    /// prompts intact so unprivileged participants cannot cancel active prompts.
    pub fn verify_interaction(
        &self,
        payload: &InteractivePayload,
        now_ms: i64,
    ) -> Result<SlackApprovalVerification, GatewayError> {
        let callback = match parse_callback(payload) {
            Ok(callback) => callback,
            Err(rejection) => return Ok(SlackApprovalVerification::Rejected(rejection)),
        };
        let mut entries = self.lock_entries()?;
        let Entry::Occupied(entry) = entries.entry(callback.prompt_id.to_owned()) else {
            return Ok(SlackApprovalVerification::Rejected(
                SlackApprovalRejection::UnknownOrReplayedPrompt,
            ));
        };
        if now_ms >= entry.get().expires_at_ms {
            entry.remove();
            return Ok(SlackApprovalVerification::Rejected(
                SlackApprovalRejection::ExpiredPrompt,
            ));
        }
        if let Err(rejection) = validate_binding(entry.get(), &callback).and_then(|()| {
            validate_choice_and_token(entry.get(), callback.claimed_choice, callback.button_secret)
        }) {
            return Ok(SlackApprovalVerification::Rejected(rejection));
        }
        let consumed = entry.remove();
        Ok(SlackApprovalVerification::Verified(
            SlackVerifiedApprovalAction {
                prompt_id: callback.prompt_id.to_owned(),
                session_key: consumed.session_key,
                request_id: consumed.request_id,
                choice: callback.claimed_choice.to_approval_choice(),
                actor_id: callback.actor_id.to_owned(),
                channel_id: consumed.channel_id,
                thread_ts: consumed.thread_ts,
                message_ts: consumed.message_ts,
            },
        ))
    }

    /// Verifies a Slack approval callback and resolves the bound gateway request.
    pub fn handle_interaction(
        &self,
        payload: &InteractivePayload,
        now_ms: i64,
    ) -> Result<SlackApprovalInteractionOutcome, GatewayError> {
        match self.verify_interaction(payload, now_ms)? {
            SlackApprovalVerification::Verified(action) => {
                let resolved_count = approval::resolve_gateway_approval_card(
                    &action.session_key,
                    action.choice,
                    &action.request_id,
                );
                Ok(SlackApprovalInteractionOutcome::Resolved {
                    action,
                    resolved_count,
                })
            }
            SlackApprovalVerification::Rejected(rejection) => {
                Ok(SlackApprovalInteractionOutcome::Rejected(rejection))
            }
        }
    }

    /// Returns the number of currently stored approval prompts.
    pub fn pending_count(&self) -> Result<usize, GatewayError> {
        Ok(self.lock_entries()?.len())
    }

    /// Removes expired prompts and returns how many were pruned.
    pub fn prune_expired(&self, now_ms: i64) -> Result<usize, GatewayError> {
        let mut entries = self.lock_entries()?;
        let before = entries.len();
        entries.retain(|_, prompt| prompt.expires_at_ms > now_ms);
        Ok(before - entries.len())
    }
}

fn validate_card_for_register<'a>(
    card: &'a SlackApprovalCard,
    request: &GatewayApprovalRequest,
) -> Result<&'a str, GatewayError> {
    let prompt_id = require_non_empty_field("approval prompt_id", &card.prompt_id)?;
    if prompt_id.contains(':') {
        return Err(GatewayError::Platform(
            "Slack approval prompt_id must not contain ':'".into(),
        ));
    }
    let _ = require_non_empty_field("approval session_key", &request.session_key)?;
    let _ = require_non_empty_field("approval request_id", &request.request_id)?;
    let deny_ok = card.offered_choices.contains(&SlackApprovalChoice::Deny)
        && (!card.is_deny_only() || card.offered_choices.len() == 1);
    let valid_tokens = deny_ok
        && card.offered_choices.len() == card.button_tokens.len()
        && card.offered_choices.iter().all(|choice| {
            card.button_tokens
                .get(choice)
                .is_some_and(|tok| !tok.is_empty() && tok.trim() == tok && !tok.contains(':'))
        });
    if !valid_tokens {
        return Err(GatewayError::Platform(
            "Slack approval card choices and button_tokens are invalid".into(),
        ));
    }
    Ok(prompt_id)
}

fn validate_post_thread_and_bot(
    msg: Option<&serde_json::Value>,
    target: &ValidatedTarget,
) -> Result<Option<String>, GatewayError> {
    let thread_matches = match (&target.thread_ts, msg) {
        (Some(expected), Some(msg_obj)) => {
            msg_obj.get("thread_ts").and_then(serde_json::Value::as_str) == Some(expected.as_str())
        }
        (Some(_), None) => false,
        (None, Some(msg_obj)) => matches!(
            msg_obj.get("thread_ts"),
            None | Some(serde_json::Value::Null)
        ),
        (None, None) => true,
    };
    if !thread_matches {
        return Err(GatewayError::SendFailed(
            "Slack chat.postMessage returned mismatched thread_ts".into(),
        ));
    }
    let response_bot_id = match msg.and_then(|msg_obj| msg_obj.get("bot_id")) {
        None | Some(serde_json::Value::Null) => None,
        Some(val) => {
            let id = val
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    GatewayError::SendFailed(
                        "Slack chat.postMessage returned invalid bot_id".into(),
                    )
                })?;
            Some(id.to_owned())
        }
    };
    if let Some(expected) = &target.expected_bot_id {
        if response_bot_id.as_deref() != Some(expected.as_str()) {
            return Err(GatewayError::SendFailed(
                "Slack chat.postMessage returned missing or mismatched bot_id".into(),
            ));
        }
    }
    Ok(response_bot_id)
}

fn validate_post_response(
    response: &serde_json::Value,
    target: &ValidatedTarget,
) -> Result<(String, Option<String>), GatewayError> {
    let channel = response
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    if channel != Some(target.channel_id.as_str()) {
        return Err(GatewayError::SendFailed(
            "Slack chat.postMessage returned missing or mismatched channel".into(),
        ));
    }
    let raw_msg = response.get("message");
    if raw_msg.is_some_and(|val| !val.is_null() && !val.is_object()) {
        return Err(GatewayError::SendFailed(
            "Slack chat.postMessage returned invalid message object".into(),
        ));
    }
    let response_bot_id = validate_post_thread_and_bot(raw_msg.filter(|v| v.is_object()), target)?;
    let ts = response
        .get("ts")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|ts| !ts.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| GatewayError::SendFailed("Slack chat.postMessage returned no ts".into()))?;
    Ok((ts, response_bot_id))
}

impl SlackAdapter {
    /// Sends a verbatim-or-deny-only Block Kit approval card and binds it in `store`.
    pub async fn send_approval_card(
        &self,
        store: &SlackApprovalCardStore,
        target: &SlackApprovalTarget,
        request: &GatewayApprovalRequest,
        options: &SlackApprovalCardOptions,
        now_ms: i64,
    ) -> Result<SlackSentApprovalCard, GatewayError> {
        let validated = validate_target(target)?;
        let card = render_slack_approval_card(request, options);
        let _ = validate_card_for_register(&card, request)?;
        let mut body = serde_json::json!({
            "channel": validated.channel_id,
            "text": card.fallback_text,
            "blocks": card.blocks,
            "parse": "none",
            "unfurl_links": false,
            "unfurl_media": false,
        });
        if let Some(thread_ts) = &validated.thread_ts {
            body["thread_ts"] = serde_json::Value::String(thread_ts.clone());
        }
        let response = self.post_slack_api_json("chat.postMessage", &body).await?;
        let (message_ts, response_bot_id) = validate_post_response(&response, &validated)?;
        let mut bound_target = target.clone();
        if bound_target.expected_bot_id.is_none() {
            bound_target.expected_bot_id = response_bot_id;
        }
        store.register(&card, &bound_target, &message_ts, request, now_ms)?;
        Ok(SlackSentApprovalCard {
            message_ts,
            prompt_id: card.prompt_id,
            render_mode: card.render_mode,
            offered_choices: card.offered_choices,
        })
    }

    /// Clears interactive buttons from a resolved or expired approval card via `chat.update`.
    pub async fn retire_approval_card(
        &self,
        channel: &str,
        message_ts: &str,
        summary: &str,
    ) -> Result<(), GatewayError> {
        let channel = require_non_empty_field("channel", channel)?;
        let message_ts = require_non_empty_field("message_ts", message_ts)?;
        let body = serde_json::json!({
            "channel": channel,
            "ts": message_ts,
            "text": escape_slack_mrkdwn(summary),
            "blocks": [],
        });
        self.post_slack_api_json("chat.update", &body).await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/approval_store_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/approval_wire_tests.rs"]
mod wire_tests;
