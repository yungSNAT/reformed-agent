// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! LLM provider implementations.
//!
//! Provides concrete implementations of the `LlmProvider` trait for
//! OpenAI, Anthropic, and OpenRouter APIs.

use async_trait::async_trait;
use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use hermes_intelligence::anthropic_adapter::{
    default_anthropic_beta_header_value, forbids_sampling_params, get_anthropic_max_output,
    is_azure_anthropic_endpoint, is_oauth_token, is_third_party_endpoint, requires_bearer_auth,
    supports_fast_mode,
};
use hermes_intelligence::model_metadata::parse_context_limit_from_error;
use hermes_intelligence::supports_vision;

use crate::sse_buffer::{
    read_bounded_error_body, read_json_reply, SseEvents, MAX_ERROR_BODY_BYTES,
};

use hermes_core::{
    secret_values::mask_with, AgentError, FunctionCall, FunctionCallDelta, LlmProvider,
    LlmResponse, Message, MessageRole, StreamChunk, StreamDelta, ToolCall, ToolCallDelta,
    ToolSchema, UsageStats,
};

use crate::agent_loop::cut_reply::asks_for_rest;
use crate::credential_pool::{mark_if_rate_limited, CredentialPool, ReplacedKey};
use crate::provider_profiles;
use crate::rate_limit::RateLimitTracker;
use crate::tool_call_args::{
    arguments_end_early, arguments_value_to_string, can_cut_a_call, mark_last_call_unfinished,
};

mod redirect_guard;
mod strict_tool_call;
mod think_scrubber;
pub(crate) use redirect_guard::{
    format_reqwest_error, CROSS_ORIGIN_REDIRECT_ERR_LOWER, NO_CONNECTION, NO_REPLY_IN_TIME,
};

struct ChatRequestParams<'a> {
    messages: &'a [Message],
    tools: &'a [ToolSchema],
    max_tokens: Option<u32>,
    temperature: Option<f64>,
    effective_model: &'a str,
    extra_body: Option<&'a Value>,
    stream: bool,
}

pub(crate) const ACP_MULTIMODAL_PREFIX: &str = "__hermes_acp_parts_json__:";
/// `extra_body` key asking the Anthropic provider for the 1-hour cache tier
/// (`"1h"`). A local control: no provider sends it on the wire.
pub const PROMPT_CACHE_TTL_KEY: &str = "prompt_cache_ttl";

/// True for `extra_body` keys that steer this agent and never go on the wire.
pub(crate) fn is_local_control_key(key: &str) -> bool {
    matches!(
        key,
        "strict_tool_calls"
            | "strict_api"
            | "provider_strict"
            | "supports_vision"
            | PROMPT_CACHE_TTL_KEY
    )
}
pub const OPENAI_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub const OPENAI_CODEX_DYNAMIC_WIRE_MODEL: &str = "gpt-5.4";
const CODEX_CLOUDFLARE_ORIGINATOR: &str = "codex_cli_rs";

fn request_timeout_duration(seconds: Option<f64>) -> Option<Duration> {
    seconds.and_then(|value| {
        if value.is_finite() && value > 0.0 {
            Duration::try_from_secs_f64(value).ok()
        } else {
            None
        }
    })
}

/// How long a provider response may stay silent before its read fails, so a
/// stalled stream ends the turn instead of hanging it. Upstream gives a silent
/// stream 180 s by default, up to 600 s for slow reasoning models and 900 s
/// for a local server; this is the longest, so nothing upstream waits for is
/// cut short.
// shortcut: one ceiling for every provider and model, and the
// HERMES_STREAM_STALE_TIMEOUT variables are not read. Porting upstream's
// per-provider `stale_timeout_seconds`, context scaling and model floors would
// detect a stall sooner and honour a longer explicit deadline.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(900);
const RECONNECT_RETRY_COOLDOWN: Duration = Duration::from_secs(30);

fn should_attempt_reconnect_retry_at(slot: &Mutex<Option<Instant>>, now: Instant) -> bool {
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_some_and(|at| now.saturating_duration_since(at) < RECONNECT_RETRY_COOLDOWN) {
        return false;
    }
    *guard = Some(now);
    true
}

fn should_attempt_reconnect_retry(slot: &Mutex<Option<Instant>>) -> bool {
    should_attempt_reconnect_retry_at(slot, Instant::now())
}

fn clear_reconnect_retry_cooldown(slot: &Mutex<Option<Instant>>) {
    *slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}

