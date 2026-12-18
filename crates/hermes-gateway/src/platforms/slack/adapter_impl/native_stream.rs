//! Slack native AI streaming (`chat.startStream`, `chat.appendStream`, `chat.stopStream`)
//! with automatic capability detection and fallback caching.

use hermes_core::errors::GatewayError;
use serde_json::{json, Value};
use tracing::warn;

use super::SlackAdapter;
use crate::platforms::slack::{split_message, SlackResponse};

mod session;
mod types;
pub use session::{SlackStreamMode, SlackStreamSession, SlackStreamState, SlackStreamSummary};
pub(super) use types::NativeStreamCapabilityCache;
use types::{
    decode_stream_response, normalize_optional_field, parse_retry_after_header,
    validate_start_request, validate_stop_blocks, StreamApiError, MAX_STREAM_RESPONSE_BYTES,
};
pub use types::{
    SlackNativeStreamHandle, SlackStartStreamRequest, SlackStopStreamOptions,
    SLACK_STREAM_DEFAULT_CHUNK_BYTES, SLACK_STREAM_DEFAULT_MAX_TOTAL_BYTES,
    SLACK_STREAM_MAX_CHUNK_BYTES,
};

fn build_start_stream_body(
    channel: &str,
    request: &SlackStartStreamRequest,
    initial_chunk: Option<&str>,
) -> Value {
    let mut body = json!({ "channel": channel });
    if let Some(thread_ts) = normalize_optional_field(request.thread_ts.as_deref()) {
        body["thread_ts"] = Value::String(thread_ts.to_string());
    }
    if let Some(text) = initial_chunk {
        body["markdown_text"] = Value::String(text.to_string());
    }
    if let Some(user_id) = normalize_optional_field(request.recipient_user_id.as_deref()) {
        body["recipient_user_id"] = Value::String(user_id.to_string());
    }
    if let Some(team_id) = normalize_optional_field(request.recipient_team_id.as_deref()) {
        body["recipient_team_id"] = Value::String(team_id.to_string());
    }
    body
}

fn split_initial_chunks(initial_text: Option<&str>, chunk_bytes: usize) -> Vec<String> {
    match initial_text.filter(|text| !text.is_empty()) {
        Some(text) => split_message(text, chunk_bytes),
        None => Vec::new(),
    }
}

fn build_native_handle(
    requested_channel: &str,
    request: &SlackStartStreamRequest,
    resp: SlackResponse,
    first_chunk: Option<&str>,
    max_chunk_bytes: usize,
) -> Result<SlackNativeStreamHandle, StreamApiError> {
    let ts = normalize_optional_field(resp.ts.as_deref())
        .map(str::to_string)
        .ok_or_else(|| {
            StreamApiError::Fatal(GatewayError::SendFailed(
                "No ts in Slack chat.startStream response".into(),
            ))
        })?;
    let channel = normalize_optional_field(resp.channel.as_deref())
        .unwrap_or(requested_channel)
        .to_string();
    let thread_ts = normalize_optional_field(request.thread_ts.as_deref()).map(str::to_string);
    let streamed_content = first_chunk.unwrap_or_default().to_string();
    let chunks_sent = usize::from(first_chunk.is_some());
    Ok(SlackNativeStreamHandle {
        channel,
        ts,
        thread_ts,
        streamed_content,
        chunks_sent,
        max_chunk_bytes,
        max_total_bytes: request.effective_max_total_bytes(),
        stopped: false,
    })
}

fn ensure_handle_budget(
    handle: &SlackNativeStreamHandle,
    incoming_bytes: usize,
) -> Result<(), GatewayError> {
    if handle.streamed_content.len().saturating_add(incoming_bytes) > handle.max_total_bytes {
        return Err(GatewayError::SendFailed(
            "Slack native stream exceeded maximum total byte budget".into(),
        ));
    }
    Ok(())
}

