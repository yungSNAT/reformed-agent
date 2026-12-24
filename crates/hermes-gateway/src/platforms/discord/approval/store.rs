use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::Instant;

use hermes_tools::approval::ApprovalChoice;

use crate::pairing::{PairingManager, PairingState};

use super::super::channel_auth::DiscordInteractionAuthPolicy;
use super::super::trust_context::explicit_id_matches;
use super::super::InteractionData;
use super::card::{
    parse_discord_approval_custom_id, DiscordApprovalAction, DiscordParsedApprovalCustomId,
};

const DISCORD_MESSAGE_COMPONENT_INTERACTION_TYPE: u8 = 3;
const DISCORD_BUTTON_COMPONENT_TYPE: u8 = 2;
const DEFAULT_MAX_PENDING_PROMPTS: usize = 1024;
const DEFAULT_MAX_RESOLVED_PROMPTS: usize = 2048;

/// Stored metadata binding an offered Discord approval prompt to its exact
/// message, channel/thread, offered choices, and lifetime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordOfferedApprovalPrompt {
    pub approval_id: String,
    pub request_id: String,
    pub session_key: String,
    pub channel_id: String,
    pub message_id: String,
    pub guild_id: Option<String>,
    pub bot_author_id: Option<String>,
    pub authorized_actor_id: Option<String>,
    pub offered_choices: BTreeSet<DiscordApprovalAction>,
    pub expires_at: Instant,
}

/// Reason a Discord approval component callback was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordApprovalCallbackRejection {
    InvalidCallback,
    Unauthorized,
    UnknownPrompt,
    Replayed,
    Expired,
    ChannelMismatch,
    MessageMismatch,
    ChoiceNotOffered,
}

impl DiscordApprovalCallbackRejection {
    /// Non-leaking ephemeral response text shown to the interacting user.
    #[must_use]
    pub const fn ephemeral_message(self) -> &'static str {
        match self {
            Self::InvalidCallback => "Invalid approval interaction.",
            Self::Unauthorized => "You are not authorized to respond to this approval.",
            Self::UnknownPrompt => "This approval prompt is no longer active.",
            Self::Replayed => "This approval prompt has already been resolved.",
            Self::Expired => "This approval prompt has expired.",
            Self::ChannelMismatch | Self::MessageMismatch => {
                "This approval prompt is not valid in this channel or message."
            }
            Self::ChoiceNotOffered => "That approval choice is not available on this prompt.",
        }
    }
}

/// Verified approval callback ready to resolve the gateway command approval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordVerifiedApprovalCallback {
    pub approval_id: String,
    pub request_id: String,
    pub session_key: String,
    pub channel_id: String,
    pub message_id: String,
    pub action: DiscordApprovalAction,
    pub choice: ApprovalChoice,
    pub actor_user_id: String,
}

/// High-level result of handling an incoming Discord component interaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordApprovalCallbackOutcome {
    /// Interaction did not target an approval prompt button.
    Ignored,
    /// Approval interaction failed verification and was rejected.
    Rejected(DiscordApprovalCallbackRejection),
    /// Approval interaction passed verification and resolved the bound prompt.
    Resolved {
        callback: DiscordVerifiedApprovalCallback,
        resolved_count: usize,
    },
}

/// Bounded in-memory registry of active and recently resolved Discord approval prompts.
#[derive(Debug, Clone)]
pub struct DiscordApprovalPromptStore {
    pending: HashMap<String, DiscordOfferedApprovalPrompt>,
    pending_order: VecDeque<String>,
    resolved: HashSet<String>,
    resolved_order: VecDeque<String>,
    max_pending: usize,
    max_resolved: usize,
}

