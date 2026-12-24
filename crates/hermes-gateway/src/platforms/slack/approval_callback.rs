//! Callback parsing and binding validation helpers for Slack approval actions.

use super::approval_cards::SlackApprovalChoice;
use super::approval_cards::SLACK_APPROVAL_ACTION_PREFIX;
use super::approval_store::SlackApprovalRejection;
use super::approval_store::StoredApprovalPrompt;
use super::InteractiveAction;
use super::InteractivePayload;

pub(super) struct ParsedCallback<'a> {
    pub(super) claimed_choice: SlackApprovalChoice,
    pub(super) prompt_id: &'a str,
    pub(super) button_secret: &'a str,
    pub(super) actor_id: &'a str,
    pub(super) channel_id: &'a str,
    pub(super) message_ts: &'a str,
    pub(super) thread_ts: Option<&'a str>,
    pub(super) bot_id: Option<&'a str>,
}

struct MessageMetadata<'a> {
    message_ts: &'a str,
    thread_ts: Option<&'a str>,
    bot_id: Option<&'a str>,
}

pub(super) fn constant_time_eq(left: &str, right: &str) -> bool {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    if left_bytes.len() != right_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&lhs, &rhs) in left_bytes.iter().zip(right_bytes.iter()) {
        diff |= std::hint::black_box(lhs ^ rhs);
    }
    std::hint::black_box(diff) == 0
}

fn optional_non_empty_str<'a>(
    obj: &'a serde_json::Value,
    key: &str,
) -> Result<Option<&'a str>, SlackApprovalRejection> {
    match obj.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Err(SlackApprovalRejection::InvalidPayload)
            } else {
                Ok(Some(trimmed))
            }
        }
        Some(_) => Err(SlackApprovalRejection::InvalidPayload),
    }
}

fn parse_action_choice(
    action: &InteractiveAction,
) -> Result<SlackApprovalChoice, SlackApprovalRejection> {
    let action_id = action
        .action_id
        .as_deref()
        .ok_or(SlackApprovalRejection::NotApprovalAction)?;
    if !action_id.starts_with(SLACK_APPROVAL_ACTION_PREFIX) {
        return Err(SlackApprovalRejection::NotApprovalAction);
    }
    SlackApprovalChoice::from_action_id(action_id).ok_or(SlackApprovalRejection::UnofferedChoice)
}

fn parse_action_value(action: &InteractiveAction) -> Result<(&str, &str), SlackApprovalRejection> {
    let value = action
        .value
        .as_deref()
        .ok_or(SlackApprovalRejection::InvalidPayload)?;
    value
        .split_once(':')
        .filter(|(id, tok)| !id.is_empty() && !tok.is_empty())
        .ok_or(SlackApprovalRejection::InvalidPayload)
}

fn extract_action(
    payload: &InteractivePayload,
) -> Result<(SlackApprovalChoice, &str, &str), SlackApprovalRejection> {
    if payload.payload_type != "block_actions" {
        return Err(SlackApprovalRejection::NotApprovalAction);
    }
    let [action] = payload.actions.as_slice() else {
        return Err(SlackApprovalRejection::InvalidPayload);
    };
    let choice = parse_action_choice(action)?;
    let (prompt_id, secret) = parse_action_value(action)?;
    Ok((choice, prompt_id, secret))
}

fn extract_actor_and_channel(
    payload: &InteractivePayload,
) -> Result<(&str, &str), SlackApprovalRejection> {
    let actor_id = payload
        .user
        .as_ref()
        .map(|user| user.id.trim())
        .filter(|id| !id.is_empty())
        .ok_or(SlackApprovalRejection::InvalidPayload)?;
    let channel_id = payload
        .channel
        .as_ref()
        .map(|channel| channel.id.trim())
        .filter(|id| !id.is_empty())
        .ok_or(SlackApprovalRejection::InvalidPayload)?;
    Ok((actor_id, channel_id))
}

fn extract_message_metadata(
    payload: &InteractivePayload,
) -> Result<MessageMetadata<'_>, SlackApprovalRejection> {
    let message = payload
        .message
        .as_ref()
        .ok_or(SlackApprovalRejection::InvalidPayload)?;
    let message_ts =
        optional_non_empty_str(message, "ts")?.ok_or(SlackApprovalRejection::InvalidPayload)?;
    let thread_ts = optional_non_empty_str(message, "thread_ts")?;
    let bot_id = optional_non_empty_str(message, "bot_id")?;
    Ok(MessageMetadata {
        message_ts,
        thread_ts,
        bot_id,
    })
}

fn validate_container(
    container: Option<&serde_json::Value>,
    meta: &MessageMetadata<'_>,
    channel_id: &str,
) -> Result<(), SlackApprovalRejection> {
    let container = container.ok_or(SlackApprovalRejection::ContainerMismatch)?;
    let c_ts = container
        .get("message_ts")
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    let c_channel = container
        .get("channel_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    if c_ts != Some(meta.message_ts) || c_channel != Some(channel_id) {
        return Err(SlackApprovalRejection::ContainerMismatch);
    }
    let c_thread = match container.get("thread_ts") {
        None | Some(serde_json::Value::Null) => None,
        Some(val) => Some(
            val.as_str()
                .map(str::trim)
                .filter(|ts| !ts.is_empty())
                .ok_or(SlackApprovalRejection::ContainerMismatch)?,
        ),
    };
    if c_thread != meta.thread_ts {
        return Err(SlackApprovalRejection::ContainerMismatch);
    }
    Ok(())
}

pub(super) fn parse_callback(
    payload: &InteractivePayload,
) -> Result<ParsedCallback<'_>, SlackApprovalRejection> {
    let (claimed_choice, prompt_id, button_secret) = extract_action(payload)?;
    let (actor_id, channel_id) = extract_actor_and_channel(payload)?;
    let meta = extract_message_metadata(payload)?;
    validate_container(payload.container.as_ref(), &meta, channel_id)?;
    Ok(ParsedCallback {
        claimed_choice,
        prompt_id,
        button_secret,
        actor_id,
        channel_id,
        message_ts: meta.message_ts,
        thread_ts: meta.thread_ts,
        bot_id: meta.bot_id,
    })
}

pub(super) fn validate_binding(
    stored: &StoredApprovalPrompt,
    callback: &ParsedCallback<'_>,
) -> Result<(), SlackApprovalRejection> {
    if stored.expected_bot_id.is_some() && callback.bot_id != stored.expected_bot_id.as_deref() {
        return Err(SlackApprovalRejection::BotMismatch);
    }
    if callback.channel_id != stored.channel_id {
        return Err(SlackApprovalRejection::ChannelMismatch);
    }
    if callback.thread_ts != stored.thread_ts.as_deref() {
        return Err(SlackApprovalRejection::ThreadMismatch);
    }
    if callback.message_ts != stored.message_ts {
        return Err(SlackApprovalRejection::MessageTsMismatch);
    }
    if !stored.authorized_actors.contains(callback.actor_id) {
        return Err(SlackApprovalRejection::UnauthorizedActor);
    }
    Ok(())
}

pub(super) fn validate_choice_and_token(
    stored: &StoredApprovalPrompt,
    choice: SlackApprovalChoice,
    secret: &str,
) -> Result<(), SlackApprovalRejection> {
    if !stored.offered_choices.contains(&choice) {
        return Err(SlackApprovalRejection::UnofferedChoice);
    }
    let valid_token = stored
        .button_tokens
        .get(&choice)
        .is_some_and(|expected| constant_time_eq(expected, secret));
    if !valid_token {
        return Err(SlackApprovalRejection::InvalidToken);
    }
    Ok(())
}
