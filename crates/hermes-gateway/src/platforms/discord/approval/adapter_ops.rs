use std::collections::BTreeSet;
use std::time::Instant;

use hermes_core::errors::GatewayError;
use hermes_tools::approval::{self, ApprovalChoice, GatewayApprovalRequest};
use uuid::Uuid;

use crate::pairing::PairingManager;

use super::super::channel_auth::DiscordInteractionAuthPolicy;
use super::super::core_config::{
    discord_message_body, metadata_marks_non_conversational, reply_to_message_id_for_metadata,
    target_channel_id_for_metadata, DiscordAllowedMentions, DiscordSendMetadata,
};
use super::super::{
    discord_response_json_limited, validate_discord_path_segment, DiscordAdapter, DiscordMessage,
    InteractionData,
};
use super::card::{
    render_discord_approval_card, DiscordApprovalAction, DiscordApprovalCardMode,
    DiscordApprovalCardOptions,
};
use super::store::{
    DiscordApprovalCallbackOutcome, DiscordApprovalCallbackRejection, DiscordOfferedApprovalPrompt,
    DiscordVerifiedApprovalCallback,
};

const DISCORD_EPHEMERAL_MESSAGE_FLAG: u32 = 64;

/// Metadata returned when an approval prompt has been sent and bound in Discord.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordSentApprovalPrompt {
    pub approval_id: String,
    pub message_id: String,
    pub channel_id: String,
    pub offered_choices: BTreeSet<DiscordApprovalAction>,
    pub mode: DiscordApprovalCardMode,
}

impl DiscordAdapter {
    /// Send a verbatim-or-deny-only Discord approval card and bind its message ID,
    /// channel/thread ID, and offered choices for strict callback verification.
    pub async fn send_approval_request(
        &self,
        channel_id: &str,
        request: &GatewayApprovalRequest,
        metadata: Option<&DiscordSendMetadata>,
        options: DiscordApprovalCardOptions,
    ) -> Result<DiscordSentApprovalPrompt, GatewayError> {
        self.ensure_liveness_healthy()?;
        self.ensure_approval_store_healthy()?;
        let (target_channel_id, now, expires_at) =
            validate_approval_send_inputs(channel_id, request, metadata, &options)?;

        let approval_id = Uuid::new_v4().simple().to_string();
        let card = render_discord_approval_card(&approval_id, request, &options);
        let body = build_approval_message_payload(&card.content, card.components, metadata);
        let msg = self.post_approval_message(target_channel_id, &body).await?;
        let (message_id, bot_author_id) =
            validate_approval_message_response(&msg, target_channel_id)?;
        let prompt = DiscordOfferedApprovalPrompt {
            approval_id: approval_id.clone(),
            request_id: request.request_id.clone(),
            session_key: request.session_key.clone(),
            channel_id: target_channel_id.to_string(),
            message_id: message_id.clone(),
            guild_id: options.guild_id,
            bot_author_id: Some(bot_author_id),
            authorized_actor_id: options.authorized_actor_id,
            offered_choices: card.offered_choices.clone(),
            expires_at,
        };
        self.record_approval_prompt(prompt, now)?;
        if metadata_marks_non_conversational(metadata) {
            self.mark_non_conversational_messages([message_id.as_str()]);
        }

        Ok(DiscordSentApprovalPrompt {
            approval_id,
            message_id,
            channel_id: target_channel_id.to_string(),
            offered_choices: card.offered_choices,
            mode: card.mode,
        })
    }

    /// Verify and resolve an incoming Discord approval component callback using the
    /// current monotonic clock.
    pub async fn handle_approval_callback(
        &self,
        interaction: &InteractionData,
        auth_policy: &DiscordInteractionAuthPolicy,
        pairing: Option<&PairingManager>,
    ) -> Result<DiscordApprovalCallbackOutcome, GatewayError> {
        self.handle_approval_callback_at(interaction, auth_policy, pairing, Instant::now())
            .await
    }

    /// Verify and resolve an incoming Discord approval component callback at an
    /// explicit monotonic timestamp.
    pub async fn handle_approval_callback_at(
        &self,
        interaction: &InteractionData,
        auth_policy: &DiscordInteractionAuthPolicy,
        pairing: Option<&PairingManager>,
        now: Instant,
    ) -> Result<DiscordApprovalCallbackOutcome, GatewayError> {
        let verified = self.verify_and_consume_approval(now, interaction, auth_policy, pairing)?;
        let verified = match verified {
            Ok(Some(callback)) => callback,
            Ok(None) => return Ok(DiscordApprovalCallbackOutcome::Ignored),
            Err(rejection) => {
                self.respond_to_interaction_ephemeral(
                    &interaction.id,
                    &interaction.token,
                    rejection.ephemeral_message(),
                )
                .await?;
                return Ok(DiscordApprovalCallbackOutcome::Rejected(rejection));
            }
        };

        let resolved_count = approval::resolve_gateway_approval_card(
            &verified.session_key,
            verified.choice,
            &verified.request_id,
        );
        let answer = approval_resolution_message(verified.choice, resolved_count);
        self.respond_to_interaction_ephemeral(&interaction.id, &interaction.token, answer)
            .await?;
        Ok(DiscordApprovalCallbackOutcome::Resolved {
            callback: verified,
            resolved_count,
        })
    }

    /// Number of currently tracked pending Discord approval prompts.
    pub fn pending_approval_prompt_count(&self) -> Result<usize, GatewayError> {
        let store = self.approval_prompts.lock().map_err(|_| {
            GatewayError::Platform("discord approval prompt store lock poisoned".into())
        })?;
        Ok(store.len())
    }

