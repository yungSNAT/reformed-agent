//! Validated single-line Slack agent session and assistant thread titles.

use std::fmt;

use hermes_core::errors::GatewayError;
use serde::de;
use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;

use super::SlackAdapter;

/// Maximum decoded HTTP body for one Slack API response, including a replies page.
pub(super) const MAX_SLACK_API_RESPONSE_BYTES: usize = 1024 * 1024;

/// Maximum Unicode scalar value length accepted for a Slack session title.
pub const MAX_AGENT_SESSION_TITLE_CHARS: usize = 200;

/// Safe fallback title used when a candidate title fails validation.
pub const DEFAULT_AGENT_SESSION_TITLE: &str = "Agent session";

/// Validation error returned when a Slack session title is unsafe or malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SlackSessionTitleError {
    /// Title is empty or contains only whitespace.
    Empty,
    /// Title exceeds the single-line character limit.
    TooLong {
        max_chars: usize,
        actual_chars: usize,
    },
    /// Title contains a control character or an invisible formatting character.
    ControlCharacter,
    /// Title contains a Unicode line or paragraph separator (`U+2028` / `U+2029`).
    LineSeparator,
    /// Title contains a Unicode bidirectional formatting or override character.
    BidiControl,
}

impl fmt::Display for SlackSessionTitleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Empty => f.write_str("Slack session title must not be empty"),
            Self::TooLong {
                max_chars,
                actual_chars,
            } => write!(
                f,
                "Slack session title length {actual_chars} exceeds {max_chars} characters"
            ),
            Self::ControlCharacter => {
                f.write_str("Slack session title must not contain control characters")
            }
            Self::LineSeparator => {
                f.write_str("Slack session title must not contain Unicode line separators")
            }
            Self::BidiControl => {
                f.write_str("Slack session title must not contain bidirectional control characters")
            }
        }
    }
}

impl std::error::Error for SlackSessionTitleError {}

/// Validated, trimmed, single-line Slack session or assistant thread title.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
#[must_use]
pub struct SlackSessionTitle(String);

impl SlackSessionTitle {
    /// Validates and trims `raw` as a bounded single-line Slack session title.
    pub fn parse(raw: &str) -> Result<Self, SlackSessionTitleError> {
        validate_agent_session_title(raw).map(Self)
    }

    /// Returns a validated title from `candidate`, falling back to `fallback`,
    /// or [`DEFAULT_AGENT_SESSION_TITLE`] if neither is valid.
    pub fn parse_or_fallback(candidate: Option<&str>, fallback: Option<&str>) -> Self {
        if let Some(title) = candidate.and_then(|value| Self::parse(value).ok()) {
            return title;
        }
        if let Some(title) = fallback.and_then(|value| Self::parse(value).ok()) {
            return title;
        }
        Self::default()
    }

    /// Returns the validated single-line title text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consumes the validated title and returns the underlying `String`.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Default for SlackSessionTitle {
    fn default() -> Self {
        Self(DEFAULT_AGENT_SESSION_TITLE.to_owned())
    }
}

impl AsRef<str> for SlackSessionTitle {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for SlackSessionTitle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SlackSessionTitle {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(de::Error::custom)
    }
}

/// Returns `true` when `ch` is a Unicode line or paragraph separator.
#[must_use]
pub(super) fn is_unicode_line_separator(ch: char) -> bool {
    matches!(ch, '\u{2028}' | '\u{2029}')
}

/// Returns `true` when `ch` is a Unicode bidirectional control or override character.
#[must_use]
pub(super) fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

pub(super) fn is_invisible_format(ch: char) -> bool {
    // Unicode General_Category=Format (Cf) plus reserved invisible operator U+2065 and tag block.
    matches!(
        ch,
        '\u{00ad}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

fn check_title_character(ch: char) -> Result<(), SlackSessionTitleError> {
    if is_unicode_line_separator(ch) {
        return Err(SlackSessionTitleError::LineSeparator);
    }
    if is_bidi_control(ch) {
        return Err(SlackSessionTitleError::BidiControl);
    }
    if ch.is_control() || is_invisible_format(ch) {
        return Err(SlackSessionTitleError::ControlCharacter);
    }
    Ok(())
}

/// Validates and trims `raw` strictly as a bounded single-line Slack session title.
///
/// Forbidden characters are checked before trimming so leading or trailing
/// newlines, carriage returns, control characters, Unicode line/paragraph
/// separators, and bidirectional overrides are never silently stripped.
pub fn validate_agent_session_title(raw: &str) -> Result<String, SlackSessionTitleError> {
    for ch in raw.chars() {
        check_title_character(ch)?;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SlackSessionTitleError::Empty);
    }
    let actual_chars = trimmed.chars().count();
    if actual_chars > MAX_AGENT_SESSION_TITLE_CHARS {
        return Err(SlackSessionTitleError::TooLong {
            max_chars: MAX_AGENT_SESSION_TITLE_CHARS,
            actual_chars,
        });
    }
    Ok(trimmed.to_owned())
}

/// Resolves a safe single-line Slack session title from `candidate`, `fallback`,
/// or [`DEFAULT_AGENT_SESSION_TITLE`].
#[must_use]
pub fn resolve_agent_session_title(candidate: Option<&str>, fallback: Option<&str>) -> String {
    SlackSessionTitle::parse_or_fallback(candidate, fallback).into_string()
}

pub(super) fn require_non_empty_field<'a>(
    field: &str,
    value: &'a str,
) -> Result<&'a str, GatewayError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(GatewayError::Platform(format!(
            "Slack {field} must not be empty"
        )));
    }
    Ok(trimmed)
}

