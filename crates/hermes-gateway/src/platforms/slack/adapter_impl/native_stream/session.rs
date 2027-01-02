//! High-level unified Slack streaming session supporting native AI streams
//! and seamless `chat.postMessage` / `chat.update` fallback delivery.

use std::fmt;

use hermes_core::errors::GatewayError;
use serde_json::Value;

use super::types::{normalize_optional_field, validate_stop_blocks};
use super::{
    SlackAdapter, SlackNativeStreamHandle, SlackStartStreamRequest, SlackStopStreamOptions,
    SlackStreamStartError,
};
use crate::platforms::slack::{split_message, MAX_MESSAGE_LENGTH};

/// Fallback accessibility text sent when attaching finish blocks without a body.
const FALLBACK_BLOCKS_LABEL: &str = "Stream update";

/// Transport mode used by a `SlackStreamSession`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlackStreamMode {
    /// Native Slack streaming (`chat.startStream` / `chat.appendStream` / `chat.stopStream`).
    Native,
    /// Fallback streaming via `chat.postMessage` and `chat.update`.
    FallbackUpdate,
}

/// Lifecycle state of a `SlackStreamSession`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlackStreamState {
    Active,
    Finished,
    Cancelled,
}

/// Summary returned when a `SlackStreamSession` finishes cleanly.
#[derive(Clone, PartialEq, Eq)]
pub struct SlackStreamSummary {
    /// Delivery transport used for this stream.
    pub mode: SlackStreamMode,
    /// Target Slack channel ID.
    pub channel: String,
    /// Message timestamp (`ts`) of the latest streamed message, if any was sent.
    pub ts: Option<String>,
    /// Thread root timestamp if the stream ran inside a thread.
    pub thread_ts: Option<String>,
    /// Full content delivered during the session.
    pub content: String,
    /// Total number of non-empty delivery chunks or updates sent.
    pub chunks_sent: usize,
}

impl fmt::Debug for SlackStreamSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackStreamSummary")
            .field("mode", &self.mode)
            .field("chunks_sent", &self.chunks_sent)
            .finish_non_exhaustive()
    }
}

struct FallbackStreamState {
    channel: String,
    thread_ts: Option<String>,
    active_ts: Option<String>,
    active_message_text: String,
    accumulated: String,
    stop_start: Option<usize>,
    chunks_sent: usize,
    message_limit_bytes: usize,
}

impl FallbackStreamState {
    fn new(channel: &str, thread_ts: Option<String>, message_limit_bytes: usize) -> Self {
        Self {
            channel: channel.to_string(),
            thread_ts,
            active_ts: None,
            active_message_text: String::new(),
            accumulated: String::new(),
            stop_start: None,
            chunks_sent: 0,
            message_limit_bytes,
        }
    }

    async fn deliver_chunk(
        &mut self,
        adapter: &SlackAdapter,
        chunk: &str,
    ) -> Result<(), GatewayError> {
        let fits =
            self.active_message_text.len().saturating_add(chunk.len()) <= self.message_limit_bytes;
        if let Some(ts) = fits.then(|| self.active_ts.clone()).flatten() {
            return self.update_active_message(adapter, &ts, chunk).await;
        }
        self.post_new_chunk(adapter, chunk).await
    }

    async fn update_active_message(
        &mut self,
        adapter: &SlackAdapter,
        ts: &str,
        chunk: &str,
    ) -> Result<(), GatewayError> {
        let mut next_text = self.active_message_text.clone();
        next_text.push_str(chunk);
        adapter
            .update_message(&self.channel, ts, &next_text)
            .await?;
        self.active_message_text = next_text;
        self.accumulated.push_str(chunk);
        self.chunks_sent += 1;
        Ok(())
    }

    async fn post_new_chunk(
        &mut self,
        adapter: &SlackAdapter,
        chunk: &str,
    ) -> Result<(), GatewayError> {
        let target_thread = self.thread_ts.as_deref().or(self.active_ts.as_deref());
        let ts = adapter
            .post_message(&self.channel, chunk, target_thread)
            .await?;
        if self.thread_ts.is_none() {
            self.thread_ts = self.active_ts.clone();
        }
        self.active_ts = normalize_optional_field(Some(&ts)).map(str::to_string);
        self.active_message_text = chunk.to_string();
        self.accumulated.push_str(chunk);
        self.chunks_sent += 1;
        Ok(())
    }

    async fn post_final_blocks(
        &mut self,
        adapter: &SlackAdapter,
        blocks: &Value,
    ) -> Result<(), GatewayError> {
        let thread_target = self.thread_ts.as_deref().or(self.active_ts.as_deref());
        let ts = adapter
            .post_blocks(&self.channel, blocks, FALLBACK_BLOCKS_LABEL, thread_target)
            .await?;
        if self.active_ts.is_none() {
            self.active_ts = normalize_optional_field(Some(&ts)).map(str::to_string);
        }
        Ok(())
    }
}

