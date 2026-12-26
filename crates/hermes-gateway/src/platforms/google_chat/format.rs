// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Google Chat text formatting and resource-name / endpoint validation.
//!
//! Converts standard Markdown to Google Chat's dialect (`*bold*`, `_italic_`,
//! `<url|label>`) while preserving fenced and inline code spans and stripping
//! invisible Unicode codepoints that render as tofu boxes in Chat clients.

use std::sync::OnceLock;

use regex::Regex;
use reqwest::Url;

use hermes_core::errors::GatewayError;

use crate::adapter::is_loopback_probe_url;

/// Stand-ins for rendered `*` and `_`, so that a later pass does not read them as Markdown.
/// Input cannot contain them, because each NUL in it is escaped first.
const BOLD: &str = "\x00\x03";
const ITALIC: &str = "\x00\x04";

struct FormatRegexes {
    fenced: Regex,
    inline_code: Regex,
    heading: Regex,
    bold_italic: Regex,
    bold: Regex,
    italic: Regex,
    link: Regex,
}

fn format_regexes() -> &'static FormatRegexes {
    static RE: OnceLock<FormatRegexes> = OnceLock::new();
    RE.get_or_init(|| FormatRegexes {
        fenced: Regex::new(r"(?s)```[^\n]*\n?.*?```").expect("valid fenced regex"),
        inline_code: Regex::new(r"`[^`]+`").expect("valid inline code regex"),
        heading: Regex::new(r"(?m)^#{1,6}[ \t]+(\S.*)$").expect("valid heading regex"),
        bold_italic: Regex::new(r"\*\*\*(.+?)\*\*\*").expect("valid bold-italic regex"),
        bold: Regex::new(r"\*\*(.+?)\*(\*+)").expect("valid bold regex"),
        italic: Regex::new(r"\*([^\s*](?:[^*\n]*?[^\s*])?)\*").expect("valid italic regex"),
        link: Regex::new(r"\[([^\]]+)\]\(([^)]+)\)").expect("valid link regex"),
    })
}

fn is_tofu_invisible(ch: char) -> bool {
    matches!(
        ch,
        '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2060}' | '\u{feff}'
    )
}

fn stash(placeholders: &mut Vec<(String, String)>, value: String) -> String {
    let key = format!("\x00\x02{};", placeholders.len());
    placeholders.push((key.clone(), value));
    key
}

fn stash_matches(
    re: &Regex,
    text: &str,
    placeholders: &mut Vec<(String, String)>,
    render: impl Fn(&regex::Captures<'_>) -> String,
) -> String {
    re.replace_all(text, |c: &regex::Captures<'_>| {
        stash(placeholders, render(c))
    })
    .into_owned()
}

/// Render `**bold**`. Any extra closing `*` ends an italic span, inside or around the bold one.
fn render_bold(c: &regex::Captures<'_>) -> String {
    let (inner, extra) = (&c[1], &c[2][1..]);
    if inner.matches('*').count() % 2 == 1 {
        format!("{BOLD}{inner}{extra}{BOLD}")
    } else {
        format!("{BOLD}{inner}{BOLD}{extra}")
    }
}

/// Convert standard Markdown to Google Chat's dialect and strip tofu codepoints.
#[must_use]
pub fn format_message(content: &str) -> String {
    if content.is_empty() {
        return String::new();
    }
    let re = format_regexes();
    let escaped = content.replace('\x00', "\x00\x01");
    let mut placeholders: Vec<(String, String)> = Vec::new();
    let mut text = stash_matches(&re.fenced, &escaped, &mut placeholders, |c| c[0].to_owned());
    text = stash_matches(&re.inline_code, &text, &mut placeholders, |c| {
        c[0].to_owned()
    });
    text.retain(|ch| !is_tofu_invisible(ch));
    text = re
        .link
        .replace_all(&text, |c: &regex::Captures<'_>| {
            let open = stash(&mut placeholders, format!("<{}|", &c[2]));
            format!("{open}{}>", &c[1])
        })
        .into_owned();
    // Chat has no headings. The whole line becomes bold, so bold inside it adds nothing.
    text = re
        .heading
        .replace_all(&text, |c: &regex::Captures<'_>| {
            format!("{BOLD}{}{BOLD}", c[1].trim().replace("**", ""))
        })
        .into_owned();
    text = re
        .bold_italic
        .replace_all(&text, format!("{BOLD}{ITALIC}${{1}}{ITALIC}{BOLD}"))
        .into_owned();
    text = re.bold.replace_all(&text, render_bold).into_owned();
    text = re
        .italic
        .replace_all(&text, format!("{ITALIC}${{1}}{ITALIC}"))
        .into_owned();
    text = text.replace(BOLD, "*").replace(ITALIC, "_");
    for (key, value) in placeholders.into_iter().rev() {
        text = text.replace(&key, &value);
    }
    text.replace("\x00\x01", "\x00")
}

