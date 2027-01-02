//! Types, validation, capability fallback cache, and response decoding
//! for Slack native AI streaming.

use std::collections::BTreeSet;
use std::fmt;
use std::io;

use hermes_core::errors::GatewayError;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::RwLock;

use crate::platforms::slack::{BlockKitMessage, SlackResponse, MAX_MESSAGE_LENGTH};

/// Default UTF-8 byte budget per Slack streaming chunk (`markdown_text`).
pub const SLACK_STREAM_DEFAULT_CHUNK_BYTES: usize = MAX_MESSAGE_LENGTH;

/// Conservative UTF-8 byte cap per call, separate from Slack's stream character limit.
pub const SLACK_STREAM_MAX_CHUNK_BYTES: usize = 12_000;

/// Default total streamed byte budget per session (256 KiB).
pub const SLACK_STREAM_DEFAULT_MAX_TOTAL_BYTES: usize = 256 * 1024;

/// Maximum Slack streaming Web API response body size read into memory (64 KiB).
pub(super) const MAX_STREAM_RESPONSE_BYTES: usize = 64 * 1024;

/// Maximum serialised Block Kit payload accepted before cloning or sending.
const MAX_STREAM_BLOCK_BYTES: usize = 64 * 1024;

/// Maximum distinct channel IDs cached before evicting the lowest sorted ID.
const MAX_CACHED_UNSUPPORTED_CHANNELS: usize = 512;

/// Scope at which Slack native streaming is known to be unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CapabilityFallbackScope {
    Adapter,
    Channel,
}

impl CapabilityFallbackScope {
    #[must_use]
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Adapter => "adapter",
            Self::Channel => "channel",
        }
    }
}

#[derive(Debug, Default)]
struct NativeStreamCapabilityState {
    adapter_unsupported: bool,
    unsupported_channels: BTreeSet<String>,
}

/// Thread-safe per-adapter cache tracking whether Slack native streaming is unsupported.
#[derive(Debug, Default)]
pub(crate) struct NativeStreamCapabilityCache {
    state: RwLock<NativeStreamCapabilityState>,
}

impl NativeStreamCapabilityCache {
    pub(super) async fn is_unsupported(&self, channel: &str) -> bool {
        let guard = self.state.read().await;
        guard.adapter_unsupported || guard.unsupported_channels.contains(channel)
    }

    pub(super) async fn record_unsupported(&self, scope: CapabilityFallbackScope, channel: &str) {
        self.record_unsupported_with_cap(scope, channel, MAX_CACHED_UNSUPPORTED_CHANNELS)
            .await;
    }

    async fn record_unsupported_with_cap(
        &self,
        scope: CapabilityFallbackScope,
        channel: &str,
        channel_cap: usize,
    ) {
        let mut guard = self.state.write().await;
        match scope {
            CapabilityFallbackScope::Adapter => {
                guard.adapter_unsupported = true;
                guard.unsupported_channels.clear();
            }
            CapabilityFallbackScope::Channel => {
                if channel_cap == 0
                    || guard.adapter_unsupported
                    || guard.unsupported_channels.contains(channel)
                {
                    return;
                }
                if guard.unsupported_channels.len() >= channel_cap {
                    let _ = guard.unsupported_channels.pop_first();
                }
                guard.unsupported_channels.insert(channel.to_string());
            }
        }
    }

    pub(super) async fn reset(&self) {
        let mut guard = self.state.write().await;
        guard.adapter_unsupported = false;
        guard.unsupported_channels.clear();
    }
}

/// Internal classification distinguishing unsupported streaming endpoints from fatal errors.
#[derive(Debug)]
pub(super) enum StreamApiError {
    Unsupported {
        scope: CapabilityFallbackScope,
        reason: String,
    },
    Fatal(GatewayError),
}

impl StreamApiError {
    #[must_use]
    pub(super) fn into_gateway_error(self, method: &str) -> GatewayError {
        match self {
            Self::Unsupported { reason, .. } => {
                GatewayError::SendFailed(format!("Slack {method} error: {reason}"))
            }
            Self::Fatal(err) => err,
        }
    }
}

