// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

/// Stateful streaming session using Telegram `sendMessageDraft` with automatic
/// per-chat fallback to `sendMessage` + `editMessageText`.
pub struct TelegramDraftStreamSession<'a> {
    adapter: &'a TelegramAdapter,
    chat_id: String,
    pub(super) config: TelegramDraftStreamConfig,
    draft_id: i64,
    mode: TelegramDraftStreamMode,
    ephemeral_only: bool,
    fell_back_to_edits: bool,
    accumulated: String,
    last_flushed_preview: String,
    pending_chars: usize,
    pub(super) started_at: Instant,
    last_flush_at: Option<Instant>,
    fallback_message_id: Option<i64>,
    committed_ids: Vec<i64>,
    finished: bool,
}

impl<'a> TelegramDraftStreamSession<'a> {
    /// Create and start a new streaming session for `chat_id`.
    #[must_use]
    pub fn start(
        adapter: &'a TelegramAdapter,
        chat_id: impl Into<String>,
        config: TelegramDraftStreamConfig,
    ) -> Self {
        let chat_id = chat_id.into();
        let draft_id = adapter.next_draft_id();
        let fallback = adapter.is_draft_fallback_active(&chat_id, config.message_thread_id);
        let mode = if fallback {
            TelegramDraftStreamMode::EditFallback
        } else {
            TelegramDraftStreamMode::NativeDraft
        };
        Self {
            adapter,
            chat_id,
            config,
            draft_id,
            mode,
            ephemeral_only: false,
            fell_back_to_edits: fallback,
            accumulated: String::new(),
            last_flushed_preview: String::new(),
            pending_chars: 0,
            started_at: Instant::now(),
            last_flush_at: None,
            fallback_message_id: None,
            committed_ids: Vec::new(),
            finished: false,
        }
    }