enum SessionBackend {
    Native(SlackNativeStreamHandle),
    Fallback(FallbackStreamState),
}

/// Unified high-level Slack streaming session abstracting native AI streaming
/// and `chat.postMessage` / `chat.update` fallback with bounded buffering.
pub struct SlackStreamSession<'adapter> {
    adapter: &'adapter SlackAdapter,
    backend: SessionBackend,
    state: SlackStreamState,
    pending_buffer: String,
    chunk_limit_bytes: usize,
    buffer_threshold_bytes: usize,
    max_total_bytes: usize,
}

impl fmt::Debug for SlackStreamSession<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackStreamSession")
            .field("mode", &self.mode())
            .field("state", &self.state)
            .field("pending_bytes", &self.pending_buffer.len())
            .field("chunk_limit_bytes", &self.chunk_limit_bytes)
            .field("buffer_threshold_bytes", &self.buffer_threshold_bytes)
            .field("max_total_bytes", &self.max_total_bytes)
            .finish_non_exhaustive()
    }
}

impl<'adapter> SlackStreamSession<'adapter> {
    pub(super) fn from_native(
        adapter: &'adapter SlackAdapter,
        request: &SlackStartStreamRequest,
        handle: SlackNativeStreamHandle,
    ) -> Self {
        let chunk_limit_bytes = handle.max_chunk_bytes();
        Self {
            adapter,
            backend: SessionBackend::Native(handle),
            state: SlackStreamState::Active,
            pending_buffer: String::new(),
            chunk_limit_bytes,
            buffer_threshold_bytes: request.effective_buffer_threshold(),
            max_total_bytes: request.effective_max_total_bytes(),
        }
    }