/// Parameters for starting a Slack native AI stream (`chat.startStream`)
/// or a unified `SlackStreamSession` with automatic capability fallback.
#[derive(Clone, PartialEq, Eq)]
pub struct SlackStartStreamRequest {
    /// Target Slack channel ID.
    pub channel: String,
    /// Optional thread root timestamp for replying in a thread.
    pub thread_ts: Option<String>,
    /// Optional initial markdown/text chunk sent when opening the stream.
    pub initial_text: Option<String>,
    /// Optional recipient user ID for channel-scoped AI streams.
    pub recipient_user_id: Option<String>,
    /// Optional recipient team ID for shared-channel AI streams.
    pub recipient_team_id: Option<String>,
    /// Maximum UTF-8 bytes per streamed chunk (clamped to `[1, SLACK_STREAM_MAX_CHUNK_BYTES]`).
    pub max_chunk_bytes: usize,
    /// Optional minimum buffered bytes before `SlackStreamSession::append` auto-flushes.
    pub buffer_threshold_bytes: usize,
    /// Maximum total UTF-8 bytes accepted by a single stream session.
    pub max_total_bytes: usize,
}

impl fmt::Debug for SlackStartStreamRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackStartStreamRequest")
            .field("max_chunk_bytes", &self.max_chunk_bytes)
            .field("max_total_bytes", &self.max_total_bytes)
            .finish_non_exhaustive()
    }
}

impl SlackStartStreamRequest {
    /// Create a start-stream request for the given Slack channel with safe defaults.
    #[must_use]
    pub fn new(channel: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            thread_ts: None,
            initial_text: None,
            recipient_user_id: None,
            recipient_team_id: None,
            max_chunk_bytes: SLACK_STREAM_DEFAULT_CHUNK_BYTES,
            buffer_threshold_bytes: 0,
            max_total_bytes: SLACK_STREAM_DEFAULT_MAX_TOTAL_BYTES,
        }
    }

    /// Reply inside an existing Slack thread.
    #[must_use]
    pub fn with_thread_ts(mut self, thread_ts: impl Into<String>) -> Self {
        self.thread_ts = Some(thread_ts.into());
        self
    }

    /// Supply an initial text/markdown chunk when starting the stream.
    #[must_use]
    pub fn with_initial_text(mut self, text: impl Into<String>) -> Self {
        self.initial_text = Some(text.into());
        self
    }

    /// Set the target recipient user ID for channel streaming.
    #[must_use]
    pub fn with_recipient_user_id(mut self, user_id: impl Into<String>) -> Self {
        self.recipient_user_id = Some(user_id.into());
        self
    }

    /// Set the target recipient team ID for shared-channel streaming.
    #[must_use]
    pub fn with_recipient_team_id(mut self, team_id: impl Into<String>) -> Self {
        self.recipient_team_id = Some(team_id.into());
        self
    }

    /// Override the maximum UTF-8 bytes per emitted streaming chunk.
    #[must_use]
    pub fn with_max_chunk_bytes(mut self, max_chunk_bytes: usize) -> Self {
        self.max_chunk_bytes = max_chunk_bytes;
        self
    }

    /// Configure delta coalescing threshold for `SlackStreamSession::append`.
    #[must_use]
    pub fn with_buffer_threshold_bytes(mut self, buffer_threshold_bytes: usize) -> Self {
        self.buffer_threshold_bytes = buffer_threshold_bytes;
        self
    }

    /// Override the total streamed byte budget for the session.
    #[must_use]
    pub fn with_max_total_bytes(mut self, max_total_bytes: usize) -> Self {
        self.max_total_bytes = max_total_bytes;
        self
    }

    #[must_use]
    pub(super) fn effective_chunk_bytes(&self) -> usize {
        self.max_chunk_bytes.clamp(1, SLACK_STREAM_MAX_CHUNK_BYTES)
    }

    #[must_use]
    pub(super) fn effective_buffer_threshold(&self) -> usize {
        self.buffer_threshold_bytes
            .min(self.effective_chunk_bytes())
    }

    #[must_use]
    pub(super) fn effective_max_total_bytes(&self) -> usize {
        self.max_total_bytes.max(1)
    }
}

/// Finalisation options for `chat.stopStream` and `SlackStreamSession::finish`.
#[derive(Clone, Default, PartialEq)]
pub struct SlackStopStreamOptions {
    /// Optional final text/markdown delta appended before stopping the stream.
    pub final_text: Option<String>,
    /// Optional Block Kit blocks (feedback buttons, actions, context) attached on stop.
    pub blocks: Option<Value>,
}

