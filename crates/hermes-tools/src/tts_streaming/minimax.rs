// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! MiniMax `t2a_v2` HTTP backend.
//!
//! The response body contains hex-encoded audio bytes under
//! `data.audio`, plus a `base_resp.status_code` field that is zero on
//! success. We mirror Python's handling byte-for-byte.

use std::sync::OnceLock;

use async_trait::async_trait;
use reqwest::{Client, Response};
use serde_json::{json, Value};

use crate::cloud_guard::client_for;
use crate::tools::tts::TtsBackend;
use hermes_core::ToolError;

mod http_guard;

/// Default endpoint for MiniMax's `t2a_v2` (text-to-audio) API.
pub const DEFAULT_MINIMAX_BASE_URL: &str = "https://api.minimax.io/v1/t2a_v2";
/// Default MiniMax model (high-definition, multilingual).
pub const DEFAULT_MINIMAX_MODEL: &str = "speech-2.8-hd";
/// Default voice identifier.
pub const DEFAULT_MINIMAX_VOICE_ID: &str = "English_Graceful_Lady";

/// Voice / audio settings mirroring the Python config keys.
#[derive(Debug, Clone)]
pub struct MiniMaxVoiceSettings {
    pub voice_id: String,
    /// 0.5 to 2.0. Default: 1.
    pub speed: f32,
    /// 0.1 to 10. Default: 1.
    pub vol: f32,
    /// -12 to 12. Default: 0.
    pub pitch: i32,
    /// Desired sample rate in Hz. Default: 32000.
    pub sample_rate: u32,
    /// Desired bitrate in bps. Default: 128000.
    pub bitrate: u32,
    /// One of `"mp3"`, `"wav"`, `"flac"` (lower case).
    pub format: String,
    pub channel: u8,
}

impl Default for MiniMaxVoiceSettings {
    fn default() -> Self {
        Self {
            voice_id: DEFAULT_MINIMAX_VOICE_ID.to_string(),
            speed: 1.0,
            vol: 1.0,
            pitch: 0,
            sample_rate: 32_000,
            bitrate: 128_000,
            format: "mp3".to_string(),
            channel: 1,
        }
    }
}

// ---------------------------------------------------------------------------
// Backend
// ---------------------------------------------------------------------------

/// MiniMax TTS backend. Stateless except for the lazily initialised reqwest client.
pub struct MiniMaxTtsBackend {
    transport: MiniMaxTransport,
    api_key: Option<String>,
    model: String,
    settings: MiniMaxVoiceSettings,
    max_response_bytes: usize,
    max_error_bytes: usize,
}

enum MiniMaxTransport {
    Invalid(String),
    Ready {
        client: OnceLock<Result<Client, String>>,
        url: String,
        is_loopback: bool,
    },
}