fn is_safe_id_token(token: &str, allow_dot: bool) -> bool {
    !token.is_empty()
        && !token.starts_with('.')
        && !token.contains("..")
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || (allow_dot && b == b'.')
        })
}

/// Validate a Google Chat message parent (`spaces/<id>`).
pub fn validate_space_name(space: &str) -> Result<&str, GatewayError> {
    if space != space.trim() {
        return Err(GatewayError::Platform(
            "Google Chat space ID contains invalid characters".into(),
        ));
    }
    let id = space.strip_prefix("spaces/").ok_or_else(|| {
        GatewayError::Platform("Google Chat target must match 'spaces/<id>'".into())
    })?;
    if !is_safe_id_token(id, false) {
        return Err(GatewayError::Platform(
            "Google Chat space ID contains invalid characters".into(),
        ));
    }
    Ok(space)
}

/// Validate a Google Chat thread resource name (`spaces/<id>/threads/<id>`).
pub fn validate_thread_name(thread: &str) -> Result<&str, GatewayError> {
    if thread != thread.trim() {
        return Err(GatewayError::Platform(
            "Google Chat thread ID contains invalid characters".into(),
        ));
    }
    let Some((space_part, thread_id)) = thread.split_once("/threads/") else {
        return Err(GatewayError::Platform(
            "Google Chat thread must match 'spaces/<id>/threads/<id>'".into(),
        ));
    };
    let _ = validate_space_name(space_part)?;
    if !is_safe_id_token(thread_id, false) {
        return Err(GatewayError::Platform(
            "Google Chat thread ID contains invalid characters".into(),
        ));
    }
    Ok(thread)
}

/// Resolve a full Google Chat message resource name (`spaces/<id>/messages/<id>`).
///
/// Accepts either an already-qualified `spaces/<id>/messages/<id>` matching `chat_id`
/// or combines a validated `chat_id` with a bare message identifier.
pub fn resolve_message_name(chat_id: &str, message_id: &str) -> Result<String, GatewayError> {
    let space = validate_space_name(chat_id)?;
    if message_id != message_id.trim() {
        return Err(GatewayError::Platform(
            "Google Chat message ID contains invalid characters".into(),
        ));
    }
    if let Some((space_part, id_part)) = message_id.split_once("/messages/") {
        if space_part != space || !is_safe_id_token(id_part, true) {
            return Err(GatewayError::Platform(
                "Google Chat message ID does not match target space or is invalid".into(),
            ));
        }
        return Ok(message_id.to_owned());
    }
    if !is_safe_id_token(message_id, true) {
        return Err(GatewayError::Platform(
            "Google Chat message ID contains invalid characters".into(),
        ));
    }
    Ok(format!("{space}/messages/{message_id}"))
}

/// Validate a Google Chat API base URL (HTTPS, or loopback HTTP for recorded fixtures).
pub fn validate_api_base_url(raw: &str) -> Result<Url, GatewayError> {
    let trimmed = raw.trim();
    if raw.bytes().any(|b| b.is_ascii_control()) || trimmed.is_empty() {
        return Err(GatewayError::Platform(
            "Google Chat API base URL must not be empty or contain control characters".into(),
        ));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| GatewayError::Platform("Invalid Google Chat API base URL".into()))?;
    if parsed.host_str().is_none() {
        return Err(GatewayError::Platform(
            "Google Chat API base URL requires a host".into(),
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
            "Google Chat API base URL must be HTTPS or loopback HTTP without userinfo, query or fragment".into(),
        ));
    }
    Ok(parsed)
}
