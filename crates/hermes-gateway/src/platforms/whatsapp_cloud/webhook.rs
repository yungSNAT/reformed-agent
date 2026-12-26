// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Meta WhatsApp Cloud API webhook verification and inbound message parsing.

use hmac::{Hmac, Mac};
use reqwest::Url;
use serde_json::Value;
use sha2::Sha256;
use tracing::{debug, warn};

use hermes_core::errors::GatewayError;

use crate::adapter::is_loopback_probe_url;
use crate::gateway::IncomingMessage;

const GRAPH_API_HOST: &str = "graph.facebook.com";

type HmacSha256 = Hmac<Sha256>;
const VERIFY_TOKEN_KEY: &[u8] = b"whatsapp-cloud-verify-token-v1";

pub(super) fn validate_segment(raw: &str, label: &str) -> Result<String, GatewayError> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return Err(GatewayError::Platform(format!(
            "Invalid WhatsApp Cloud {label}"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        || trimmed.contains("..")
    {
        return Err(GatewayError::Platform(format!(
            "Invalid WhatsApp Cloud {label}"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn validate_graph_base_url(raw: &str) -> Result<Url, GatewayError> {
    let trimmed = raw.trim();
    if raw.bytes().any(|b| b.is_ascii_control()) || trimmed.is_empty() {
        return Err(GatewayError::Platform(
            "WhatsApp Cloud API base URL must not be empty or contain control characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| GatewayError::Platform("Invalid WhatsApp Cloud API base URL".into()))?;
    // The access token goes to this host, so allow only Meta's, or a local test server.
    let is_meta = parsed.scheme() == "https"
        && parsed.host_str() == Some(GRAPH_API_HOST)
        && parsed.port().is_none();
    let is_local = parsed.scheme() == "http" && is_loopback_probe_url(trimmed);
    if !(is_meta || is_local)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(GatewayError::Platform(
            "WhatsApp Cloud API base URL must be https://graph.facebook.com or loopback HTTP without userinfo, query or fragment".into(),
        ));
    }
    Ok(parsed)
}

pub(super) fn validate_media_url(raw: &str) -> Result<(), GatewayError> {
    let trimmed = raw.trim();
    if raw.bytes().any(|b| b.is_ascii_control()) || trimmed.is_empty() {
        return Err(GatewayError::Platform(
            "WhatsApp Cloud media URL must not be empty or contain control characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| GatewayError::Platform("Invalid WhatsApp Cloud media URL".into()))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(GatewayError::Platform(
            "WhatsApp Cloud media URL must be HTTPS without userinfo".into(),
        ));
    }
    Ok(())
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_32(hex: &str) -> Option<[u8; 32]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = hex_nibble(bytes[i * 2])? * 16 + hex_nibble(bytes[i * 2 + 1])?;
    }
    Some(out)
}

/// Verify Meta's `X-Hub-Signature-256: sha256=<hex>` header in constant time.
#[must_use]
pub fn verify_hub_signature(body: &[u8], signature_header: Option<&str>, app_secret: &str) -> bool {
    let secret = app_secret.trim();
    if secret.is_empty() {
        return false;
    }
    let Some(hex_sig) = signature_header
        .map(str::trim)
        .and_then(|raw| raw.strip_prefix("sha256="))
    else {
        return false;
    };
    let Some(decoded) = decode_hex_32(hex_sig) else {
        return false;
    };
    HmacSha256::new_from_slice(secret.as_bytes()).is_ok_and(|mut mac| {
        mac.update(body);
        mac.verify_slice(&decoded).is_ok()
    })
}

/// Verify Meta's GET webhook handshake (`hub.mode=subscribe` & `hub.verify_token`).
#[must_use]
pub fn verify_webhook_challenge(
    mode: Option<&str>,
    verify_token: Option<&str>,
    challenge: Option<&str>,
    expected_token: &str,
) -> Option<String> {
    let expected = expected_token.trim();
    if expected.is_empty() || mode.map(str::trim) != Some("subscribe") {
        return None;
    }
    let presented = verify_token.map(str::trim)?;
    // Compare fixed-size HMAC digests so token length is not leaked.
    let mut expected_mac = HmacSha256::new_from_slice(VERIFY_TOKEN_KEY).ok()?;
    let mut presented_mac = expected_mac.clone();
    expected_mac.update(expected.as_bytes());
    let tag = expected_mac.finalize().into_bytes();
    presented_mac.update(presented.as_bytes());
    if presented_mac.verify_slice(&tag).is_err() {
        return None;
    }
    let reply = challenge.map(str::trim).filter(|s| !s.is_empty())?;
    Some(reply.to_owned())
}

fn extract_message_text(msg: &Value) -> Option<String> {
    let kind = msg.get("type").and_then(Value::as_str).unwrap_or("text");
    let raw = match kind {
        "text" => msg
            .get("text")
            .and_then(|t| t.get("body"))
            .and_then(Value::as_str),
        "button" => msg
            .get("button")
            .and_then(|b| b.get("text"))
            .and_then(Value::as_str),
        "interactive" => msg
            .get("interactive")
            .and_then(|i| {
                i.get("button_reply")
                    .filter(|v| !v.is_null())
                    .or_else(|| i.get("list_reply"))
            })
            .and_then(|r| r.get("title"))
            .and_then(Value::as_str),
        "image" | "video" | "audio" | "voice" | "document" | "sticker" => msg
            .get(kind)
            .and_then(|m| m.get("caption"))
            .and_then(Value::as_str),
        _ => None,
    }?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn non_empty_str<'a>(msg: &'a Value, key: &str) -> Option<&'a str> {
    msg.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Return the sender's user ID and the address that reaches them.
///
/// Meta leaves out `from` when it cannot share the phone number. A number in a send request
/// needs its `+`, or Meta puts the business number's own country code in front of it.
fn sender_ids(msg: &Value) -> Option<(String, String)> {
    if let Some(number) = non_empty_str(msg, "from") {
        let digits = number.trim_start_matches('+');
        return Some((digits.to_owned(), format!("+{digits}")));
    }
    non_empty_str(msg, "from_user_id").map(|id| (id.to_owned(), id.to_owned()))
}

fn parse_single_message(msg: &Value) -> Option<IncomingMessage> {
    // Replies go to one person, so answering a group message would leak it into a direct chat.
    if msg.get("group_id").is_some_and(|id| !id.is_null()) {
        debug!("WhatsApp Cloud group message dropped");
        return None;
    }
    let Some((user_id, chat_id)) = sender_ids(msg) else {
        warn!("WhatsApp Cloud message dropped because it names no sender");
        return None;
    };
    let text = extract_message_text(msg)?;
    Some(IncomingMessage {
        platform: "whatsapp_cloud".to_owned(),
        chat_id,
        user_id,
        text,
        message_id: non_empty_str(msg, "id").map(ToOwned::to_owned),
        thread_id: None,
        is_dm: true,
    })
}

/// Extract normalised [`IncomingMessage`] items from a Meta Cloud API webhook payload.
///
/// When `expected_waba_id` or `expected_phone_number_id` is supplied, mismatched
/// entries or business phone numbers are ignored.
#[must_use]
pub fn parse_webhook_messages(
    payload: &Value,
    expected_waba_id: Option<&str>,
    expected_phone_number_id: Option<&str>,
) -> Vec<IncomingMessage> {
    let Some(entries) = payload.get("entry").and_then(Value::as_array) else {
        return Vec::new();
    };
    let expected_waba = expected_waba_id.map(str::trim).filter(|s| !s.is_empty());
    let expected_phone = expected_phone_number_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut out = Vec::new();
    for entry in entries {
        if let Some(waba) = expected_waba {
            if entry.get("id").and_then(Value::as_str).map(str::trim) != Some(waba) {
                continue;
            }
        }
        let Some(changes) = entry.get("changes").and_then(Value::as_array) else {
            continue;
        };
        for change in changes {
            // The `history` field carries old messages in the same shape as new ones.
            if change.get("field").is_some_and(|field| field != "messages") {
                continue;
            }
            let Some(value) = change.get("value") else {
                continue;
            };
            if let Some(phone_id) = expected_phone {
                let actual = value
                    .get("metadata")
                    .and_then(|m| m.get("phone_number_id"))
                    .and_then(Value::as_str)
                    .map(str::trim);
                if actual != Some(phone_id) {
                    continue;
                }
            }
            let Some(messages) = value.get("messages").and_then(Value::as_array) else {
                continue;
            };
            out.extend(messages.iter().filter_map(parse_single_message));
        }
    }
    out
}
