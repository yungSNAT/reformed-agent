//! Explicit API-key self-verification with zero env/store/OAuth fallback.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use hermes_agent::local_backends;
use hermes_agent::provider::{
    AnthropicProvider, GenericProvider, HttpTransportPolicy, OpenAiProvider, OpenRouterProvider,
};
use hermes_agent::provider_profiles::{
    self, normalize_runtime_provider_name, provider_default_base_url, COPILOT_BASE_URL,
    STEPFUN_BASE_URL,
};
use hermes_agent::providers_extra::{
    CopilotProvider, KimiProvider, MiniMaxProvider, NousProvider, QwenProvider,
};
use hermes_core::{AgentError, LlmProvider, Message};
use serde::{Deserialize, Serialize};

use crate::local_policy::{
    classify_provider_capability, is_safe_custom_endpoint_url, sanitize_url_for_diagnostic,
    supports_api_key_verification, validate_cloud_escalation, CloudEscalationPolicy,
    ProviderEndpointCapability,
};

pub const DEFAULT_VERIFY_TIMEOUT_SECONDS: u64 = 15;
const MAX_VERIFY_TIMEOUT_SECONDS: u64 = 120;

/// Request for explicit API-key verification.
///
/// [`verify_api_key`] always resolves [`CloudEscalationPolicy::effective`] against
/// `HERMES_CLOUD_ESCALATION` so the environment hard upper bound cannot be bypassed.
/// Custom `base_url` overrides are rejected unless `allow_custom_base_url` is explicitly `true`.
#[derive(Clone)]
pub struct ApiKeyVerificationRequest {
    pub provider: String,
    pub api_key: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub allow_custom_base_url: bool,
    pub timeout_seconds: Option<u64>,
    pub cloud_escalation: CloudEscalationPolicy,
}

impl fmt::Debug for ApiKeyVerificationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let safe_url = self.base_url.as_deref().map(sanitize_url_for_diagnostic);
        f.debug_struct("ApiKeyVerificationRequest")
            .field("provider", &self.provider)
            .field("api_key", &"[REDACTED]")
            .field("model", &self.model)
            .field("base_url", &safe_url)
            .field("allow_custom_base_url", &self.allow_custom_base_url)
            .field("timeout_seconds", &self.timeout_seconds)
            .field("cloud_escalation", &self.cloud_escalation)
            .finish()
    }
}

/// Classification of an explicit API-key verification probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyVerificationStatus {
    Valid,
    Unauthorized,
    Forbidden,
    RateLimited,
    BlockedByPolicy,
    NetworkError,
    ProviderError,
    InvalidInput,
}

/// Result of an explicit API-key verification probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeyVerificationResult {
    pub status: ApiKeyVerificationStatus,
    pub provider: String,
    pub model: String,
    pub message: String,
    pub retry_after_secs: Option<u64>,
}

impl ApiKeyVerificationResult {
    pub fn is_valid(&self) -> bool {
        self.status == ApiKeyVerificationStatus::Valid
    }
}

/// Resolve the effective cloud escalation policy combining `HERMES_CLOUD_ESCALATION`
/// and an explicit caller policy.
pub fn effective_cloud_escalation_policy(explicit: CloudEscalationPolicy) -> CloudEscalationPolicy {
    CloudEscalationPolicy::effective(explicit)
}

fn invalid_result(provider: String, model: String, message: String) -> ApiKeyVerificationResult {
    ApiKeyVerificationResult {
        status: ApiKeyVerificationStatus::InvalidInput,
        provider,
        model,
        message,
        retry_after_secs: None,
    }
}