    /// The gateway owns final delivery, including attachments and reply recovery.
    /// Coalesce deltas into one bounded prefix whilst a request is in flight.
    pub(in super::super) fn into_preview(mut self) -> hermes_core::traits::ReplyDraft<'a> {
        self.ephemeral_only = true;
        let (tx, mut rx) = tokio::sync::watch::channel(String::new());
        let on_chunk = Arc::new(move |delta: String| {
            tx.send_if_modified(|text| {
                let len = text.len();
                text.extend(
                    delta
                        .chars()
                        .take(MAX_MESSAGE_LENGTH.saturating_sub(text.chars().count())),
                );
                text.len() != len
            });
        });
        let run = Box::pin(async move {
            if self.mode == TelegramDraftStreamMode::EditFallback {
                return;
            }
            while rx.changed().await.is_ok() {
                let delta = rx.borrow_and_update()[self.accumulated.len()..].to_owned();
                if self.update(&delta).await.is_err() {
                    break;
                }
            }
        });
        hermes_core::traits::ReplyDraft { on_chunk, run }
    }

    /// Non-zero draft ID allocated to this session.
    #[must_use]
    pub fn draft_id(&self) -> i64 {
        self.draft_id
    }

    /// Current delivery mode for this session.
    #[must_use]
    pub fn mode(&self) -> TelegramDraftStreamMode {
        self.mode
    }

    /// Full accumulated text buffered by this session so far.
    #[must_use]
    pub fn accumulated(&self) -> &str {
        &self.accumulated
    }

    /// Message ID of the active preview message when in edit-fallback mode.
    #[must_use]
    pub fn fallback_message_id(&self) -> Option<i64> {
        self.fallback_message_id
    }

    /// Whether `finish` has successfully committed this session.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Append incremental text and flush a preview update when pacing permits.
    ///
    /// Returns `Ok(true)` when a preview update was transmitted, or `Ok(false)`
    /// when the delta was empty or coalesced.
    pub async fn update(&mut self, delta: &str) -> Result<bool, GatewayError> {
        self.update_at(delta, Instant::now()).await
    }

    /// Deterministic variant of [`Self::update`] accepting an explicit timestamp.
    pub async fn update_at(&mut self, delta: &str, now: Instant) -> Result<bool, GatewayError> {
        self.ensure_buffering()?;
        if delta.is_empty() {
            return Ok(false);
        }
        let next_len = self.accumulated.len().saturating_add(delta.len());
        if next_len > self.config.max_accumulated_bytes {
            return Err(GatewayError::SendFailed(format!(
                "Telegram draft stream buffer exceeded {} byte limit",
                self.config.max_accumulated_bytes
            )));
        }
        self.accumulated.push_str(delta);
        self.pending_chars = self.pending_chars.saturating_add(delta.chars().count());
        if !self.pacing_allows_flush_at(now) {
            return Ok(false);
        }
        self.flush_at(now).await
    }

    /// Force an immediate preview update if unflushed text is buffered.
    pub async fn flush(&mut self) -> Result<bool, GatewayError> {
        self.flush_at(Instant::now()).await
    }

    /// Deterministic variant of [`Self::flush`] accepting an explicit timestamp.
    pub async fn flush_at(&mut self, now: Instant) -> Result<bool, GatewayError> {
        self.ensure_buffering()?;
        let preview = self.current_preview();
        if preview.trim().is_empty() || preview == self.last_flushed_preview {
            return Ok(false);
        }
        let delivered = self.deliver_preview().await?;
        self.last_flushed_preview = delivered;
        self.pending_chars = 0;
        self.last_flush_at = Some(now);
        Ok(true)
    }

    /// Finalise the stream and commit the permanent Telegram message(s).
    ///
    /// In native draft mode, sends the complete response via `sendMessage`
    /// (chunked safely if long). In edit-fallback mode, performs the final
    /// `editMessageText` (plus continuation chunks if long) or `sendMessage`
    /// if no preview message was posted yet. After a partial failure, retry
    /// `finish` to resume at the first unacknowledged chunk.
    pub async fn finish(&mut self) -> Result<TelegramDraftStreamOutcome, GatewayError> {
        self.ensure_open()?;
        if self.accumulated.trim().is_empty() {
            self.finished = true;
            return Ok(self.outcome(Vec::new()));
        }

        self.send_final_chunks().await?;
        let message_ids = std::mem::take(&mut self.committed_ids);
        self.finished = true;
        Ok(self.outcome(message_ids))
    }

    fn ensure_buffering(&self) -> Result<(), GatewayError> {
        self.ensure_open()?;
        if !self.committed_ids.is_empty() {
            return Err(GatewayError::SendFailed(
                "Telegram draft stream has partially committed. Retry finish.".into(),
            ));
        }
        Ok(())
    }

    fn ensure_open(&self) -> Result<(), GatewayError> {
        if self.finished {
            return Err(GatewayError::SendFailed(
                "Telegram draft stream session is already finished".to_string(),
            ));
        }
        Ok(())
    }

    #[must_use]
    fn outcome(&self, message_ids: Vec<i64>) -> TelegramDraftStreamOutcome {
        TelegramDraftStreamOutcome {
            mode: self.mode,
            draft_id: self.draft_id,
            message_ids,
            fell_back_to_edits: self.fell_back_to_edits,
        }
    }

    #[must_use]
    fn effective_parse_mode(&self) -> Option<&'static str> {
        match self.config.parse_mode.clone() {
            Some(ParseMode::Plain) => None,
            other => self.adapter.resolve_parse_mode(other),
        }
    }

    #[must_use]
    fn current_preview(&self) -> &str {
        match self.mode {
            TelegramDraftStreamMode::NativeDraft => {
                slice_utf8_chars(&self.accumulated, MAX_MESSAGE_LENGTH)
            }
            TelegramDraftStreamMode::EditFallback => {
                let end = self
                    .accumulated
                    .floor_char_boundary(MAX_MESSAGE_LENGTH.min(self.accumulated.len()));
                &self.accumulated[..end]
            }
        }
    }

    #[must_use]
    fn effective_chunk_parse_mode<'b>(
        &self,
        text: &str,
        parse_mode: Option<&'b str>,
    ) -> Option<&'b str> {
        let pm = parse_mode?;
        let rendered = self.adapter.outgoing_text_for_parse_mode(text, Some(pm));
        (rendered.chars().count() <= MAX_MESSAGE_LENGTH).then_some(pm)
    }

    #[must_use]
    fn pacing_allows_flush_at(&self, now: Instant) -> bool {
        if self.config.update_interval.is_zero() {
            return true;
        }
        let reference = self.last_flush_at.unwrap_or(self.started_at);
        let interval_elapsed =
            now.saturating_duration_since(reference) >= self.config.update_interval;
        let threshold_reached =
            self.config.min_delta_chars > 0 && self.pending_chars >= self.config.min_delta_chars;
        interval_elapsed || threshold_reached
    }

    async fn deliver_preview(&mut self) -> Result<String, GatewayError> {
        if self.mode == TelegramDraftStreamMode::EditFallback {
            return self.deliver_edit_preview().await;
        }

        let preview = slice_utf8_chars(&self.accumulated, MAX_MESSAGE_LENGTH).to_string();
        let parse_mode = self.effective_parse_mode();
        match self
            .adapter
            .send_message_draft(
                &self.chat_id,
                self.draft_id,
                &preview,
                parse_mode,
                self.config.message_thread_id,
            )
            .await
        {
            Ok(()) => Ok(preview),
            Err(err) if is_draft_unsupported_error(&err) => {
                let err_detail = err.to_string();
                warn!(
                    chat_id = %self.chat_id,
                    draft_id = self.draft_id,
                    error = %err_detail,
                    "Telegram sendMessageDraft unsupported for this chat"
                );
                self.activate_edit_fallback();
                if self.ephemeral_only {
                    return Err(err);
                }
                self.deliver_edit_preview().await
            }
            Err(err) => Err(err),
        }
    }

    fn activate_edit_fallback(&mut self) {
        self.mode = TelegramDraftStreamMode::EditFallback;
        self.fell_back_to_edits = true;
        self.adapter
            .remember_draft_fallback(&self.chat_id, self.config.message_thread_id);
    }

    async fn deliver_edit_preview(&mut self) -> Result<String, GatewayError> {
        let preview_end = self
            .accumulated
            .floor_char_boundary(MAX_MESSAGE_LENGTH.min(self.accumulated.len()));
        let preview = self.accumulated[..preview_end].to_string();
        let parse_mode = self.effective_parse_mode();
        if let Some(message_id) = self.fallback_message_id {
            self.edit_text_with_parse_fallback(message_id, &preview, parse_mode)
                .await?;
            return Ok(preview);
        }
        let sent_ids = self
            .send_chunk_with_parse_fallback(&preview, parse_mode, self.config.reply_to_message_id)
            .await?;
        self.fallback_message_id = sent_ids.first().copied();
        Ok(preview)
    }

    async fn send_final_chunks(&mut self) -> Result<(), GatewayError> {
        let parse_mode = self.effective_parse_mode();
        let reply_to = self.config.reply_to_message_id;
        let chunks = split_message(&self.accumulated, MAX_MESSAGE_LENGTH);
        // Each pre-split chunk is one permanent Telegram message, including
        // a preview promoted to the first message by editing it in place.
        for (idx, chunk) in chunks.iter().enumerate().skip(self.committed_ids.len()) {
            if let (0, Some(message_id)) = (idx, self.fallback_message_id) {
                if *chunk != self.last_flushed_preview {
                    self.edit_text_with_parse_fallback(message_id, chunk, parse_mode)
                        .await?;
                }
                self.committed_ids.push(message_id);
                continue;
            }
            let chunk_reply_to =
                reply_to.filter(|_| self.adapter.should_thread_reply(reply_to, idx));
            let ids = self
                .send_chunk_with_parse_fallback(chunk, parse_mode, chunk_reply_to)
                .await?;
            self.committed_ids.extend(ids);
        }
        Ok(())
    }

    async fn send_chunk_with_parse_fallback(
        &self,
        chunk: &str,
        parse_mode: Option<&str>,
        reply_to: Option<i64>,
    ) -> Result<Vec<i64>, GatewayError> {
        let parse_mode = self.effective_chunk_parse_mode(chunk, parse_mode);
        let (base_chat_id, thread_id) =
            normalize_thread_id(&self.chat_id, self.config.message_thread_id);
        if matches!(self.config.parse_mode, Some(ParseMode::Plain)) {
            return self
                .adapter
                .send_text_chunks(base_chat_id, chunk, None, reply_to, None, thread_id)
                .await;
        }
        match self
            .adapter
            .send_text_inner(base_chat_id, chunk, parse_mode, reply_to, None, thread_id)
            .await
        {
            Ok(ids) => Ok(ids),
            Err(err) if parse_mode.is_some() && is_telegram_parse_error(&err) => {
                let err_detail = err.to_string();
                warn!(
                    chat_id = base_chat_id,
                    error = %err_detail,
                    "Telegram sendMessage parse error during draft stream; retrying as plain text"
                );
                self.adapter
                    .send_text_chunks(base_chat_id, chunk, None, reply_to, None, thread_id)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    async fn edit_once_allow_not_modified(
        &self,
        target_chat: &str,
        msg_id: &str,
        text: &str,
        parse_mode: Option<&str>,
    ) -> Result<(), GatewayError> {
        let result = if matches!(self.config.parse_mode, Some(ParseMode::Plain)) {
            let (chat_id, thread_id) =
                normalize_thread_id(target_chat, self.config.message_thread_id);
            self.adapter
                .edit_text_message(chat_id, msg_id, text, None, thread_id)
                .await
        } else {
            self.adapter
                .edit_text(target_chat, msg_id, text, parse_mode)
                .await
        };
        match result {
            Ok(()) => Ok(()),
            Err(err) if TelegramAdapter::rich_not_modified_error(&err) => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn edit_text_with_parse_fallback(
        &self,
        message_id: i64,
        text: &str,
        parse_mode: Option<&str>,
    ) -> Result<(), GatewayError> {
        let parse_mode = self.effective_chunk_parse_mode(text, parse_mode);
        let target_chat = draft_capability_key(&self.chat_id, self.config.message_thread_id);
        let msg_id = message_id.to_string();
        match self
            .edit_once_allow_not_modified(&target_chat, &msg_id, text, parse_mode)
            .await
        {
            Ok(()) => Ok(()),
            Err(err) if parse_mode.is_some() && is_telegram_parse_error(&err) => {
                let err_detail = err.to_string();
                warn!(
                    chat_id = %target_chat,
                    message_id,
                    error = %err_detail,
                    "Telegram editMessageText parse error during draft stream; retrying as plain text"
                );
                self.edit_once_allow_not_modified(&target_chat, &msg_id, text, None)
                    .await
            }
            Err(err) => Err(err),
        }
    }
}
