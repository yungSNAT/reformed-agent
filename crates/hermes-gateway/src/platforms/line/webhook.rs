// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! LINE Messaging API webhook verification, Markdown stripping and event parsing.

use std::sync::OnceLock;

use hmac::{Hmac, Mac};
use regex::Regex;
use reqwest::Url;
use serde_json::Value;
use sha2::Sha256;

use hermes_core::errors::GatewayError;

use crate::adapter::is_loopback_probe_url;
use crate::gateway::IncomingMessage;

type HmacSha256 = Hmac<Sha256>;

/// Validate a LINE API base URL (HTTPS, or loopback HTTP without userinfo, query or fragment).
pub(super) fn validate_line_base_url(raw: &str) -> Result<Url, GatewayError> {
    let trimmed = raw.trim();
    if raw.bytes().any(|b| b.is_ascii_control()) || trimmed.is_empty() {
        return Err(GatewayError::Platform(
            "LINE API base URL must not be empty or contain control characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| GatewayError::Platform("Invalid LINE API base URL".into()))?;
    if parsed.host_str().is_none() {
        return Err(GatewayError::Platform(
            "LINE API base URL requires a host".into(),
        ));
    }
    let scheme_ok =
        parsed.scheme() == "https" || (parsed.scheme() == "http" && is_loopback_probe_url(trimmed));
    if !scheme_ok
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(GatewayError::Platform(
            "LINE API base URL must be HTTPS or loopback HTTP without userinfo, query or fragment"
                .into(),
        ));
    }
    Ok(parsed)
}

/// Parse a LINE `image_url` (must be `https://`, no control chars, no userinfo).
///
/// The parsed form is percent-encoded, so send it rather than the original text.
pub(super) fn validate_image_url(raw: &str) -> Result<Url, GatewayError> {
    let trimmed = raw.trim();
    if raw.bytes().any(|b| b.is_ascii_control()) || trimmed.is_empty() {
        return Err(GatewayError::Platform(
            "LINE image URL must not be empty or contain control characters".into(),
        ));
    }
    let parsed =
        Url::parse(trimmed).map_err(|_| GatewayError::Platform("Invalid LINE image URL".into()))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(GatewayError::Platform(
            "LINE image URL must be HTTPS without userinfo".into(),
        ));
    }
    Ok(parsed)
}

/// Verify LINE's `X-Line-Signature` header (`base64(HMAC-SHA256(secret, body))`) in constant time.
#[must_use]
pub fn verify_line_signature(
    body: &[u8],
    signature_header: Option<&str>,
    channel_secret: &str,
) -> bool {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine as _;

    let secret = channel_secret.trim();
    if secret.is_empty() {
        return false;
    }
    let Some(presented) = signature_header.map(str::trim) else {
        return false;
    };
    let Ok(decoded) = STANDARD.decode(presented) else {
        return false;
    };
    HmacSha256::new_from_slice(secret.as_bytes()).is_ok_and(|mut mac| {
        mac.update(body);
        mac.verify_slice(&decoded).is_ok()
    })
}

struct StripRegexes {
    fenced: Regex,
    inline_code: Regex,
    link: Regex,
    bold: Regex,
    heading: Regex,
    bullet: Regex,
}

fn strip_regexes() -> &'static StripRegexes {
    static RE: OnceLock<StripRegexes> = OnceLock::new();
    RE.get_or_init(|| StripRegexes {
        fenced: Regex::new(r"(?s)```(?:[a-zA-Z0-9_+-]*\n)?(.*?)```").expect("valid fence regex"),
        inline_code: Regex::new(r"`([^`]+)`").expect("valid inline code regex"),
        link: Regex::new(r"\[([^\]]+)\]\((https?://[^\s)]+)\)").expect("valid link regex"),
        bold: Regex::new(r"\*\*(.+?)\*\*").expect("valid bold regex"),
        heading: Regex::new(r"(?m)^#{1,6}\s+").expect("valid heading regex"),
        bullet: Regex::new(r"(?m)^[ \t]*[-*+]\s+").expect("valid bullet regex"),
    })
}

/// Swap `value` for a key that no Markdown pass can match.
fn stash(kept: &mut Vec<(String, String)>, value: &str) -> String {
    let key = format!("\x00\x02{};", kept.len());
    kept.push((key.clone(), value.to_owned()));
    key
}