/// Verify an explicit API key against a provider using a bounded, harmless probe.
/// Never falls back to environment variables, credential stores, OAuth, or `GatewayConfig`.
pub async fn verify_api_key(req: &ApiKeyVerificationRequest) -> ApiKeyVerificationResult {
    let raw_provider = req.provider.trim();
    let runtime_provider = normalize_runtime_provider_name(raw_provider);
    let model = resolve_probe_model(&runtime_provider, req.model.as_deref());

    if raw_provider.is_empty() || req.api_key.trim().is_empty() {
        return invalid_result(
            runtime_provider,
            model,
            "Provider name and non-empty API key are required.".to_string(),
        );
    }

    if !supports_api_key_verification(&runtime_provider) {
        return invalid_result(
            runtime_provider.clone(),
            model,
            format!(
                "Provider '{}' does not support static API-key verification.",
                runtime_provider
            ),
        );
    }

    let canonical_default_url = provider_default_base_url(raw_provider)
        .or_else(|| provider_default_base_url(&runtime_provider))
        .or_else(|| {
            local_backends::local_backend_spec(&runtime_provider).map(|s| s.default_base_url)
        })
        .map(ToString::to_string);

    let explicit_base_url = req
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(ref custom_url) = explicit_base_url {
        let matches_default = canonical_default_url
            .as_deref()
            .is_some_and(|def| def.eq_ignore_ascii_case(custom_url));
        if !matches_default && !req.allow_custom_base_url {
            return invalid_result(
                runtime_provider,
                model,
                "Custom base_url requires explicit opt-in (allow_custom_base_url=true)."
                    .to_string(),
            );
        }
        if !is_safe_custom_endpoint_url(custom_url) {
            return invalid_result(
                runtime_provider,
                model,
                format!(
                    "Rejected unsafe verification endpoint '{}'.",
                    sanitize_url_for_diagnostic(custom_url)
                ),
            );
        }
    } else if classify_provider_capability(&runtime_provider) == ProviderEndpointCapability::Unknown
    {
        return invalid_result(
            runtime_provider.clone(),
            model,
            format!(
                "Unknown provider '{}' requires an explicitly authorised custom base_url.",
                runtime_provider
            ),
        );
    }

    let effective_base_url = explicit_base_url.or(canonical_default_url);
    let effective_policy = effective_cloud_escalation_policy(req.cloud_escalation);

    if let Err(reason) = validate_cloud_escalation(
        effective_policy,
        raw_provider,
        &runtime_provider,
        effective_base_url.as_deref(),
    ) {
        return ApiKeyVerificationResult {
            status: ApiKeyVerificationStatus::BlockedByPolicy,
            provider: runtime_provider,
            model,
            message: scrub_secret(&reason, &req.api_key),
            retry_after_secs: None,
        };
    }

    let timeout_secs = req
        .timeout_seconds
        .unwrap_or(DEFAULT_VERIFY_TIMEOUT_SECONDS)
        .clamp(1, MAX_VERIFY_TIMEOUT_SECONDS);
    let transport_policy = if effective_policy.is_never() {
        HttpTransportPolicy::LocalOnly
    } else {
        HttpTransportPolicy::NoRedirect
    };
    let provider = build_explicit_api_key_provider(
        &runtime_provider,
        req.api_key.trim(),
        &model,
        effective_base_url,
        timeout_secs,
        transport_policy,
    );

    let probe = [Message::user("ping")];
    let deadline = Duration::from_secs(timeout_secs);
    match tokio::time::timeout(
        deadline,
        provider.chat_completion(&probe, &[], Some(1), Some(0.0), Some(&model), None),
    )
    .await
    {
        Err(_) => ApiKeyVerificationResult {
            status: ApiKeyVerificationStatus::NetworkError,
            provider: runtime_provider,
            model,
            message: format!("Verification timed out after {timeout_secs}s."),
            retry_after_secs: None,
        },
        Ok(Ok(_)) => ApiKeyVerificationResult {
            status: ApiKeyVerificationStatus::Valid,
            provider: runtime_provider,
            model,
            message: "API key verified successfully.".to_string(),
            retry_after_secs: None,
        },
        Ok(Err(err)) => {
            let (status, message, retry_after_secs) = classify_verification_error(&err);
            ApiKeyVerificationResult {
                status,
                provider: runtime_provider,
                model,
                message: scrub_secret(&message, &req.api_key),
                retry_after_secs,
            }
        }
    }
}

