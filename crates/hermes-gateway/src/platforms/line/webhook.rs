//! LINE Messaging API webhook verification, Markdown stripping and event parsing.

use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::Value;
use sha2::Sha256;

use crate::gateway::IncomingMessage;

type HmacSha256 = Hmac<Sha256>;

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

/// Verify LINE's `X-Line-Signature` header (`base64(HMAC-SHA256(secret, body))`) in constant time.
#[must_use]
pub fn verify_line_signature(
    body: &[u8],
    signature_header: Option<&str>,
    channel_secret: &str,
) -> bool {
    let secret = channel_secret.trim();
    if secret.is_empty() {
        return false;
    }
    let Some(presented) = signature_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(body);
    let expected = STANDARD.encode(mac.finalize().into_bytes());
    constant_time_eq(presented.as_bytes(), expected.as_bytes())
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
        fenced: Regex::new(r"(?s)```[a-zA-Z0-9_+-]*\n?(.*?)```").expect("valid fence regex"),
        inline_code: Regex::new(r"`([^`]+)`").expect("valid inline code regex"),
        link: Regex::new(r"\[([^\]]+)\]\((https?://[^\s)]+)\)").expect("valid link regex"),
        bold: Regex::new(r"\*\*(.+?)\*\*").expect("valid bold regex"),
        heading: Regex::new(r"(?m)^#{1,6}\s+").expect("valid heading regex"),
        bullet: Regex::new(r"(?m)^[ \t]*[-*+]\s+").expect("valid bullet regex"),
    })
}

/// Strip Markdown LINE cannot render while preserving code content and tappable URLs.
#[must_use]
pub fn strip_markdown_preserving_urls(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let re = strip_regexes();
    let s = re
        .fenced
        .replace_all(text, |c: &regex::Captures<'_>| {
            c[1].trim_end_matches('\n').to_owned()
        })
        .into_owned();
    let s = re.inline_code.replace_all(&s, "$1").into_owned();
    let s = re.link.replace_all(&s, "$1 ($2)").into_owned();
    let s = re.bold.replace_all(&s, "$1").into_owned();
    let s = re.heading.replace_all(&s, "").into_owned();
    re.bullet.replace_all(&s, "• ").into_owned()
}

/// Parsed LINE webhook event carrying normalised message metadata and optional reply token.
#[derive(Debug, Clone)]
pub struct LineInboundEvent {
    pub incoming: IncomingMessage,
    pub source_type: String,
    pub reply_token: Option<String>,
}

fn extract_source(event: &Value) -> Option<(String, String, String, bool)> {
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
        "group" => (
            source.get("groupId").and_then(Value::as_str).map(str::trim),
            false,
        ),
        "room" => (
            source.get("roomId").and_then(Value::as_str).map(str::trim),
            false,
        ),
        _ => (user_id, true),
    };
    let chat_id = chat_id.filter(|s| !s.is_empty())?.to_owned();
    let uid = user_id.unwrap_or(chat_id.as_str()).to_owned();
    Some((source_type, chat_id, uid, is_dm))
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
            let id = msg
                .get("id")
                .or_else(|| event.get("webhookEventId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            (text, id)
        }
        "postback" => {
            let data = event
                .get("postback")
                .and_then(|p| p.get("data"))
                .and_then(Value::as_str)?;
            let id = event
                .get("webhookEventId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            (data, id)
        }
        _ => return None,
    };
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
        let Some((source_type, chat_id, user_id, is_dm)) = extract_source(event) else {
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
                chat_id,
                user_id,
                text,
                message_id,
                thread_id: None,
                is_dm,
            },
            source_type,
            reply_token,
        });
    }
    out
}