async fn read_bounded_response_bytes(
    mut resp: reqwest::Response,
    method: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, StreamApiError> {
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        StreamApiError::Fatal(GatewayError::SendFailed(format!(
            "Failed to read Slack {method} response body: {}",
            err.without_url()
        )))
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(StreamApiError::Fatal(GatewayError::SendFailed(format!(
                "Slack {method} response exceeded {max_bytes}-byte limit"
            ))));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn build_stop_stream_body(
    handle: &SlackNativeStreamHandle,
    tail_chunk: Option<&str>,
    valid_blocks: Option<&Value>,
) -> Value {
    let mut body = json!({
        "channel": handle.channel,
        "ts": handle.ts,
    });
    if let Some(text) = tail_chunk {
        body["markdown_text"] = Value::String(text.to_string());
    }
    if let Some(blocks) = valid_blocks {
        body["blocks"] = blocks.clone();
    }
    body
}

impl SlackAdapter {
    /// Return whether native streaming has been cached as unsupported for `channel`.
    pub async fn is_native_streaming_cached_unsupported(&self, channel: &str) -> bool {
        self.native_stream_capability
            .is_unsupported(channel.trim())
            .await
    }

    /// Clear cached native streaming capability fallbacks for this adapter.
    pub async fn reset_native_streaming_capability_cache(&self) {
        self.native_stream_capability.reset().await;
    }

    /// Open a Slack native AI stream via `chat.startStream`.
    pub async fn start_stream(
        &self,
        request: &SlackStartStreamRequest,
    ) -> Result<SlackNativeStreamHandle, GatewayError> {
        self.start_stream_internal(request)
            .await
            .map_err(|err| err.into_gateway_error("chat.startStream"))
    }

    /// Append incremental text/markdown deltas to an active stream via `chat.appendStream`.
    ///
    /// Empty deltas are a strict no-op. Oversized deltas are split on UTF-8 character
    /// boundaries to stay within the handle's configured chunk limit.
    pub async fn append_stream(
        &self,
        handle: &mut SlackNativeStreamHandle,
        delta: &str,
    ) -> Result<(), GatewayError> {
        if handle.stopped {
            return Err(GatewayError::SendFailed(
                "Slack native stream is already stopped".into(),
            ));
        }
        if delta.is_empty() {
            return Ok(());
        }
        ensure_handle_budget(handle, delta.len())?;
        let chunks = split_message(delta, handle.max_chunk_bytes);
        for chunk in chunks {
            self.append_stream_single_chunk(handle, &chunk).await?;
        }
        Ok(())
    }

    /// Finalise an active Slack native stream via `chat.stopStream`.
    pub async fn stop_stream(
        &self,
        handle: &mut SlackNativeStreamHandle,
        options: &SlackStopStreamOptions,
    ) -> Result<(), GatewayError> {
        if handle.stopped {
            return Err(GatewayError::SendFailed(
                "Slack native stream is already stopped".into(),
            ));
        }
        let valid_blocks = validate_stop_blocks(options.blocks.as_ref())?;
        let tail_chunk = self
            .prepare_stop_tail_chunk(handle, options.final_text.as_deref())
            .await?;
        let body = build_stop_stream_body(handle, tail_chunk.as_deref(), valid_blocks);
        self.slack_stream_post("chat.stopStream", &body)
            .await
            .map_err(|err| err.into_gateway_error("chat.stopStream"))?;
        if let Some(text) = tail_chunk {
            handle.streamed_content.push_str(&text);
            handle.chunks_sent += 1;
        }
        handle.stopped = true;
        Ok(())
    }

    /// Start a unified `SlackStreamSession`, attempting native `chat.startStream` first and
    /// seamlessly falling back to `chat.postMessage` + `chat.update` when unsupported.
    pub async fn start_or_fallback_stream<'a>(
        &'a self,
        request: &SlackStartStreamRequest,
    ) -> Result<SlackStreamSession<'a>, GatewayError> {
        let channel = validate_start_request(request)?;
        if self.native_stream_capability.is_unsupported(channel).await {
            return SlackStreamSession::start_fallback(self, request, channel).await;
        }
        match self.start_stream_internal(request).await {
            Ok(handle) => Ok(SlackStreamSession::from_native(self, request, handle)),
            Err(StreamApiError::Unsupported { scope, reason }) => {
                let scope_label = scope.as_str();
                warn!(
                    channel = channel,
                    scope = scope_label,
                    reason = %reason,
                    "Slack native streaming unsupported; caching fallback to chat.postMessage/chat.update"
                );
                SlackStreamSession::start_fallback(self, request, channel).await
            }
            Err(StreamApiError::Fatal(err)) => Err(err),
        }
    }

    pub(super) async fn append_stream_single_chunk(
        &self,
        handle: &mut SlackNativeStreamHandle,
        chunk: &str,
    ) -> Result<(), GatewayError> {
        let body = json!({
            "channel": handle.channel,
            "ts": handle.ts,
            "markdown_text": chunk,
        });
        self.slack_stream_post("chat.appendStream", &body)
            .await
            .map_err(|err| err.into_gateway_error("chat.appendStream"))?;
        handle.streamed_content.push_str(chunk);
        handle.chunks_sent += 1;
        Ok(())
    }

    async fn prepare_stop_tail_chunk(
        &self,
        handle: &mut SlackNativeStreamHandle,
        final_text: Option<&str>,
    ) -> Result<Option<String>, GatewayError> {
        let Some(text) = final_text.filter(|value| !value.is_empty()) else {
            return Ok(None);
        };
        ensure_handle_budget(handle, text.len())?;
        let mut chunks = split_message(text, handle.max_chunk_bytes);
        let tail = chunks.pop();
        for chunk in chunks {
            self.append_stream_single_chunk(handle, &chunk).await?;
        }
        Ok(tail)
    }

    async fn start_stream_internal(
        &self,
        request: &SlackStartStreamRequest,
    ) -> Result<SlackNativeStreamHandle, StreamApiError> {
        let channel = validate_start_request(request).map_err(StreamApiError::Fatal)?;
        let chunk_bytes = request.effective_chunk_bytes();
        let initial_chunks = split_initial_chunks(request.initial_text.as_deref(), chunk_bytes);
        let first_chunk = initial_chunks.first().map(String::as_str);
        let body = build_start_stream_body(channel, request, first_chunk);
        let resp = match self.slack_stream_post("chat.startStream", &body).await {
            Ok(resp) => resp,
            Err(StreamApiError::Unsupported { scope, reason }) => {
                self.native_stream_capability
                    .record_unsupported(scope, channel)
                    .await;
                return Err(StreamApiError::Unsupported { scope, reason });
            }
            Err(err) => return Err(err),
        };
        let mut handle = build_native_handle(channel, request, resp, first_chunk, chunk_bytes)?;
        if initial_chunks.len() > 1 {
            self.append_initial_extra_chunks(&mut handle, &initial_chunks[1..])
                .await?;
        }
        Ok(handle)
    }

    async fn append_initial_extra_chunks(
        &self,
        handle: &mut SlackNativeStreamHandle,
        extra_chunks: &[String],
    ) -> Result<(), StreamApiError> {
        for extra_chunk in extra_chunks {
            if let Err(err) = self.append_stream_single_chunk(handle, extra_chunk).await {
                let _ = self
                    .stop_stream(handle, &SlackStopStreamOptions::default())
                    .await;
                return Err(StreamApiError::Fatal(err));
            }
        }
        Ok(())
    }

    async fn slack_stream_post(
        &self,
        method: &str,
        body: &Value,
    ) -> Result<SlackResponse, StreamApiError> {
        let url = format!("{}/{}", self.api_base, method);
        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.config.token))
            .header("Content-Type", "application/json; charset=utf-8")
            .json(body)
            .send()
            .await
            .map_err(|err| {
                StreamApiError::Fatal(GatewayError::SendFailed(format!(
                    "Slack {method} failed: {}",
                    err.without_url()
                )))
            })?;
        let status = resp.status();
        let retry_after = parse_retry_after_header(resp.headers());
        let bytes = read_bounded_response_bytes(resp, method, MAX_STREAM_RESPONSE_BYTES).await?;
        decode_stream_response(method, status, retry_after, &bytes)
    }
}

#[cfg(test)]
#[path = "native_stream_tests.rs"]
pub(super) mod native_stream_tests;