fn has_proxy_env() -> bool {
    [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
}

fn init_transport(
    raw_url: &str,
    custom_builder: Option<reqwest::ClientBuilder>,
) -> MiniMaxTransport {
    let endpoint = match http_guard::validate_minimax_base_url(raw_url) {
        Ok(endpoint) => endpoint,
        Err(err) => return MiniMaxTransport::Invalid(err),
    };
    let client = match custom_builder
        .or_else(|| (!endpoint.is_loopback && has_proxy_env()).then(Client::builder))
    {
        Some(builder) => OnceLock::from(http_guard::build_minimax_client(
            builder,
            endpoint.is_loopback,
        )),
        None => OnceLock::new(),
    };
    MiniMaxTransport::Ready {
        client,
        url: endpoint.url,
        is_loopback: endpoint.is_loopback,
    }
}

impl MiniMaxTtsBackend {
    /// Construct from environment:
    /// * `MINIMAX_API_KEY`: required for runtime calls
    /// * `MINIMAX_BASE_URL`: optional override (default: `DEFAULT_MINIMAX_BASE_URL`)
    /// * `MINIMAX_MODEL`: optional override (default: `DEFAULT_MINIMAX_MODEL`)
    pub fn from_env() -> Self {
        Self::from_env_with(MiniMaxVoiceSettings::default())
    }

    pub fn from_env_with(settings: MiniMaxVoiceSettings) -> Self {
        let base_url = std::env::var("MINIMAX_BASE_URL")
            .unwrap_or_else(|_| DEFAULT_MINIMAX_BASE_URL.to_string());
        let model =
            std::env::var("MINIMAX_MODEL").unwrap_or_else(|_| DEFAULT_MINIMAX_MODEL.to_string());
        let api_key = std::env::var("MINIMAX_API_KEY").ok();
        let transport = init_transport(&base_url, None);
        Self {
            transport,
            api_key,
            model,
            settings,
            max_response_bytes: http_guard::MAX_SUCCESS_RESPONSE_BYTES,
            max_error_bytes: http_guard::MAX_ERROR_RESPONSE_BYTES,
        }
    }

    /// Apply the same redirect, timeout and loopback rules to a custom client builder.
    pub fn with_config(
        builder: reqwest::ClientBuilder,
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
        settings: MiniMaxVoiceSettings,
    ) -> Self {
        let raw_url = base_url.into();
        let transport = init_transport(&raw_url, Some(builder));
        Self {
            transport,
            api_key: Some(api_key.into()),
            model: model.into(),
            settings,
            max_response_bytes: http_guard::MAX_SUCCESS_RESPONSE_BYTES,
            max_error_bytes: http_guard::MAX_ERROR_RESPONSE_BYTES,
        }
    }

    #[cfg(test)]
    fn with_body_limits(mut self, max_response_bytes: usize, max_error_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self.max_error_bytes = max_error_bytes;
        self
    }

    #[cfg(test)]
    fn with_optional_api_key(mut self, api_key: Option<String>) -> Self {
        self.api_key = api_key;
        self
    }

    /// Build the JSON body Python's `_generate_minimax_tts` sends. Exposed
    /// for testing; the main request path builds it inline.
    pub fn build_payload(&self, text: &str, voice: Option<&str>) -> Value {
        let voice_id = voice.unwrap_or(&self.settings.voice_id);
        json!({
            "model": self.model,
            "text": text,
            "stream": false,
            "voice_setting": {
                "voice_id": voice_id,
                "speed": self.settings.speed,
                "vol": self.settings.vol,
                "pitch": self.settings.pitch,
            },
            "audio_setting": {
                "sample_rate": self.settings.sample_rate,
                "bitrate": self.settings.bitrate,
                "format": self.settings.format,
                "channel": self.settings.channel,
            },
        })
    }

    fn require_transport(&self) -> Result<(&Client, &str), ToolError> {
        match &self.transport {
            MiniMaxTransport::Invalid(err) => Err(ToolError::ExecutionFailed(err.clone())),
            MiniMaxTransport::Ready {
                client,
                url,
                is_loopback,
            } => client
                .get_or_init(|| {
                    http_guard::build_minimax_client(Client::builder().no_proxy(), *is_loopback)
                })
                .as_ref()
                .map(|http| (http, url.as_str()))
                .map_err(|err| ToolError::ExecutionFailed(err.clone())),
        }
    }

    async fn synthesize_to_bytes(
        &self,
        text: &str,
        voice: Option<&str>,
    ) -> Result<Vec<u8>, ToolError> {
        let api_key = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| ToolError::ExecutionFailed("MINIMAX_API_KEY not set".into()))?;
        let (client, base_url) = self.require_transport()?;
        let client = client_for(
            "Speech",
            base_url,
            &[&self.model],
            client,
            Some(http_guard::MINIMAX_REQUEST_TIMEOUT),
        )?;
        let payload = self.build_payload(text, voice);

        let resp = client
            .post(base_url)
            .header("Content-Type", "application/json")
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|err| {
                let detail = http_guard::redact_secret(&err.to_string(), api_key);
                ToolError::ExecutionFailed(format!("MiniMax request failed: {detail}"))
            })?;

        self.decode_http_response(resp, api_key).await
    }

    async fn decode_http_response(
        &self,
        resp: Response,
        api_key: &str,
    ) -> Result<Vec<u8>, ToolError> {
        let status = resp.status();
        if status.is_redirection() {
            return Err(ToolError::ExecutionFailed(format!(
                "MiniMax HTTP redirect blocked ({status})"
            )));
        }
        if !status.is_success() {
            let detail =
                http_guard::read_bounded_error_detail(resp, self.max_error_bytes, api_key).await;
            return Err(ToolError::ExecutionFailed(format!(
                "MiniMax HTTP {status}: {detail}"
            )));
        }
        let raw =
            http_guard::read_bounded_success_body(resp, self.max_response_bytes, api_key).await?;
        let body: Value = serde_json::from_slice(&raw).map_err(|err| {
            let detail = http_guard::redact_secret(&err.to_string(), api_key);
            ToolError::ExecutionFailed(format!("MiniMax JSON decode failed: {detail}"))
        })?;
        parse_response_audio_inner(&body)
            .map_err(|msg| ToolError::ExecutionFailed(http_guard::redact_secret(&msg, api_key)))
    }
}