/// Transport-level isolation policy applied when constructing provider HTTP clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HttpTransportPolicy {
    /// Standard HTTP client behaviour.
    #[default]
    Default,
    /// Follow HTTP redirects only within the initial request origin (scheme, host, port).
    SameOriginRedirect,
    /// Disable HTTP redirects (used for API-key verification so credentials are never forwarded).
    NoRedirect,
    /// Disable HTTP redirects and environment proxies (direct-endpoint isolation).
    NoRedirectNoProxy,
    /// Enforce local-only loopback transport: disable HTTP redirects, disable environment proxies,
    /// and pin `localhost` resolution to `127.0.0.1`. A model that Ollama runs in its cloud is
    /// refused.
    LocalOnly,
    /// The transport of `LocalOnly` where the cloud is allowed, so that every model may be asked.
    Loopback,
}

pub(crate) fn build_same_origin_provider_http_client(request_timeout: Option<Duration>) -> Client {
    provider_http_client_builder(request_timeout, STREAM_IDLE_TIMEOUT)
        .redirect(redirect_guard::same_origin_redirect_policy())
        .build()
        .expect("same-origin provider HTTP client")
}

pub(crate) fn build_restricted_http_client(
    builder: reqwest::ClientBuilder,
) -> Result<Client, AgentError> {
    builder
        .build()
        .map_err(|err| AgentError::Config(format!("failed to build restricted HTTP client: {err}")))
}

pub(crate) fn build_provider_http_client_with_policy(
    request_timeout: Option<Duration>,
    policy: HttpTransportPolicy,
) -> Result<Client, AgentError> {
    let mut builder = provider_http_client_builder(request_timeout, STREAM_IDLE_TIMEOUT);
    match policy {
        HttpTransportPolicy::Default => {}
        HttpTransportPolicy::SameOriginRedirect => {
            builder = builder.redirect(redirect_guard::same_origin_redirect_policy());
        }
        HttpTransportPolicy::NoRedirect => {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        HttpTransportPolicy::NoRedirectNoProxy => {
            builder = builder
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy();
        }
        HttpTransportPolicy::LocalOnly | HttpTransportPolicy::Loopback => {
            builder = builder
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .resolve("localhost", std::net::SocketAddr::from(([127, 0, 0, 1], 0)));
        }
    }
    build_restricted_http_client(builder)
}

/// Refuses `body` when its model is one that Ollama runs in its cloud and `policy` keeps the call on
/// this computer. The local Ollama would pass the conversation on.
fn refuse_ollama_cloud_model(policy: HttpTransportPolicy, body: &Value) -> Result<(), AgentError> {
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if policy != HttpTransportPolicy::LocalOnly
        || !hermes_config::safety::is_ollama_cloud_model(model)
    {
        return Ok(());
    }
    Err(AgentError::Config(format!(
        "Cloud escalation blocked for model '{}': Ollama runs this model in its cloud, which is not \
         allowed here (cloud_escalation=never), so nothing was sent. Choose a model that runs on \
         this computer.",
        model.trim()
    )))
}

fn provider_http_client_builder(
    request_timeout: Option<Duration>,
    idle: Duration,
) -> reqwest::ClientBuilder {
    let mut builder = Client::builder().read_timeout(idle);
    if let Some(timeout) = request_timeout {
        builder = builder.timeout(timeout);
    }
    builder
}

pub(crate) fn cached_provider_http_client(
    slot: &Mutex<Option<Client>>,
    request_timeout: Option<Duration>,
    policy: HttpTransportPolicy,
) -> Client {
    let mut guard = slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .get_or_insert_with(|| {
            build_provider_http_client_with_policy(request_timeout, policy)
                .expect("provider HTTP client")
        })
        .clone()
}

#[cfg(test)]
fn http_client_with_idle_timeout(request_timeout: Option<Duration>, idle: Duration) -> Client {
    provider_http_client_builder(request_timeout, idle)
        .build()
        .expect("provider HTTP client")
}

pub fn codex_cloudflare_headers(access_token: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        (
            "originator".to_string(),
            CODEX_CLOUDFLARE_ORIGINATOR.to_string(),
        ),
        (
            "User-Agent".to_string(),
            format!(
                "{CODEX_CLOUDFLARE_ORIGINATOR}/{}",
                env!("CARGO_PKG_VERSION")
            ),
        ),
    ];

    if let Some(account_id) = access_token.and_then(codex_chatgpt_account_id) {
        headers.push(("ChatGPT-Account-ID".to_string(), account_id));
    }

    headers
}

