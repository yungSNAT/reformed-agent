// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Google Chat HTTP callback and Cloud Pub/Sub event parsing.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::Value;

use crate::gateway::IncomingMessage;

/// Unwrap a Cloud Pub/Sub push envelope (`message.data` base64 JSON) when present.
#[must_use]
pub fn unwrap_pubsub_envelope(envelope: &Value) -> Option<Value> {
    let encoded = envelope
        .get("message")
        .and_then(|m| m.get("data"))
        .and_then(Value::as_str)?;
    let decoded = STANDARD.decode(encoded.trim()).ok()?;
    serde_json::from_slice(&decoded).ok()
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_event_text(msg: &Value) -> Option<String> {
    let raw_text = non_empty_str(msg.get("argumentText"))
        .or_else(|| non_empty_str(msg.get("text")))
        .unwrap_or_default();
    let slash_id = msg
        .get("slashCommand")
        .and_then(|sc| sc.get("commandId"))
        .and_then(|id| {
            id.as_str()
                .map(ToOwned::to_owned)
                .or_else(|| id.as_u64().map(|n| n.to_string()))
        })
        .filter(|id| !id.trim().is_empty());
    let text = match slash_id {
        Some(cmd_id) if !raw_text.starts_with('/') => format!("/cmd_{} {raw_text}", cmd_id.trim())
            .trim()
            .to_owned(),
        _ => raw_text.to_owned(),
    };
    (!text.is_empty()).then_some(text)
}

/// Parse a Google Chat HTTP callback or Pub/Sub event payload into [`IncomingMessage`].
///
/// Only `MESSAGE` events (or direct message envelopes without a non-MESSAGE `type`)
/// containing non-empty text or a slash command are routed to the gateway.
#[must_use]
pub fn parse_chat_event(envelope: &Value) -> Option<IncomingMessage> {
    let owned_unwrapped = unwrap_pubsub_envelope(envelope);
    let event = owned_unwrapped.as_ref().unwrap_or(envelope);
    if event
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.eq_ignore_ascii_case("MESSAGE"))
    {
        return None;
    }
    let msg = event.get("message")?;
    let space = event
        .get("space")
        .filter(|v| v.is_object())
        .or_else(|| msg.get("space").filter(|v| v.is_object()))?;
    let chat_id = non_empty_str(space.get("name"))?.to_owned();
    let space_type = non_empty_str(space.get("spaceType"))
        .or_else(|| non_empty_str(space.get("type")))
        .unwrap_or_default()
        .to_ascii_uppercase();
    let sender = msg
        .get("sender")
        .filter(|v| v.is_object())
        .or_else(|| event.get("user").filter(|v| v.is_object()))?;
    let user_id = non_empty_str(sender.get("email"))
        .or_else(|| non_empty_str(sender.get("name")))?
        .to_owned();
    let text = extract_event_text(msg)?;
    Some(IncomingMessage {
        platform: "google_chat".to_owned(),
        chat_id,
        user_id,
        text,
        message_id: non_empty_str(msg.get("name")).map(ToOwned::to_owned),
        thread_id: non_empty_str(msg.get("thread").and_then(|t| t.get("name")))
            .map(ToOwned::to_owned),
        is_dm: matches!(space_type.as_str(), "DIRECT_MESSAGE" | "DM"),
    })
}