impl fmt::Debug for SlackStopStreamOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackStopStreamOptions")
            .field("has_text", &self.final_text.is_some())
            .field("has_blocks", &self.blocks.is_some())
            .finish_non_exhaustive()
    }
}

impl SlackStopStreamOptions {
    /// Create empty stop options (close stream with no extra text or blocks).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a final text/markdown delta when stopping the stream.
    #[must_use]
    pub fn with_final_text(mut self, text: impl Into<String>) -> Self {
        self.final_text = Some(text.into());
        self
    }

    /// Attach raw Block Kit JSON blocks (must be a JSON array) when stopping the stream.
    #[must_use]
    pub fn with_blocks(mut self, blocks: Value) -> Self {
        self.blocks = Some(blocks);
        self
    }

    /// Attach a type-safe `BlockKitMessage` when stopping the stream.
    #[must_use]
    pub fn with_block_kit(mut self, message: &BlockKitMessage) -> Self {
        self.blocks = Some(message.to_json());
        self
    }
}

/// Active handle returned by `SlackAdapter::start_stream` (`chat.startStream`).
/// Keep one owner for the stream identity, delivered text and stop state.
#[derive(PartialEq, Eq)]
pub struct SlackNativeStreamHandle {
    /// Channel ID returned by Slack (or the requested channel ID).
    pub(super) channel: String,
    /// Message timestamp (`ts`) identifying the active stream on Slack.
    pub(super) ts: String,
    /// Optional thread root timestamp when streaming inside a thread.
    pub(super) thread_ts: Option<String>,
    pub(super) streamed_content: String,
    pub(super) stop_start: Option<usize>,
    pub(super) chunks_sent: usize,
    pub(super) max_chunk_bytes: usize,
    pub(super) max_total_bytes: usize,
    pub(super) stopped: bool,
}

impl fmt::Debug for SlackNativeStreamHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackNativeStreamHandle")
            .field("chunks_sent", &self.chunks_sent)
            .field("stopped", &self.stopped)
            .finish_non_exhaustive()
    }
}

impl SlackNativeStreamHandle {
    /// Channel ID where the stream message resides.
    #[must_use]
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// Message timestamp (`ts`) of the stream message.
    #[must_use]
    pub fn ts(&self) -> &str {
        &self.ts
    }

    /// Thread root timestamp, if the stream is inside a thread.
    #[must_use]
    pub fn thread_ts(&self) -> Option<&str> {
        self.thread_ts.as_deref()
    }

    /// Full content accepted by Slack across start, append, and stop calls.
    #[must_use]
    pub fn streamed_content(&self) -> &str {
        &self.streamed_content
    }

    /// Number of non-empty text chunks delivered to Slack.
    #[must_use]
    pub fn chunks_sent(&self) -> usize {
        self.chunks_sent
    }

    /// Effective per-chunk UTF-8 byte ceiling configured for this handle.
    #[must_use]
    pub fn max_chunk_bytes(&self) -> usize {
        self.max_chunk_bytes
    }

    /// Whether `chat.stopStream` has finalised this handle.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }
}

#[must_use]
pub(super) fn normalize_optional_field(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|item| !item.is_empty())
}

// The shared splitter always emits at least one whole character. Only limits
// below four bytes can exclude a UTF-8 character.
pub(super) fn ensure_chunk_capacity(text: &str, limit: usize) -> Result<(), GatewayError> {
    if matches!(limit, 1..=3) && text.chars().any(|ch| ch.len_utf8() > limit) {
        return Err(GatewayError::SendFailed(format!(
            "Slack stream character exceeds the {limit}-byte chunk limit"
        )));
    }
    Ok(())
}

pub(super) fn validate_start_request(
    request: &SlackStartStreamRequest,
) -> Result<&str, GatewayError> {
    let channel = request.channel.trim();
    if channel.is_empty() {
        return Err(GatewayError::SendFailed(
            "Slack stream channel must not be empty".into(),
        ));
    }
    let max_total = request.effective_max_total_bytes();
    let initial = request.initial_text.as_deref().unwrap_or_default();
    if initial.len() > max_total {
        return Err(GatewayError::SendFailed(
            "Slack stream initial text exceeds maximum total byte budget".into(),
        ));
    }
    ensure_chunk_capacity(initial, request.effective_chunk_bytes())?;
    Ok(channel)
}