    pub(super) async fn start_fallback(
        adapter: &'adapter SlackAdapter,
        request: &SlackStartStreamRequest,
        channel: &str,
    ) -> Result<Self, SlackStreamStartError<'adapter>> {
        let chunk_limit_bytes = request.effective_chunk_bytes().min(MAX_MESSAGE_LENGTH);
        let thread_ts = normalize_optional_field(request.thread_ts.as_deref()).map(str::to_string);
        let fallback = FallbackStreamState::new(channel, thread_ts, chunk_limit_bytes);
        let mut session = Self {
            adapter,
            backend: SessionBackend::Fallback(fallback),
            state: SlackStreamState::Active,
            pending_buffer: String::new(),
            chunk_limit_bytes,
            buffer_threshold_bytes: request.effective_buffer_threshold().min(chunk_limit_bytes),
            max_total_bytes: request.effective_max_total_bytes(),
        };
        if let Some(initial) = request.initial_text.as_deref().filter(|s| !s.is_empty()) {
            let chunks = split_message(initial, chunk_limit_bytes);
            for (idx, chunk) in chunks.iter().enumerate() {
                if let Err(error) = session.deliver_single_chunk(chunk).await {
                    if idx == 0 {
                        return Err(error.into());
                    }
                    for remaining in &chunks[idx..] {
                        session.pending_buffer.push_str(remaining);
                    }
                    return Err(SlackStreamStartError::PartialFallback {
                        error,
                        session: Box::new(session),
                    });
                }
            }
        }
        Ok(session)
    }

    /// Delivery transport mode of this session.
    #[must_use]
    pub fn mode(&self) -> SlackStreamMode {
        match &self.backend {
            SessionBackend::Native(_) => SlackStreamMode::Native,
            SessionBackend::Fallback(_) => SlackStreamMode::FallbackUpdate,
        }
    }

    /// Current lifecycle state (`Active`, `Finished`, or `Cancelled`).
    #[must_use]
    pub fn state(&self) -> SlackStreamState {
        self.state
    }

    /// Target Slack channel ID.
    #[must_use]
    pub fn channel(&self) -> &str {
        match &self.backend {
            SessionBackend::Native(handle) => handle.channel(),
            SessionBackend::Fallback(fallback) => &fallback.channel,
        }
    }

    /// Current message timestamp (`ts`), if a Slack message has been created.
    #[must_use]
    pub fn ts(&self) -> Option<&str> {
        match &self.backend {
            SessionBackend::Native(handle) => Some(handle.ts()),
            SessionBackend::Fallback(fallback) => fallback.active_ts.as_deref(),
        }
    }

    /// Thread root timestamp, if the session is delivering into a thread.
    #[must_use]
    pub fn thread_ts(&self) -> Option<&str> {
        match &self.backend {
            SessionBackend::Native(handle) => handle.thread_ts(),
            SessionBackend::Fallback(fallback) => fallback.thread_ts.as_deref(),
        }
    }

    /// Underlying native stream handle when running in `SlackStreamMode::Native`.
    #[must_use]
    pub fn native_handle(&self) -> Option<&SlackNativeStreamHandle> {
        match &self.backend {
            SessionBackend::Native(handle) => Some(handle),
            SessionBackend::Fallback(_) => None,
        }
    }

    /// Content already delivered to Slack (excluding unsent buffered bytes).
    #[must_use]
    pub fn delivered_content(&self) -> &str {
        match &self.backend {
            SessionBackend::Native(handle) => handle.streamed_content(),
            SessionBackend::Fallback(fallback) => &fallback.accumulated,
        }
    }

    /// Buffered bytes queued locally awaiting flush.
    #[must_use]
    pub fn pending_bytes(&self) -> usize {
        self.pending_buffer.len()
    }

    /// Append a text delta to the stream.
    ///
    /// Empty deltas are no-ops. When `buffer_threshold_bytes` is configured, small deltas
    /// are coalesced locally until the threshold is reached or `flush`/`finish` is called.
    pub async fn append(&mut self, delta: &str) -> Result<(), GatewayError> {
        self.ensure_active()?;
        if delta.is_empty() {
            return Ok(());
        }
        if !self.delivered_final_prefix().is_empty() {
            return Err(GatewayError::SendFailed(
                "Slack finish partially delivered. Retry finish.".into(),
            ));
        }
        self.ensure_within_budget(delta)?;
        self.pending_buffer.push_str(delta);
        if self.pending_buffer.len() >= self.buffer_threshold_bytes {
            self.flush().await?;
        }
        Ok(())
    }

    /// Flush any buffered deltas to Slack immediately.
    pub async fn flush(&mut self) -> Result<(), GatewayError> {
        self.ensure_active()?;
        if self.pending_buffer.is_empty() {
            return Ok(());
        }
        for chunk in split_message(&self.pending_buffer, self.chunk_limit_bytes) {
            self.deliver_single_chunk(&chunk).await?;
            // Keep unacknowledged text in the session if the future is dropped.
            self.pending_buffer.drain(..chunk.len());
        }
        Ok(())
    }

    fn delivered_final_prefix(&self) -> &str {
        let start = match &self.backend {
            SessionBackend::Native(handle) => handle.stop_start,
            SessionBackend::Fallback(fallback) => fallback.stop_start,
        };
        start.map_or("", |offset| &self.delivered_content()[offset..])
    }

    /// Finalise the stream, flushing any pending deltas plus optional final text and blocks.
    /// Retry with the same final text after a partially acknowledged delivery.
    pub async fn finish(
        &mut self,
        options: &SlackStopStreamOptions,
    ) -> Result<SlackStreamSummary, GatewayError> {
        self.ensure_active()?;
        let valid_blocks = validate_stop_blocks(options.blocks.as_ref())?.cloned();
        let final_delta = options.final_text.as_deref().unwrap_or_default();
        let remaining = super::remaining_final_text(final_delta, self.delivered_final_prefix())?;
        self.ensure_within_budget(remaining)?;
        // Native stop tracks its own prefix for direct API callers as well.
        let text = if matches!(self.backend, SessionBackend::Native(_)) {
            final_delta
        } else {
            remaining
        };
        self.finish_backend(text, valid_blocks).await?;
        self.state = SlackStreamState::Finished;
        Ok(self.build_summary())
    }

    /// Cancel an active stream, discarding unsent buffered text and stopping any live
    /// native Slack stream so the client does not leave a dangling spinner open.
    pub async fn cancel(&mut self) -> Result<(), GatewayError> {
        match self.state {
            SlackStreamState::Cancelled => return Ok(()),
            SlackStreamState::Finished => {
                return Err(GatewayError::SendFailed(
                    "Cannot cancel an already finished Slack stream session".into(),
                ));
            }
            SlackStreamState::Active => {}
        }
        if let SessionBackend::Native(handle) = &mut self.backend {
            self.adapter
                .stop_stream(handle, &SlackStopStreamOptions::default())
                .await?;
        }
        self.pending_buffer.clear();
        self.state = SlackStreamState::Cancelled;
        Ok(())
    }

    fn ensure_active(&self) -> Result<(), GatewayError> {
        if self.state != SlackStreamState::Active {
            return Err(GatewayError::SendFailed(
                "Slack stream session is no longer active".into(),
            ));
        }
        Ok(())
    }

    fn ensure_within_budget(&self, incoming: &str) -> Result<(), GatewayError> {
        let queued = self
            .delivered_content()
            .len()
            .saturating_add(self.pending_buffer.len());
        if queued.saturating_add(incoming.len()) > self.max_total_bytes {
            return Err(GatewayError::SendFailed(
                "Slack stream exceeded maximum total byte budget".into(),
            ));
        }
        super::ensure_chunk_capacity(incoming, self.chunk_limit_bytes)?;
        if let SessionBackend::Native(handle) = &self.backend {
            super::ensure_native_character_limit(&[
                handle.streamed_content(),
                &self.pending_buffer,
                incoming,
            ])?;
        }
        Ok(())
    }

    async fn deliver_single_chunk(&mut self, chunk: &str) -> Result<(), GatewayError> {
        match &mut self.backend {
            SessionBackend::Native(handle) => {
                self.adapter.append_stream_single_chunk(handle, chunk).await
            }
            SessionBackend::Fallback(fallback) => fallback.deliver_chunk(self.adapter, chunk).await,
        }
    }

    async fn finish_backend(
        &mut self,
        final_delta: &str,
        blocks: Option<Value>,
    ) -> Result<(), GatewayError> {
        let flush_native = self.should_flush_native_before_stop(final_delta);
        match &mut self.backend {
            SessionBackend::Native(handle) => {
                if flush_native {
                    for chunk in split_message(&self.pending_buffer, self.chunk_limit_bytes) {
                        self.adapter
                            .append_stream_single_chunk(handle, &chunk)
                            .await?;
                        self.pending_buffer.drain(..chunk.len());
                    }
                }
                stop_native_handle(
                    self.adapter,
                    handle,
                    &self.pending_buffer,
                    final_delta,
                    blocks,
                )
                .await?;
                self.pending_buffer.clear();
                Ok(())
            }
            SessionBackend::Fallback(fallback) => {
                finish_fallback_backend(
                    self.adapter,
                    fallback,
                    &mut self.pending_buffer,
                    final_delta,
                    blocks.as_ref(),
                )
                .await
            }
        }
    }

    fn should_flush_native_before_stop(&self, final_delta: &str) -> bool {
        !self.pending_buffer.is_empty()
            && self.pending_buffer.len().saturating_add(final_delta.len()) > self.chunk_limit_bytes
    }

    fn build_summary(&self) -> SlackStreamSummary {
        let chunks_sent = match &self.backend {
            SessionBackend::Native(handle) => handle.chunks_sent(),
            SessionBackend::Fallback(fallback) => fallback.chunks_sent,
        };
        SlackStreamSummary {
            mode: self.mode(),
            channel: self.channel().to_string(),
            ts: self.ts().map(str::to_string),
            thread_ts: self.thread_ts().map(str::to_string),
            content: self.delivered_content().to_string(),
            chunks_sent,
        }
    }
}