impl DiscordApprovalPromptStore {
    /// Create a prompt store with default bounded capacities.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_PENDING_PROMPTS, DEFAULT_MAX_RESOLVED_PROMPTS)
    }

    /// Create a prompt store with explicit bounded pending and replay-tracking capacities.
    #[must_use]
    pub fn with_limits(max_pending: usize, max_resolved: usize) -> Self {
        Self {
            pending: HashMap::new(),
            pending_order: VecDeque::new(),
            resolved: HashSet::new(),
            resolved_order: VecDeque::new(),
            max_pending: max_pending.max(1),
            max_resolved: max_resolved.max(1),
        }
    }

    /// Number of currently tracked pending prompts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether there are no pending approval prompts.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Record a newly sent approval prompt, pruning expired entries and bounding memory.
    pub fn record(&mut self, prompt: DiscordOfferedApprovalPrompt, now: Instant) {
        self.prune_expired(now);
        if now >= prompt.expires_at || self.resolved.contains(&prompt.approval_id) {
            return;
        }
        let id = prompt.approval_id.clone();
        if self.pending.contains_key(&id) {
            self.pending_order.retain(|existing| existing != &id);
        } else {
            while let Some(oldest) = (self.pending.len() >= self.max_pending)
                .then(|| self.pending_order.pop_front())
                .flatten()
            {
                self.pending.remove(&oldest);
            }
        }
        self.pending.insert(id.clone(), prompt);
        self.pending_order.push_back(id);
    }

    /// Remove expired entries from the pending table.
    pub fn prune_expired(&mut self, now: Instant) {
        self.pending.retain(|_, prompt| prompt.expires_at > now);
        self.pending_order
            .retain(|id| self.pending.contains_key(id));
    }

    /// Verify a Discord component callback against stored prompt bindings and consume it
    /// atomically when valid.
    ///
    /// Invalid, unauthorized, cross-channel, message-mismatched, or unoffered-choice
    /// callbacks leave the pending prompt untouched so legitimate operators are not
    /// locked out by forged or unauthorized clicks.
    pub fn verify_and_consume(
        &mut self,
        now: Instant,
        interaction: &InteractionData,
        expected_application_id: Option<&str>,
        auth_policy: &DiscordInteractionAuthPolicy,
        pairing: Option<&PairingManager>,
    ) -> Result<Option<DiscordVerifiedApprovalCallback>, DiscordApprovalCallbackRejection> {
        let Some(parsed) = parse_approval_interaction(interaction, expected_application_id)? else {
            return Ok(None);
        };
        let actor_user_id = authorize_actor(interaction, auth_policy, pairing)?;
        if self.resolved.contains(&parsed.approval_id) {
            return Err(DiscordApprovalCallbackRejection::Replayed);
        }
        let Entry::Occupied(entry) = self.pending.entry(parsed.approval_id) else {
            return Err(DiscordApprovalCallbackRejection::UnknownPrompt);
        };
        verify_prompt_binding(entry.get(), interaction, &actor_user_id, parsed.action)?;
        if now >= entry.get().expires_at {
            let expired_id = entry.remove().approval_id;
            self.pending_order.retain(|id| id != &expired_id);
            return Err(DiscordApprovalCallbackRejection::Expired);
        }
        let consumed = entry.remove();
        self.pending_order.retain(|id| id != &consumed.approval_id);
        self.record_resolved(consumed.approval_id.clone());
        Ok(Some(build_verified_callback(
            consumed,
            parsed.action,
            actor_user_id,
        )))
    }

    fn record_resolved(&mut self, approval_id: String) {
        while let Some(oldest) = (self.resolved.len() >= self.max_resolved)
            .then(|| self.resolved_order.pop_front())
            .flatten()
        {
            self.resolved.remove(&oldest);
        }
        self.resolved.insert(approval_id.clone());
        self.resolved_order.push_back(approval_id);
    }
}

impl Default for DiscordApprovalPromptStore {
    fn default() -> Self {
        Self::new()
    }
}

fn build_verified_callback(
    consumed: DiscordOfferedApprovalPrompt,
    action: DiscordApprovalAction,
    actor_user_id: String,
) -> DiscordVerifiedApprovalCallback {
    DiscordVerifiedApprovalCallback {
        approval_id: consumed.approval_id,
        request_id: consumed.request_id,
        session_key: consumed.session_key,
        channel_id: consumed.channel_id,
        message_id: consumed.message_id,
        action,
        choice: action.to_approval_choice(),
        actor_user_id,
    }
}

fn parse_approval_interaction(
    interaction: &InteractionData,
    expected_application_id: Option<&str>,
) -> Result<Option<DiscordParsedApprovalCustomId>, DiscordApprovalCallbackRejection> {
    let Some(custom_id) = interaction.custom_id.as_deref() else {
        return Ok(None);
    };
    let Some(parsed) = parse_discord_approval_custom_id(custom_id)? else {
        return Ok(None);
    };
    if interaction.interaction_type != DISCORD_MESSAGE_COMPONENT_INTERACTION_TYPE
        || interaction.component_type != Some(DISCORD_BUTTON_COMPONENT_TYPE)
    {
        return Err(DiscordApprovalCallbackRejection::InvalidCallback);
    }
    if let Some(expected_app) = expected_application_id {
        let expected_app = expected_app.trim();
        if expected_app.is_empty() || interaction.application_id.trim() != expected_app {
            return Err(DiscordApprovalCallbackRejection::InvalidCallback);
        }
    }
    Ok(Some(parsed))
}