pub(super) async fn parse_slack_api_json(
    method: &str,
    mut resp: reqwest::Response,
) -> Result<serde_json::Value, GatewayError> {
    if !resp.status().is_success() {
        return Err(GatewayError::SendFailed(format!(
            "Slack {method} returned HTTP {}",
            resp.status()
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        GatewayError::SendFailed(format!(
            "Slack {method} response read failed: {}",
            err.without_url()
        ))
    })? {
        if body.len().saturating_add(chunk.len()) > MAX_SLACK_API_RESPONSE_BYTES {
            return Err(GatewayError::SendFailed(format!(
                "Slack {method} response exceeds {MAX_SLACK_API_RESPONSE_BYTES} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    let value: serde_json::Value = serde_json::from_slice(&body).map_err(|err| {
        GatewayError::SendFailed(format!("Failed to parse Slack {method} response: {err}"))
    })?;
    if value.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        let error = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        return Err(GatewayError::SendFailed(format!(
            "Slack {method} error: {error}"
        )));
    }
    Ok(value)
}

fn verify_reported_agent_status(
    response: &serde_json::Value,
    expected: &str,
) -> Result<(), GatewayError> {
    let reported = match response.get("agent_status") {
        None | Some(serde_json::Value::Null) => return Ok(()),
        Some(serde_json::Value::String(value)) => value.as_str(),
        Some(_) => {
            return Err(GatewayError::SendFailed(
                "Slack agents.sessions.setStatus returned invalid agent_status".into(),
            ));
        }
    };
    if reported != expected {
        return Err(GatewayError::SendFailed(format!(
            "Slack agents.sessions.setStatus returned mismatched status: {reported}"
        )));
    }
    Ok(())
}

impl SlackAdapter {
    pub(super) async fn post_slack_api_json(
        &self,
        method: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, GatewayError> {
        let url = format!("{}/{method}", self.api_base.trim_end_matches('/'));
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.config.token)
            .json(body)
            .send()
            .await
            .map_err(|err| {
                GatewayError::SendFailed(format!("Slack {method} failed: {}", err.without_url()))
            })?;
        parse_slack_api_json(method, resp).await
    }

    /// Updates a Slack agent session status with an optional strictly validated
    /// single-line `agent_session_title`.
    pub async fn set_agent_session_status(
        &self,
        channel: &str,
        thread_ts: &str,
        status: &str,
        agent_session_title: Option<&str>,
    ) -> Result<(), GatewayError> {
        let channel = require_non_empty_field("channel_id", channel)?;
        let thread_ts = require_non_empty_field("thread_ts", thread_ts)?;
        let status = require_non_empty_field("status", status)?;
        let mut body = serde_json::json!({
            "channel_id": channel,
            "thread_ts": thread_ts,
            "status": status,
        });
        if let Some(raw_title) = agent_session_title {
            let validated = SlackSessionTitle::parse(raw_title)
                .map_err(|err| GatewayError::Platform(err.to_string()))?;
            body["title"] = serde_json::Value::String(validated.into_string());
        }
        let response = self
            .post_slack_api_json("agents.sessions.setStatus", &body)
            .await?;
        verify_reported_agent_status(&response, status)
    }

    /// Sets the assistant thread title using `assistant.threads.setTitle` after
    /// strict single-line validation.
    pub async fn set_assistant_thread_title(
        &self,
        channel: &str,
        thread_ts: &str,
        title: &str,
    ) -> Result<(), GatewayError> {
        let channel = require_non_empty_field("channel_id", channel)?;
        let thread_ts = require_non_empty_field("thread_ts", thread_ts)?;
        let validated = SlackSessionTitle::parse(title)
            .map_err(|err| GatewayError::Platform(err.to_string()))?;
        let body = serde_json::json!({
            "channel_id": channel,
            "thread_ts": thread_ts,
            "title": validated.as_str(),
        });
        self.post_slack_api_json("assistant.threads.setTitle", &body)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/session_title_tests.rs"]
mod tests;