pub fn openai_codex_provider(
    api_key: impl Into<String>,
    model: impl Into<String>,
    base_url: Option<&str>,
) -> OpenAiProvider {
    openai_codex_provider_with_timeout(api_key, model, base_url, None)
}

pub fn openai_codex_provider_with_timeout(
    api_key: impl Into<String>,
    model: impl Into<String>,
    base_url: Option<&str>,
    request_timeout_seconds: Option<f64>,
) -> OpenAiProvider {
    let api_key = api_key.into();
    let base_url = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(OPENAI_CODEX_BASE_URL)
        .to_string();
    let mut provider = OpenAiProvider::new(api_key.as_str())
        .with_model(model)
        .with_base_url(base_url.as_str())
        .with_optional_request_timeout_seconds(request_timeout_seconds);
    if is_chatgpt_codex_base_url(base_url.as_str()) {
        provider = provider.with_headers(codex_cloudflare_headers(Some(api_key.as_str())));
    }
    provider
}

pub(crate) fn is_chatgpt_codex_base_url(base_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if !host.eq_ignore_ascii_case("chatgpt.com") {
        return false;
    }
    let path = parsed.path().to_ascii_lowercase();
    path == "/backend-api/codex" || path.starts_with("/backend-api/codex/")
}

pub fn codex_chatgpt_account_id(token: &str) -> Option<String> {
    let token = token.trim();
    if token.is_empty() {
        return None;
    }
    let payload = token.split('.').nth(1)?;
    let decoded = URL_SAFE_NO_PAD
        .decode(payload.as_bytes())
        .or_else(|_| URL_SAFE.decode(payload.as_bytes()))
        .ok()?;
    let claims: Value = serde_json::from_slice(&decoded).ok()?;
    claims
        .get("https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn is_codex_chatgpt_token(token: &str) -> bool {
    codex_chatgpt_account_id(token).is_some()
}

pub fn is_openai_dynamic_model_alias(model: &str) -> bool {
    matches!(
        model.trim().to_ascii_lowercase().as_str(),
        "dynamic" | "openai:dynamic" | "codex:dynamic" | "openai-codex:dynamic"
    )
}

pub fn resolve_openai_chatgpt_dynamic_wire_model(requested_model: &str, api_key: &str) -> String {
    let requested_model = requested_model.trim();
    if is_openai_dynamic_model_alias(requested_model) && is_codex_chatgpt_token(api_key) {
        OPENAI_CODEX_DYNAMIC_WIRE_MODEL.to_string()
    } else {
        requested_model.to_string()
    }
}

fn is_native_openai_base_url(base_url: &str) -> bool {
    if is_chatgpt_codex_base_url(base_url) {
        return true;
    }
    url::Url::parse(base_url.trim())
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .is_some_and(|host| host.eq_ignore_ascii_case("api.openai.com"))
}

fn resolve_openai_compatible_dynamic_wire_model(
    requested_model: &str,
    api_key: &str,
    base_url: &str,
) -> String {
    let requested_model = requested_model.trim();
    if is_openai_dynamic_model_alias(requested_model)
        && (is_codex_chatgpt_token(api_key) || is_native_openai_base_url(base_url))
    {
        OPENAI_CODEX_DYNAMIC_WIRE_MODEL.to_string()
    } else {
        requested_model.to_string()
    }
}

pub(crate) fn parse_acp_multimodal_parts(content: &str) -> Option<Vec<Value>> {
    let payload = content.trim().strip_prefix(ACP_MULTIMODAL_PREFIX)?;
    let parsed: Value = serde_json::from_str(payload).ok()?;
    let parts = parsed.as_array()?.clone();
    if parts.is_empty() {
        return None;
    }
    if !parts.iter().all(|part| {
        part.as_object()
            .and_then(|obj| obj.get("type"))
            .and_then(|v| v.as_str())
            .is_some()
    }) {
        return None;
    }
    Some(parts)
}

fn flatten_multimodal_parts_text(parts: &[Value]) -> String {
    let mut lines = Vec::new();
    for part in parts {
        let Some(obj) = part.as_object() else {
            continue;
        };
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "image_url" | "input_image" => {
                let url = obj
                    .get("image_url")
                    .and_then(|v| v.get("url"))
                    .and_then(|v| v.as_str())
                    .or_else(|| obj.get("image_url").and_then(|v| v.as_str()))
                    .or_else(|| obj.get("url").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !url.is_empty() {
                    if url
                        .get(..5)
                        .is_some_and(|head| head.eq_ignore_ascii_case("data:"))
                    {
                        lines.push("[Attached image]".to_string());
                    } else {
                        lines.push(format!("[Attached image]\nURL: {url}"));
                    }
                }
            }
            _ => {
                if let Some(text) = obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    lines.push(text.to_string());
                }
            }
        }
    }
    lines.join("\n")
}