/// Strip Markdown LINE cannot render while preserving code content and tappable URLs.
#[must_use]
pub fn strip_markdown_preserving_urls(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let re = strip_regexes();
    let escaped = text.replace('\x00', "\x00\x01");
    let mut kept: Vec<(String, String)> = Vec::new();
    let s = re
        .fenced
        .replace_all(&escaped, |c: &regex::Captures<'_>| {
            stash(&mut kept, c[1].trim_end_matches('\n'))
        })
        .into_owned();
    let s = re
        .inline_code
        .replace_all(&s, |c: &regex::Captures<'_>| stash(&mut kept, &c[1]))
        .into_owned();
    let s = re
        .link
        .replace_all(&s, |c: &regex::Captures<'_>| {
            format!("{} ({})", &c[1], stash(&mut kept, &c[2]))
        })
        .into_owned();
    let s = re.bold.replace_all(&s, "$1").into_owned();
    let s = re.heading.replace_all(&s, "").into_owned();
    let mut out = re.bullet.replace_all(&s, "• ").into_owned();
    for (key, value) in kept.into_iter().rev() {
        out = out.replace(&key, &value);
    }
    out.replace("\x00\x01", "\x00")
}

/// Parsed LINE webhook event carrying normalised message metadata and optional reply token.
#[derive(Debug, Clone)]
pub struct LineInboundEvent {
    pub incoming: IncomingMessage,
    pub source_type: String,
    pub reply_token: Option<String>,
}

struct ParsedSource {
    source_type: String,
    chat_id: String,
    user_id: String,
    is_dm: bool,
}

fn extract_source(event: &Value) -> Option<ParsedSource> {
    let source = event.get("source")?;
    let source_type = source
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("user")
        .trim()
        .to_ascii_lowercase();
    let user_id = source
        .get("userId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (chat_id, is_dm) = match source_type.as_str() {
        "user" => (user_id, true),
        "group" => (
            source.get("groupId").and_then(Value::as_str).map(str::trim),
            false,
        ),
        "room" => (
            source.get("roomId").and_then(Value::as_str).map(str::trim),
            false,
        ),
        _ => return None,
    };
    let chat_id = chat_id.filter(|s| !s.is_empty())?.to_owned();
    let user_id = user_id?.to_owned();
    Some(ParsedSource {
        source_type,
        chat_id,
        user_id,
        is_dm,
    })
}

fn extract_event_text_and_id(event: &Value) -> Option<(String, Option<String>)> {
    let kind = event.get("type").and_then(Value::as_str)?;
    let (raw_text, msg_id) = match kind {
        "message" => {
            let msg = event.get("message")?;
            if msg.get("type").and_then(Value::as_str) != Some("text") {
                return None;
            }
            let text = msg.get("text").and_then(Value::as_str)?;
            (text, msg.get("id"))
        }
        "postback" => {
            let data = event
                .get("postback")
                .and_then(|p| p.get("data"))
                .and_then(Value::as_str)?;
            (data, None)
        }
        _ => return None,
    };
    let msg_id = [msg_id, event.get("webhookEventId")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let trimmed = raw_text.trim();
    (!trimmed.is_empty()).then(|| (trimmed.to_owned(), msg_id))
}

/// Parse a LINE Messaging API webhook JSON payload into normalised events.
#[must_use]
pub fn parse_line_events(payload: &Value) -> Vec<LineInboundEvent> {
    let Some(events) = payload.get("events").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for event in events {
        // In standby another service is answering this chat, so the bot must stay silent.
        if event.get("mode").and_then(Value::as_str) == Some("standby") {
            continue;
        }
        let Some(src) = extract_source(event) else {
            continue;
        };
        let Some((text, message_id)) = extract_event_text_and_id(event) else {
            continue;
        };
        let reply_token = event
            .get("replyToken")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        out.push(LineInboundEvent {
            incoming: IncomingMessage {
                platform: "line".to_owned(),
                chat_id: src.chat_id,
                user_id: src.user_id,
                text,
                message_id,
                thread_id: None,
                is_dm: src.is_dm,
            },
            source_type: src.source_type,
            reply_token,
        });
    }
    out
}