fn normalized_opt(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

fn authorize_actor(
    interaction: &InteractionData,
    auth_policy: &DiscordInteractionAuthPolicy,
    pairing: Option<&PairingManager>,
) -> Result<String, DiscordApprovalCallbackRejection> {
    if interaction.user_is_bot {
        return Err(DiscordApprovalCallbackRejection::Unauthorized);
    }
    let Some(user_id) = normalized_opt(interaction.user_id.as_deref()) else {
        return Err(DiscordApprovalCallbackRejection::Unauthorized);
    };
    if !auth_policy.has_identity_policy() {
        return Ok(user_id.to_string());
    }
    let user_allowed = explicit_id_matches(user_id, &auth_policy.allowed_user_ids)
        || pairing
            .and_then(|manager| manager.state(user_id))
            .is_some_and(|state| state == PairingState::Approved);
    let role_allowed = normalized_opt(interaction.guild_id.as_deref()).is_some()
        && interaction
            .member_role_ids
            .iter()
            .any(|role_id| explicit_id_matches(role_id, &auth_policy.allowed_role_ids));
    if !user_allowed && !role_allowed {
        return Err(DiscordApprovalCallbackRejection::Unauthorized);
    }
    Ok(user_id.to_string())
}

fn verify_prompt_binding(
    prompt: &DiscordOfferedApprovalPrompt,
    interaction: &InteractionData,
    actor_user_id: &str,
    action: DiscordApprovalAction,
) -> Result<(), DiscordApprovalCallbackRejection> {
    if prompt
        .authorized_actor_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|expected_actor| expected_actor.is_empty() || actor_user_id != expected_actor)
    {
        return Err(DiscordApprovalCallbackRejection::Unauthorized);
    }
    verify_message_binding(prompt, interaction)?;
    verify_channel_binding(prompt, interaction)?;
    if !prompt.offered_choices.contains(&action) {
        return Err(DiscordApprovalCallbackRejection::ChoiceNotOffered);
    }
    Ok(())
}

fn verify_message_binding(
    prompt: &DiscordOfferedApprovalPrompt,
    interaction: &InteractionData,
) -> Result<(), DiscordApprovalCallbackRejection> {
    let Some(message_id) = interaction
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Err(DiscordApprovalCallbackRejection::MessageMismatch);
    };
    if message_id != prompt.message_id {
        return Err(DiscordApprovalCallbackRejection::MessageMismatch);
    }
    if let Some(expected_bot) = prompt.bot_author_id.as_deref() {
        let expected_bot = expected_bot.trim();
        if expected_bot.is_empty()
            || normalized_opt(interaction.message_author_id.as_deref()) != Some(expected_bot)
        {
            return Err(DiscordApprovalCallbackRejection::MessageMismatch);
        }
    }
    Ok(())
}

fn verify_channel_binding(
    prompt: &DiscordOfferedApprovalPrompt,
    interaction: &InteractionData,
) -> Result<(), DiscordApprovalCallbackRejection> {
    let Some(channel_id) = normalized_opt(interaction.channel_id.as_deref()) else {
        return Err(DiscordApprovalCallbackRejection::ChannelMismatch);
    };
    if channel_id != prompt.channel_id {
        return Err(DiscordApprovalCallbackRejection::ChannelMismatch);
    }
    if let Some(msg_channel) = interaction.message_channel_id.as_deref() {
        if msg_channel.trim() != prompt.channel_id {
            return Err(DiscordApprovalCallbackRejection::ChannelMismatch);
        }
    }
    let expected_guild = match prompt.guild_id.as_deref() {
        Some(id) => Some(
            normalized_opt(Some(id)).ok_or(DiscordApprovalCallbackRejection::ChannelMismatch)?,
        ),
        None => None,
    };
    if normalized_opt(interaction.guild_id.as_deref()) != expected_guild {
        return Err(DiscordApprovalCallbackRejection::ChannelMismatch);
    }
    Ok(())
}