fn anthropic_blocks_from_multimodal_parts(parts: &[Value]) -> Vec<Value> {
    let mut blocks = Vec::new();
    for part in parts {
        let Some(obj) = part.as_object() else {
            continue;
        };
        let kind = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "image_url" | "input_image" => {
                let url = obj
                    .get("image_url")
                    .and_then(|v| v.get("url"))
                    .and_then(|v| v.as_str())
                    .or_else(|| obj.get("image_url").and_then(|v| v.as_str()))
                    .or_else(|| obj.get("url").and_then(|v| v.as_str()))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !url.is_empty() {
                    let source =
                        hermes_intelligence::anthropic_adapter::image_source_from_openai_url(&url);
                    blocks.push(serde_json::json!({"type": "image", "source": source}));
                }
            }
            _ => {
                if let Some(text) = obj
                    .get("text")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    blocks.push(serde_json::json!({"type": "text", "text": text}));
                }
            }
        }
    }
    blocks
}

// ---------------------------------------------------------------------------
// GenericProvider — a flexible, config-driven provider
// ---------------------------------------------------------------------------

include!("provider/generic.rs");
include!("provider/openai.rs");
include!("provider/anthropic.rs");

// ---------------------------------------------------------------------------
// OpenRouterProvider
// ---------------------------------------------------------------------------

include!("provider/openrouter.rs");

#[cfg(test)]
mod tests;

#[cfg(test)]
mod redirect_guard_tests;

#[cfg(test)]
mod redirect_test_helpers;

#[cfg(test)]
mod default_reply_limit_tests;
#[cfg(test)]
mod generic_redirect_tests;

#[cfg(test)]
mod codex_redirect_tests;

#[cfg(test)]
mod forwarding_tests;

#[cfg(test)]
mod error_masking_tests;

#[cfg(test)]
mod native_url_tests;

#[cfg(test)]
mod ollama_cloud_tests;

#[cfg(test)]
mod coverage_extra {
    use super::*;

    #[test]
    fn multimodal_parts_edge_cases_and_fallback_types() {
        assert!(parse_acp_multimodal_parts(&format!("{ACP_MULTIMODAL_PREFIX}[]")).is_none());
        assert!(parse_acp_multimodal_parts(&format!("{ACP_MULTIMODAL_PREFIX}[{{}}]")).is_none());

        let parts = vec![
            serde_json::json!(42),
            serde_json::json!({"type": "text", "text": ""}),
            serde_json::json!({"type": "custom", "text": "fallback"}),
            serde_json::json!({"type": "custom", "text": ""}),
        ];
        assert_eq!(flatten_multimodal_parts_text(&parts), "fallback");
        let images = vec![
            serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}),
            serde_json::json!({"type": "image_url", "image_url": {"url": "DATA:image/png;base64,BBBB"}}),
            serde_json::json!({"type": "image_url", "image_url": {"url": "https://example.invalid/a.png"}}),
        ];
        assert_eq!(
            flatten_multimodal_parts_text(&images),
            "[Attached image]\n[Attached image]\n[Attached image]\nURL: https://example.invalid/a.png"
        );
        let blocks = anthropic_blocks_from_multimodal_parts(&parts);
        assert_eq!(
            blocks,
            vec![serde_json::json!({"type": "text", "text": "fallback"})]
        );
    }

    #[test]
    fn reconnect_retry_cooldown_honours_exact_boundary_and_clear() {
        let slot = Mutex::new(None);
        let start = Instant::now();
        assert!(should_attempt_reconnect_retry_at(&slot, start));
        assert!(!should_attempt_reconnect_retry_at(
            &slot,
            start + RECONNECT_RETRY_COOLDOWN - Duration::from_nanos(1),
        ));
        assert!(should_attempt_reconnect_retry_at(
            &slot,
            start + RECONNECT_RETRY_COOLDOWN,
        ));
        assert!(!should_attempt_reconnect_retry_at(
            &slot,
            start + RECONNECT_RETRY_COOLDOWN + Duration::from_secs(1),
        ));
        clear_reconnect_retry_cooldown(&slot);
        assert!(should_attempt_reconnect_retry_at(
            &slot,
            start + RECONNECT_RETRY_COOLDOWN + Duration::from_secs(1),
        ));
    }
}