struct BoundedByteCounter {
    remaining: usize,
}

impl io::Write for BoundedByteCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        self.remaining -= buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn validate_stop_blocks(blocks: Option<&Value>) -> Result<Option<&Value>, GatewayError> {
    let Some(value) = blocks else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Err(GatewayError::SendFailed(
            "Slack stream blocks must be a JSON array".into(),
        ));
    };
    if items.is_empty() {
        return Ok(None);
    }
    let mut counter = BoundedByteCounter {
        remaining: MAX_STREAM_BLOCK_BYTES,
    };
    serde_json::to_writer(&mut counter, value).map_err(|_| {
        GatewayError::SendFailed("Slack stream blocks exceed the 64 KiB limit".into())
    })?;
    Ok(Some(value))
}

#[must_use]
pub(super) fn classify_unsupported_stream_error(code: &str) -> Option<CapabilityFallbackScope> {
    match code.trim().to_ascii_lowercase().as_str() {
        "unknown_method" | "not_allowed_token_type" | "missing_scope" => {
            Some(CapabilityFallbackScope::Adapter)
        }
        "method_not_supported_for_channel_type" | "channel_type_not_supported" => {
            Some(CapabilityFallbackScope::Channel)
        }
        _ => None,
    }
}

#[must_use]
fn classify_unsupported_http_status(
    status: StatusCode,
) -> Option<(&'static str, CapabilityFallbackScope)> {
    match status {
        StatusCode::NOT_FOUND => Some(("http_404", CapabilityFallbackScope::Adapter)),
        StatusCode::NOT_IMPLEMENTED => Some(("http_501", CapabilityFallbackScope::Adapter)),
        _ => None,
    }
}

pub(super) fn parse_retry_after_header(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
}

fn classify_http_status_error(method: &str, status: StatusCode) -> StreamApiError {
    if let Some((reason, scope)) = classify_unsupported_http_status(status) {
        return StreamApiError::Unsupported {
            scope,
            reason: reason.to_string(),
        };
    }
    StreamApiError::Fatal(GatewayError::SendFailed(format!(
        "Slack {method} failed: HTTP {}",
        status.as_u16()
    )))
}

fn classify_slack_error_payload(
    method: &str,
    status: StatusCode,
    retry_after: Option<u64>,
    raw_error: Option<&str>,
) -> StreamApiError {
    let error_code = normalize_optional_field(raw_error).unwrap_or("unknown");
    if error_code.eq_ignore_ascii_case("ratelimited") {
        return StreamApiError::Fatal(GatewayError::RateLimited {
            retry_after_secs: retry_after,
        });
    }
    if let Some(scope) = classify_unsupported_stream_error(error_code) {
        return StreamApiError::Unsupported {
            scope,
            reason: error_code.to_string(),
        };
    }
    if let Some((reason, scope)) = classify_unsupported_http_status(status) {
        return StreamApiError::Unsupported {
            scope,
            reason: reason.to_string(),
        };
    }
    StreamApiError::Fatal(super::super::slack_api_error(method, error_code))
}

fn decode_parsed_stream_response(
    method: &str,
    status: StatusCode,
    retry_after: Option<u64>,
    result: SlackResponse,
) -> Result<SlackResponse, StreamApiError> {
    if !result.ok {
        return Err(classify_slack_error_payload(
            method,
            status,
            retry_after,
            result.error.as_deref(),
        ));
    }
    if status.is_success() {
        return Ok(result);
    }
    Err(classify_http_status_error(method, status))
}

pub(super) fn decode_stream_response(
    method: &str,
    status: StatusCode,
    retry_after: Option<u64>,
    bytes: &[u8],
) -> Result<SlackResponse, StreamApiError> {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(StreamApiError::Fatal(GatewayError::RateLimited {
            retry_after_secs: retry_after,
        }));
    }
    match serde_json::from_slice::<SlackResponse>(bytes) {
        Ok(result) => decode_parsed_stream_response(method, status, retry_after, result),
        Err(parse_err) if status.is_success() => {
            Err(StreamApiError::Fatal(GatewayError::SendFailed(format!(
                "Failed to parse Slack {method} response: line {} column {}",
                parse_err.line(),
                parse_err.column()
            ))))
        }
        Err(_) => Err(classify_http_status_error(method, status)),
    }
}

#[cfg(test)]
#[path = "types_tests.rs"]
mod types_tests;