    /// Send an ephemeral (`flags: 64`) response to a Discord interaction callback.
    pub async fn respond_to_interaction_ephemeral(
        &self,
        interaction_id: &str,
        interaction_token: &str,
        content: &str,
    ) -> Result<(), GatewayError> {
        let body = serde_json::json!({
            "type": 4,
            "data": {
                "content": content,
                "flags": DISCORD_EPHEMERAL_MESSAGE_FLAG,
                "allowed_mentions": { "parse": [], "replied_user": false },
            }
        });
        self.post_interaction_callback(
            interaction_id,
            interaction_token,
            &body,
            "interaction response",
        )
        .await
    }

    async fn post_approval_message(
        &self,
        target_channel_id: &str,
        body: &serde_json::Value,
    ) -> Result<DiscordMessage, GatewayError> {
        let path = format!("channels/{target_channel_id}/messages");
        let resp = self
            .send_json_request(
                reqwest::Method::POST,
                &path,
                body,
                "approval send",
                "approval",
            )
            .await?;
        discord_response_json_limited(resp).await
    }

    fn ensure_approval_store_healthy(&self) -> Result<(), GatewayError> {
        let _store = self.approval_prompts.lock().map_err(|_| {
            GatewayError::Platform("discord approval prompt store lock poisoned".into())
        })?;
        Ok(())
    }

    fn record_approval_prompt(
        &self,
        prompt: DiscordOfferedApprovalPrompt,
        now: Instant,
    ) -> Result<(), GatewayError> {
        let mut store = self.approval_prompts.lock().map_err(|_| {
            GatewayError::Platform("discord approval prompt store lock poisoned".into())
        })?;
        store.record(prompt, now);
        Ok(())
    }

    fn verify_and_consume_approval(
        &self,
        now: Instant,
        interaction: &InteractionData,
        auth_policy: &DiscordInteractionAuthPolicy,
        pairing: Option<&PairingManager>,
    ) -> Result<
        Result<Option<DiscordVerifiedApprovalCallback>, DiscordApprovalCallbackRejection>,
        GatewayError,
    > {
        let mut store = self.approval_prompts.lock().map_err(|_| {
            GatewayError::Platform("discord approval prompt store lock poisoned".into())
        })?;
        Ok(store.verify_and_consume(
            now,
            interaction,
            self.config.application_id.as_deref(),
            auth_policy,
            pairing,
        ))
    }
}

fn validate_approval_send_inputs<'a>(
    channel_id: &'a str,
    request: &GatewayApprovalRequest,
    metadata: Option<&'a DiscordSendMetadata>,
    options: &DiscordApprovalCardOptions,
) -> Result<(&'a str, Instant, Instant), GatewayError> {
    if request.request_id.trim().is_empty() || request.session_key.trim().is_empty() {
        return Err(GatewayError::SendFailed(
            "Discord approval prompt requires non-empty request_id and session_key".into(),
        ));
    }
    if options
        .authorized_actor_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return Err(GatewayError::SendFailed(
            "Discord approval actor ID cannot be blank".into(),
        ));
    }
    if options
        .guild_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        return Err(GatewayError::SendFailed(
            "Discord approval guild ID cannot be blank".into(),
        ));
    }
    let target_channel_id = validate_discord_path_segment(
        target_channel_id_for_metadata(channel_id, metadata),
        "target channel id",
    )?;
    let (now, expires_at) = resolve_prompt_expiry(options.prompt_ttl)?;
    Ok((target_channel_id, now, expires_at))
}

fn resolve_prompt_expiry(
    prompt_ttl: std::time::Duration,
) -> Result<(Instant, Instant), GatewayError> {
    if prompt_ttl.is_zero() {
        return Err(GatewayError::SendFailed(
            "Discord approval prompt requires a non-zero ttl".into(),
        ));
    }
    let now = Instant::now();
    let expires_at = now.checked_add(prompt_ttl).ok_or_else(|| {
        GatewayError::SendFailed("Discord approval prompt ttl overflows clock".into())
    })?;
    Ok((now, expires_at))
}

fn build_approval_message_payload(
    content: &str,
    components: serde_json::Value,
    metadata: Option<&DiscordSendMetadata>,
) -> serde_json::Value {
    let mut body = discord_message_body(
        content,
        reply_to_message_id_for_metadata(metadata),
        DiscordAllowedMentions::from_flags(false, false, false, false),
    );
    body["components"] = components;
    body
}

fn validate_approval_message_response(
    msg: &DiscordMessage,
    expected_channel_id: &str,
) -> Result<(String, String), GatewayError> {
    let message_id = msg.id.trim();
    if message_id.is_empty() {
        return Err(GatewayError::SendFailed(
            "Discord approval prompt response missing message id".into(),
        ));
    }
    let returned_channel = msg.channel_id.trim();
    if returned_channel != expected_channel_id {
        return Err(GatewayError::SendFailed(format!(
            "Discord approval prompt channel mismatch: expected {expected_channel_id}, got {returned_channel}"
        )));
    }
    let bot_author_id = msg
        .author
        .as_ref()
        .map(|author| author.id.trim())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            GatewayError::SendFailed("Discord approval prompt response missing author id".into())
        })?;
    Ok((message_id.to_string(), bot_author_id.to_string()))
}

fn approval_resolution_message(choice: ApprovalChoice, resolved_count: usize) -> &'static str {
    if resolved_count == 0 {
        "Approval expired: this command is no longer waiting"
    } else if choice == ApprovalChoice::Deny {
        "Denied"
    } else {
        "Approved"
    }
}