fn resolve_probe_model(runtime_provider: &str, requested: Option<&str>) -> String {
    if let Some(m) = requested.map(str::trim).filter(|m| !m.is_empty()) {
        return m.to_string();
    }
    match runtime_provider {
        "anthropic" => "claude-haiku-4-5-20251001".to_string(),
        "gemini" => "gemini-2.5-flash".to_string(),
        "openrouter" => "openai/gpt-4o-mini".to_string(),
        _ => "gpt-4o-mini".to_string(),
    }
}

pub(crate) fn build_explicit_api_key_provider(
    runtime_provider: &str,
    api_key: &str,
    model: &str,
    base_url: Option<String>,
    timeout_secs: u64,
    transport_policy: HttpTransportPolicy,
) -> Arc<dyn LlmProvider> {
    let timeout = Some(timeout_secs as f64);
    if let Some(url) = base_url.as_deref().filter(|_| {
        transport_policy == HttpTransportPolicy::LocalOnly && runtime_provider != "anthropic"
    }) {
        return Arc::new(
            GenericProvider::new(url.to_string(), api_key, model)
                .with_optional_request_timeout_seconds(timeout)
                .with_provider_profile(runtime_provider)
                .with_transport_policy(HttpTransportPolicy::LocalOnly),
        );
    }
    match runtime_provider {
        "openai" => {
            let mut p = OpenAiProvider::new(api_key)
                .with_model(model)
                .with_optional_request_timeout_seconds(timeout)
                .with_transport_policy(transport_policy);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "anthropic" => {
            let mut p = AnthropicProvider::new(api_key)
                .with_model(model)
                .with_optional_request_timeout_seconds(timeout)
                .with_transport_policy(transport_policy);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "openrouter" => match base_url {
            Some(url) => Arc::new(
                GenericProvider::new(url, api_key, model)
                    .with_optional_request_timeout_seconds(timeout)
                    .with_provider_profile(runtime_provider)
                    .with_transport_policy(transport_policy),
            ),
            None => Arc::new(
                OpenRouterProvider::new(api_key)
                    .with_model(model)
                    .with_optional_request_timeout_seconds(timeout),
            ),
        },
        "qwen" | "qwen-oauth" => {
            let mut p = QwenProvider::new(api_key)
                .with_model(model)
                .with_optional_request_timeout_seconds(timeout);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "kimi" | "moonshot" => {
            let mut p = KimiProvider::new(api_key)
                .with_model(model)
                .with_optional_request_timeout_seconds(timeout);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "minimax" => {
            let mut p = MiniMaxProvider::new(api_key)
                .with_model(model)
                .with_optional_request_timeout_seconds(timeout);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "gemini" => {
            let url = base_url
                .as_deref()
                .map(provider_profiles::gemini_openai_compatible_base_url)
                .unwrap_or_else(|| provider_profiles::GEMINI_OPENAI_BASE_URL.to_string());
            Arc::new(
                GenericProvider::new(url, api_key, model)
                    .with_optional_request_timeout_seconds(timeout)
                    .with_provider_profile(runtime_provider)
                    .with_transport_policy(transport_policy),
            )
        }
        "stepfun" => {
            let url = base_url.unwrap_or_else(|| STEPFUN_BASE_URL.to_string());
            Arc::new(
                GenericProvider::new(url, api_key, model)
                    .with_optional_request_timeout_seconds(timeout)
                    .with_provider_profile(runtime_provider)
                    .with_transport_policy(transport_policy),
            )
        }
        "nous" | "nous-api" => {
            let mut p = NousProvider::new(api_key)
                .with_model(model)
                .with_optional_request_timeout_seconds(timeout);
            if let Some(url) = base_url {
                p = p.with_base_url(url);
            }
            Arc::new(p)
        }
        "copilot" => Arc::new(
            CopilotProvider::new(
                base_url.unwrap_or_else(|| COPILOT_BASE_URL.to_string()),
                api_key,
            )
            .with_model(model)
            .with_optional_request_timeout_seconds(timeout),
        ),
        _ => {
            let url = base_url.unwrap_or_else(|| "https://api.openai.com/v1".to_string());
            Arc::new(
                GenericProvider::new(url, api_key, model)
                    .with_optional_request_timeout_seconds(timeout)
                    .with_provider_profile(runtime_provider)
                    .with_transport_policy(transport_policy),
            )
        }
    }
}

pub(crate) fn classify_verification_error(
    err: &AgentError,
) -> (ApiKeyVerificationStatus, String, Option<u64>) {
    match err {
        AgentError::RateLimited { retry_after_secs } => (
            ApiKeyVerificationStatus::RateLimited,
            "Rate limited by provider (HTTP 429); key validity could not be confirmed.".to_string(),
            *retry_after_secs,
        ),
        AgentError::Timeout(_) | AgentError::Io(_) => (
            ApiKeyVerificationStatus::NetworkError,
            "Network or timeout error while contacting provider.".to_string(),
            None,
        ),
        AgentError::Config(_) => (
            ApiKeyVerificationStatus::BlockedByPolicy,
            "Verification blocked by configuration policy.".to_string(),
            None,
        ),
        AgentError::AuthFailed(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("403") || lower.contains("forbidden") {
                (
                    ApiKeyVerificationStatus::Forbidden,
                    "API key lacks permission for this resource (HTTP 403 Forbidden).".to_string(),
                    None,
                )
            } else {
                (
                    ApiKeyVerificationStatus::Unauthorized,
                    "API key rejected by provider (HTTP 401 Unauthorized).".to_string(),
                    None,
                )
            }
        }
        AgentError::LlmApi(msg) => classify_llm_api_error(msg),
        _ => (
            ApiKeyVerificationStatus::ProviderError,
            "Provider returned an unexpected error during verification.".to_string(),
            None,
        ),
    }
}

fn classify_llm_api_error(msg: &str) -> (ApiKeyVerificationStatus, String, Option<u64>) {
    if let Some(code) = extract_http_status_code(msg) {
        return match code {
            401 => (
                ApiKeyVerificationStatus::Unauthorized,
                "API key rejected by provider (HTTP 401 Unauthorized).".to_string(),
                None,
            ),
            403 => (
                ApiKeyVerificationStatus::Forbidden,
                "API key lacks permission for this resource or model (HTTP 403 Forbidden)."
                    .to_string(),
                None,
            ),
            429 => (
                ApiKeyVerificationStatus::RateLimited,
                "Rate limited by provider (HTTP 429); key validity could not be confirmed."
                    .to_string(),
                None,
            ),
            other => (
                ApiKeyVerificationStatus::ProviderError,
                format!("Provider returned HTTP {other} during verification."),
                None,
            ),
        };
    }

    let lower = msg.to_ascii_lowercase();
    if lower.contains("http request failed")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection")
        || lower.contains("dns")
    {
        return (
            ApiKeyVerificationStatus::NetworkError,
            "Network error while contacting provider.".to_string(),
            None,
        );
    }

    (
        ApiKeyVerificationStatus::ProviderError,
        "Provider returned an error during verification.".to_string(),
        None,
    )
}

pub(crate) fn extract_http_status_code(msg: &str) -> Option<u16> {
    let rest = msg.strip_prefix("API error ")?;
    let digits = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    if digits.len() == 3 {
        digits.parse::<u16>().ok()
    } else {
        None
    }
}

pub(crate) fn scrub_secret(text: &str, api_key: &str) -> String {
    let mut out = text.to_string();
    if !api_key.is_empty() {
        out = out.replace(api_key, "[REDACTED]");
    }
    let trimmed = api_key.trim();
    if !trimmed.is_empty() {
        out = out.replace(trimmed, "[REDACTED]");
    }
    out
}
