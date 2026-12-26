// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[path = "draft_stream_session.rs"]
mod session;
pub use session::TelegramDraftStreamSession;

/// Maximum valid Telegram 32-bit signed draft identifier.
const MAX_DRAFT_ID: u64 = i32::MAX as u64;
const MAX_DRAFT_ID_I64: i64 = i32::MAX as i64;

/// Default minimum interval between consecutive draft preview updates.
const DEFAULT_DRAFT_UPDATE_INTERVAL_MS: u64 = 300;

/// Default character delta threshold that triggers an early preview update.
const DEFAULT_DRAFT_MIN_DELTA_CHARS: usize = 24;

/// Default maximum UTF-8 bytes buffered in memory per draft streaming session (256 KiB).
const DEFAULT_MAX_ACCUMULATED_BYTES: usize = 256 * 1024;

/// Maximum per-chat fallback keys retained in memory per adapter instance.
const MAX_DRAFT_FALLBACK_CACHE_ENTRIES: usize = 1024;

/// Substrings indicating Telegram rejected formatting markup for `parse_mode`.
const PARSE_ERROR_PATTERNS: &[&str] = &[
    "can't parse entities",
    "cannot parse entities",
    "can't find end of the entity",
    "unsupported start tag",
    "unexpected end tag",
    "must be escaped",
];

/// Substrings indicating `sendMessageDraft` is unsupported by the server or chat.
const DRAFT_UNSUPPORTED_PATTERNS: &[&str] = &[
    "method not found",
    "no such method",
    "unknown method",
    "sendmessagedraft is not implemented",
    "sendmessagedraft is not supported",
    "sendmessagedraft is unsupported",
    "unsupported method",
    "draft_peer_invalid",
    "peer_type_invalid",
    "only available in private chat",
    "private chats only",
    "cannot use in supergroup",
    "not allowed in group",
    "not allowed in supergroup",
    "unknown field draft_id",
];

/// Active delivery mode for a Telegram draft streaming session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramDraftStreamMode {
    /// Streaming ephemeral previews via Telegram Bot API `sendMessageDraft`.
    NativeDraft,
    /// Streaming previews via `sendMessage` and `editMessageText`.
    EditFallback,
}

/// Configuration for a [`TelegramDraftStreamSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramDraftStreamConfig {
    /// Minimum interval between consecutive preview updates.
    pub update_interval: Duration,
    /// Minimum newly buffered characters before flushing ahead of `update_interval`.
    /// Set to `0` to rely strictly on `update_interval`.
    pub min_delta_chars: usize,
    /// Optional explicit parse mode; uses adapter defaults when `None`.
    pub parse_mode: Option<ParseMode>,
    /// Optional forum or DM topic thread ID overriding any `:thread` suffix on `chat_id`.
    pub message_thread_id: Option<i64>,
    /// Optional message ID to reply to when committing the final message.
    pub reply_to_message_id: Option<i64>,
    /// Maximum UTF-8 bytes accumulated in memory for a single session.
    pub max_accumulated_bytes: usize,
}

impl Default for TelegramDraftStreamConfig {
    fn default() -> Self {
        Self {
            update_interval: Duration::from_millis(DEFAULT_DRAFT_UPDATE_INTERVAL_MS),
            min_delta_chars: DEFAULT_DRAFT_MIN_DELTA_CHARS,
            parse_mode: None,
            message_thread_id: None,
            reply_to_message_id: None,
            max_accumulated_bytes: DEFAULT_MAX_ACCUMULATED_BYTES,
        }
    }
}

/// Outcome returned when a [`TelegramDraftStreamSession`] finishes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelegramDraftStreamOutcome {
    /// Delivery mode active when the session finalised.
    pub mode: TelegramDraftStreamMode,
    /// Monotonically allocated non-zero draft identifier for the session.
    pub draft_id: i64,
    /// Permanent Telegram message ID(s) committed for the final response.
    pub message_ids: Vec<i64>,
    /// Whether the session used `sendMessage` + `editMessageText` fallback.
    pub fell_back_to_edits: bool,
}