impl Default for MiniMaxTtsBackend {
    fn default() -> Self {
        Self::from_env()
    }
}

#[async_trait]
impl TtsBackend for MiniMaxTtsBackend {
    async fn synthesize(
        &self,
        text: &str,
        voice: Option<&str>,
        _provider: Option<&str>,
        output_path: Option<&str>,
        _speed: Option<f64>,
    ) -> Result<String, ToolError> {
        let audio = self.synthesize_to_bytes(text, voice).await?;
        let suffix = match self.settings.format.as_str() {
            "wav" => "wav",
            "flac" => "flac",
            _ => "mp3",
        };
        let path = output_path
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join(format!("hermes_minimax_{}.{suffix}", uuid::Uuid::new_v4()))
            });
        tokio::fs::write(&path, &audio)
            .await
            .map_err(|e| ToolError::ExecutionFailed(format!("write audio: {e}")))?;
        Ok(json!({
            "provider": "minimax",
            "file": path.display().to_string(),
            "voice": voice.unwrap_or(&self.settings.voice_id),
            "model": self.model,
            "bytes": audio.len(),
        })
        .to_string())
    }
}

// ---------------------------------------------------------------------------
// Response parsing (shared with tests)
// ---------------------------------------------------------------------------

/// Extract and hex-decode the audio bytes from a successful MiniMax JSON
/// body. Returns `ToolError::ExecutionFailed` on any shape mismatch,
/// non-zero `base_resp.status_code`, or invalid hex.
pub fn parse_response_audio(body: &Value) -> Result<Vec<u8>, ToolError> {
    parse_response_audio_inner(body).map_err(ToolError::ExecutionFailed)
}

fn parse_response_audio_inner(body: &Value) -> Result<Vec<u8>, String> {
    let base_resp = body.get("base_resp").cloned().unwrap_or(Value::Null);
    let status_code = base_resp
        .get("status_code")
        .and_then(|v| v.as_i64())
        .unwrap_or(-1);
    if status_code != 0 {
        let msg = base_resp
            .get("status_msg")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown error");
        return Err(format!("MiniMax TTS error (code {status_code}): {msg}"));
    }
    let hex_audio = body
        .get("data")
        .and_then(|d| d.get("audio"))
        .and_then(|a| a.as_str())
        .unwrap_or("");
    if hex_audio.is_empty() {
        return Err("MiniMax TTS returned empty audio data".into());
    }
    decode_hex(hex_audio).map_err(|e| format!("MiniMax TTS returned malformed hex: {e}"))
}

fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    if !s.len().is_multiple_of(2) {
        return Err("odd number of hex digits".into());
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(c: u8) -> Result<u8, String> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(format!("invalid hex char '{}'", c as char)),
    }
}

#[cfg(test)]
mod tests;