fn build_stop_options(
    saved_pending: &str,
    final_delta: &str,
    blocks: Option<Value>,
) -> SlackStopStreamOptions {
    let combined = format!("{saved_pending}{final_delta}");
    SlackStopStreamOptions {
        final_text: (!combined.is_empty()).then_some(combined),
        blocks,
    }
}

async fn stop_native_handle(
    adapter: &SlackAdapter,
    handle: &mut SlackNativeStreamHandle,
    saved_pending: &str,
    final_delta: &str,
    blocks: Option<Value>,
) -> Result<(), GatewayError> {
    let stop_opts = build_stop_options(saved_pending, final_delta, blocks);
    adapter.stop_stream(handle, &stop_opts).await
}

async fn finish_fallback_backend(
    adapter: &SlackAdapter,
    fallback: &mut FallbackStreamState,
    pending_buffer: &mut String,
    final_delta: &str,
    blocks: Option<&Value>,
) -> Result<(), GatewayError> {
    let limit = fallback.message_limit_bytes;
    let start = fallback
        .accumulated
        .len()
        .saturating_add(pending_buffer.len());
    let can_coalesce = !pending_buffer.is_empty()
        && !final_delta.is_empty()
        && pending_buffer.len().saturating_add(final_delta.len()) <= limit;
    if can_coalesce {
        let combined = format!("{pending_buffer}{final_delta}");
        fallback.deliver_chunk(adapter, &combined).await?;
        fallback.stop_start.get_or_insert(start);
        pending_buffer.clear();
    } else {
        if !pending_buffer.is_empty() {
            for chunk in split_message(pending_buffer, limit) {
                fallback.deliver_chunk(adapter, &chunk).await?;
                pending_buffer.drain(..chunk.len());
            }
        }
        if !final_delta.is_empty() {
            for chunk in split_message(final_delta, limit) {
                fallback.deliver_chunk(adapter, &chunk).await?;
                fallback.stop_start.get_or_insert(start);
            }
        }
    }
    if let Some(block_array) = blocks {
        fallback.post_final_blocks(adapter, block_array).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod session_tests;

#[cfg(test)]
#[path = "session_fallback_tests.rs"]
mod session_fallback_tests;