#[derive(Clone, Copy)]
struct DraftPayload<'a> {
    chat_id: &'a str,
    draft_id: i64,
    text: &'a str,
    parse_mode: Option<&'a str>,
    message_thread_id: Option<i64>,
}

#[must_use]
fn slice_utf8_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &text[..byte_idx],
        None => text,
    }
}

#[must_use]
fn api_error_detail(err: &GatewayError) -> Option<&str> {
    match err {
        GatewayError::SendFailed(message) | GatewayError::Platform(message) => {
            Some(message.as_str())
        }
        _ => None,
    }
}

#[must_use]
fn is_telegram_parse_error(err: &GatewayError) -> bool {
    let Some(message) = api_error_detail(err) else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    PARSE_ERROR_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

#[must_use]
fn is_draft_unsupported_error(err: &GatewayError) -> bool {
    if is_telegram_parse_error(err) {
        return false;
    }
    let Some(message) = api_error_detail(err) else {
        return false;
    };
    let lower = message.to_ascii_lowercase();
    DRAFT_UNSUPPORTED_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

#[must_use]
fn normalize_thread_id(chat_id: &str, message_thread_id: Option<i64>) -> (&str, Option<i64>) {
    let (base, inferred) = TelegramAdapter::split_gateway_chat_thread(chat_id);
    let thread_id = message_thread_id
        .into_iter()
        .chain(inferred)
        .find(|&id| id > 0);
    (base.trim(), thread_id)
}

#[must_use]
fn draft_capability_key(chat_id: &str, message_thread_id: Option<i64>) -> String {
    let (base, thread_id) = normalize_thread_id(chat_id, message_thread_id);
    match thread_id {
        Some(tid) => format!("{base}:{tid}"),
        None => base.to_string(),
    }
}

fn validate_draft_id(draft_id: i64) -> Result<(), GatewayError> {
    if !(1..=MAX_DRAFT_ID_I64).contains(&draft_id) {
        return Err(GatewayError::SendFailed(format!(
            "invalid Telegram draft_id {draft_id}: must be between 1 and {MAX_DRAFT_ID_I64}"
        )));
    }
    Ok(())
}

#[must_use]
fn build_draft_body(payload: DraftPayload<'_>) -> serde_json::Value {
    let mut body = serde_json::json!({
        "chat_id": payload.chat_id,
        "draft_id": payload.draft_id,
        "text": payload.text,
    });
    if let Some(thread_id) = payload.message_thread_id {
        body["message_thread_id"] = serde_json::Value::Number(thread_id.into());
    }
    if let Some(pm) = payload.parse_mode {
        body["parse_mode"] = serde_json::Value::String(pm.to_string());
    }
    body
}

impl TelegramAdapter {
    /// Allocate a monotonically increasing, non-zero 32-bit Telegram draft ID.
    #[must_use]
    pub fn next_draft_id(&self) -> i64 {
        let seq = self.draft_id_counter.fetch_add(1, Ordering::Relaxed);
        ((seq % MAX_DRAFT_ID) + 1) as i64
    }

    /// Return whether native draft streaming has been marked unsupported for this chat/topic.
    #[must_use]
    pub fn is_draft_fallback_active(&self, chat_id: &str, message_thread_id: Option<i64>) -> bool {
        let (base, _) = normalize_thread_id(chat_id, message_thread_id);
        let key = draft_capability_key(chat_id, message_thread_id);
        self.draft_unsupported_chats
            .lock()
            .map(|chats| chats.contains(&key) || chats.contains(base))
            .unwrap_or(false)
    }

    /// Remember that native draft streaming is unsupported for this chat/topic.
    pub fn remember_draft_fallback(&self, chat_id: &str, message_thread_id: Option<i64>) {
        self.remember_draft_fallback_capped(
            chat_id,
            message_thread_id,
            MAX_DRAFT_FALLBACK_CACHE_ENTRIES,
        );
    }

    fn remember_draft_fallback_capped(
        &self,
        chat_id: &str,
        message_thread_id: Option<i64>,
        max_entries: usize,
    ) {
        let key = draft_capability_key(chat_id, message_thread_id);
        let _ = self.draft_unsupported_chats.lock().map(|mut chats| {
            if chats.len() >= max_entries && !chats.contains(&key) {
                chats.clear();
            }
            chats.insert(key);
        });
    }

    /// Clear a cached draft fallback entry for this chat/topic.
    pub fn clear_draft_fallback(&self, chat_id: &str, message_thread_id: Option<i64>) -> bool {
        let key = draft_capability_key(chat_id, message_thread_id);
        self.draft_unsupported_chats
            .lock()
            .map(|mut chats| chats.remove(&key))
            .unwrap_or(false)
    }

    /// Start a new Telegram native draft streaming session for `chat_id`.
    #[must_use]
    pub fn start_draft_stream(
        &self,
        chat_id: impl Into<String>,
        config: TelegramDraftStreamConfig,
    ) -> TelegramDraftStreamSession<'_> {
        TelegramDraftStreamSession::start(self, chat_id, config)
    }

    /// Stream an ephemeral draft preview via Telegram Bot API `sendMessageDraft`.
    ///
    /// Bounds `text` to Telegram's 4096-character limit on a UTF-8 character boundary
    /// and automatically retries as plain text when Telegram reports a markup parse error.
    pub async fn send_message_draft(
        &self,
        chat_id: &str,
        draft_id: i64,
        text: &str,
        parse_mode: Option<&str>,
        message_thread_id: Option<i64>,
    ) -> Result<(), GatewayError> {
        validate_draft_id(draft_id)?;
        let (base_chat_id, effective_thread_id) = normalize_thread_id(chat_id, message_thread_id);
        if base_chat_id.is_empty() {
            return Err(GatewayError::SendFailed(
                "Telegram draft chat_id cannot be empty".to_string(),
            ));
        }
        if text.trim().is_empty() {
            return Err(GatewayError::SendFailed(
                "Telegram draft text cannot be empty".to_string(),
            ));
        }

        let plain = DraftPayload {
            chat_id: base_chat_id,
            draft_id,
            text: slice_utf8_chars(text, MAX_MESSAGE_LENGTH),
            parse_mode: None,
            message_thread_id: effective_thread_id,
        };
        match parse_mode {
            Some(pm) => self.send_formatted_draft(plain, pm).await,
            None => self.post_draft_once(plain).await,
        }
    }

    async fn send_formatted_draft(
        &self,
        plain: DraftPayload<'_>,
        parse_mode: &str,
    ) -> Result<(), GatewayError> {
        let rendered = self.outgoing_text_for_parse_mode(plain.text, Some(parse_mode));
        if rendered.chars().count() > MAX_MESSAGE_LENGTH {
            return self.post_draft_once(plain).await;
        }
        let formatted = DraftPayload {
            text: &rendered,
            parse_mode: Some(parse_mode),
            ..plain
        };
        match self.post_draft_once(formatted).await {
            Ok(()) => Ok(()),
            Err(err) if is_telegram_parse_error(&err) => {
                let err_detail = err.to_string();
                warn!(
                    chat_id = plain.chat_id,
                    draft_id = plain.draft_id,
                    parse_mode,
                    error = %err_detail,
                    "Telegram sendMessageDraft parse error; retrying as plain text"
                );
                self.post_draft_once(plain).await
            }
            Err(err) => Err(err),
        }
    }

    async fn post_draft_once(&self, payload: DraftPayload<'_>) -> Result<(), GatewayError> {
        let body = build_draft_body(payload);
        let resp: TelegramResponse<bool> = self
            .send_json_with_thread_fallback("sendMessageDraft", body)
            .await?;
        if !resp.ok || resp.result != Some(true) {
            return Err(GatewayError::SendFailed(resp.description.unwrap_or_else(
                || "sendMessageDraft returned false or no acknowledgement".into(),
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "draft_stream_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "draft_stream_session_tests.rs"]
mod session_tests;

#[cfg(test)]
#[path = "draft_gateway_tests.rs"]
mod gateway_tests;
