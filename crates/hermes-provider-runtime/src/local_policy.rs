//! Local-first cloud escalation policy and strict loopback endpoint validation.

use std::net::{Ipv4Addr, Ipv6Addr};

use futures::StreamExt;
use hermes_agent::provider_profiles::normalize_runtime_provider_name;
use hermes_agent::vertex::VERTEX_PROVIDER_ID;
use hermes_core::{AgentError, LlmProvider};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CLOUD_ESCALATION_ENV: &str = "HERMES_CLOUD_ESCALATION";

/// Controls whether provider routing may contact non-loopback cloud endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloudEscalationPolicy {
    /// Cloud and local endpoints are both permitted.
    #[default]
    Allow,
    /// Only virtual providers and strict loopback endpoints on `base_url`-honouring
    /// adapters are permitted.
    Never,
}

impl CloudEscalationPolicy {
    /// Parse a policy string. Empty/whitespace or `"allow"` -> `Allow`; `"never"` -> `Never`;
    /// any unknown/invalid value fails closed to `Never`.
    pub fn parse_value(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("allow") {
            Self::Allow
        } else {
            Self::Never
        }
    }

    /// Read `HERMES_CLOUD_ESCALATION` from the environment (fail-closed on unknown values).
    pub fn from_env() -> Self {
        match std::env::var(CLOUD_ESCALATION_ENV) {
            Ok(raw) => Self::parse_value(&raw),
            Err(_) => Self::Allow,
        }
    }

    /// Return the more restrictive of `Self::from_env()` and `explicit`.
    /// `HERMES_CLOUD_ESCALATION=never` is a hard upper bound that explicit `Allow` cannot override.
    pub fn effective(explicit: Self) -> Self {
        match (Self::from_env(), explicit) {
            (Self::Never, _) | (_, Self::Never) => Self::Never,
            (Self::Allow, Self::Allow) => Self::Allow,
        }
    }

    pub fn is_never(self) -> bool {
        matches!(self, Self::Never)
    }
}

/// Endpoint capability classification owned by `hermes-provider-runtime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderEndpointCapability {
    /// Virtual provider (`moa`) that does not itself open a network connection.
    Virtual,
    /// Cloud-only provider (`vertex`, `openrouter`, `bedrock`, `codex`/`openai-codex`)
    /// rejected under `cloud_escalation = never` even when `base_url` is set.
    CloudOnly,
    /// Adapter that honours an explicit `base_url` (local backends, `openai`, `anthropic`,
    /// `generic`, and OpenAI-compatible profiles).
    BaseUrlHonouring,
}

/// Classify a provider's endpoint capability for local-first policy enforcement.
pub fn classify_provider_capability(provider: &str) -> ProviderEndpointCapability {
    let normalized = normalize_runtime_provider_name(provider);
    match normalized.as_str() {
        "moa" => ProviderEndpointCapability::Virtual,
        p if p == VERTEX_PROVIDER_ID
            || matches!(p, "openrouter" | "bedrock" | "codex" | "openai-codex") =>
        {
            ProviderEndpointCapability::CloudOnly
        }
        _ => ProviderEndpointCapability::BaseUrlHonouring,
    }
}

/// Whether the provider accepts an explicit static API key for self-verification.
pub fn supports_api_key_verification(provider: &str) -> bool {
    let normalized = normalize_runtime_provider_name(provider);
    !(normalized == VERTEX_PROVIDER_ID
        || matches!(
            normalized.as_str(),
            "moa" | "bedrock" | "codex" | "openai-codex"
        ))
}

/// Strictly validate that `raw` is an `http` or `https` URL pointing to a loopback host
/// (`127.0.0.0/8`, `[::1]`, or `localhost`) with no userinfo or ambiguous syntax.
pub fn is_strict_loopback_url(raw: &str) -> bool {
    let rest = if let Some(s) = strip_scheme_ignore_ascii_case(raw, "http://") {
        s
    } else if let Some(s) = strip_scheme_ignore_ascii_case(raw, "https://") {
        s
    } else {
        return false;
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }

    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((host, tail)) = after_open.split_once(']') else {
            return false;
        };
        if !valid_optional_port(tail) {
            return false;
        }
        return host.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }

    let (host, port_tail) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(port) = port_tail {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return false;
        }
    }

    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

fn strip_scheme_ignore_ascii_case<'a>(raw: &'a str, scheme: &str) -> Option<&'a str> {
    let prefix = raw.get(..scheme.len())?;
    prefix
        .eq_ignore_ascii_case(scheme)
        .then(|| &raw[scheme.len()..])
}

fn valid_optional_port(tail: &str) -> bool {
    if tail.is_empty() {
        return true;
    }
    let Some(port) = tail.strip_prefix(':') else {
        return false;
    };
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

/// Validate a provider and resolved endpoint against `CloudEscalationPolicy`.
pub fn validate_cloud_escalation(
    policy: CloudEscalationPolicy,
    provider_name: &str,
    runtime_provider: &str,
    base_url: Option<&str>,
) -> Result<(), String> {
    if !policy.is_never() {
        return Ok(());
    }

    match classify_provider_capability(runtime_provider) {
        ProviderEndpointCapability::Virtual => Ok(()),
        ProviderEndpointCapability::CloudOnly => Err(format!(
            "cloud escalation blocked by policy (cloud_escalation=never): provider '{}' is cloud-only",
            runtime_provider
        )),
        ProviderEndpointCapability::BaseUrlHonouring => {
            if base_url.is_some_and(is_strict_loopback_url) {
                Ok(())
            } else {
                Err(format!(
                    "cloud escalation blocked by policy (cloud_escalation=never): provider '{}' (runtime '{}') requires a strict loopback endpoint, got '{}'",
                    provider_name,
                    runtime_provider,
                    base_url.unwrap_or("<default cloud endpoint>")
                ))
            }
        }
    }
}

/// Provider returned when `cloud_escalation = never` blocks a cloud endpoint.
/// Fails both non-streaming and streaming calls with `AgentError::Config` without
/// constructing any HTTP client, resolving credentials, or performing network I/O.
pub struct CloudEscalationBlockedProvider {
    pub model: String,
    pub reason: String,
}

#[async_trait::async_trait]
impl LlmProvider for CloudEscalationBlockedProvider {
    async fn chat_completion(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Err(AgentError::Config(format!(
            "Cloud escalation blocked for model '{}': {}",
            self.model, self.reason
        )))
    }

    fn chat_completion_stream(
        &self,
        _messages: &[hermes_core::Message],
        _tools: &[hermes_core::ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
        let msg = format!(
            "Cloud escalation blocked for model '{}': {}",
            self.model, self.reason
        );
        futures::stream::once(async move { Err(AgentError::Config(msg)) }).boxed()
    }
}
