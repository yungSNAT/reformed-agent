// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_config::GatewayConfig;
use serde_json::Value;

use crate::providers::canonical_provider_id;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
use super::catalog_cache::{
    clear_provider_catalog_cache, ensure_provenance_key, load_provider_catalog_cache,
    parse_hex_key, persist_catalog_cache_record, persist_provider_catalog_cache,
    provider_catalog_cache_path, provider_catalog_signature_path, sign_cache_payload,
    write_by_rename, ProviderCatalogCacheRecord, PROVIDER_CATALOG_CACHE_VERSION,
};
use super::live_catalog_filter::{catalog_model_ids, is_catalogue_plugin_provider};
use super::provider_meta::{
    direct_catalog_meta, first_nonempty_env, local_server_meta,
    HUGGINGFACE_ROUTER_DEFAULT_BASE_URL, NOUS_DEFAULT_INFERENCE_BASE_URL,
};
use super::{configured_llm_provider, curated_provider_slugs};
#[cfg(test)]
use super::{provider_model_ids_for_config_with_probe, provider_model_ids_with_client};
#[cfg(test)]
use hermes_config::LlmProviderConfig;
#[cfg(test)]
use hermes_intelligence::models_dev::ModelsDevClient;

pub(super) fn is_local_openai_compatible_provider(provider: &str) -> bool {
    local_server_meta(provider).is_some()
}

#[cfg(test)]
fn local_provider_default_base_url(provider: &str) -> Option<&'static str> {
    local_server_meta(provider).map(|meta| meta.default_base_url)
}

fn local_provider_base_url_env_var(provider: &str) -> Option<&'static str> {
    local_server_meta(provider).map(|meta| meta.base_url_env)
}

pub(super) fn local_provider_api_key(provider: &str) -> Option<String> {
    local_server_meta(provider).and_then(|meta| first_nonempty_env(meta.api_key_envs))
}

// Choose the first non-empty override before decoding it. An invalid value
// must not send a request to a fallback host.
fn catalog_base_override(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

pub(super) fn local_provider_resolved_base_url(provider: &str) -> Option<String> {
    let meta = local_server_meta(provider)?;
    match catalog_base_override(meta.base_url_env) {
        Some(value) => value.into_string().ok(),
        None => Some(meta.default_base_url.to_owned()),
    }
}

fn parse_boolish_env(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
}

pub(super) fn huggingface_live_catalog_disabled() -> bool {
    parse_boolish_env("HERMES_HF_CATALOG_DISABLE_LIVE")
}

pub(super) fn huggingface_catalog_limit() -> usize {
    std::env::var("HERMES_HF_CATALOG_LIMIT")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|v| v.clamp(10, 500))
        .unwrap_or(120)
}

pub(super) fn resolve_huggingface_catalog_endpoint_and_token() -> Option<(String, Option<String>)> {
    let base_url = catalog_base_override("HF_BASE_URL")
        .or_else(|| catalog_base_override("HUGGINGFACE_BASE_URL"))
        .unwrap_or_else(|| HUGGINGFACE_ROUTER_DEFAULT_BASE_URL.into())
        .into_string()
        .ok()?;
    let token = first_nonempty_env(&["HF_TOKEN", "HUGGINGFACE_API_KEY"]);
    Some((base_url, token))
}

fn is_safe_remote_catalog_base_url(url: &str) -> bool {
    crate::auth_http::validate_http_url(url, false).is_ok_and(|parsed| parsed.is_https())
        && hermes_tools::tools::url_safety::is_safe_url(url)
}

/// A custom provider's base URL when it names this machine, in any spelling.
fn custom_loopback_endpoint(
    catalog_provider: &str,
    base_url: &str,
) -> Option<crate::auth_http::ValidatedHttpEndpoint> {
    let is_remote_builtin = curated_provider_slugs()
        .iter()
        .any(|slug| slug.eq_ignore_ascii_case(catalog_provider));
    crate::auth_http::validate_local_override_url(base_url)
        .ok()
        .filter(|base| !is_remote_builtin && base.is_loopback())
}

pub(super) fn is_safe_configured_catalog_base_url(catalog_provider: &str, base_url: &str) -> bool {
    if is_safe_remote_catalog_base_url(base_url) {
        return true;
    }
    if is_local_openai_compatible_provider(catalog_provider) {
        return crate::auth_http::validate_local_catalog_url(base_url).is_ok();
    }
    custom_loopback_endpoint(catalog_provider, base_url).is_some()
}

pub(super) fn openai_compatible_catalog_credentials(provider: &str) -> Option<(String, String)> {
    let meta = direct_catalog_meta(provider)?;
    let token = first_nonempty_env(meta.api_key_envs)?;
    let base_url = match meta.base_url_env.and_then(catalog_base_override) {
        Some(value) => {
            let override_url = value.into_string().ok()?;
            if !is_safe_remote_catalog_base_url(&override_url) {
                return None;
            }
            override_url
        }
        None => meta.default_base_url.to_string(),
    };
    Some((base_url, token))
}

const LIVE_CATALOG_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// TrustedRouter's listing carries prices and parameters for every route, and
/// its text models alone come close to the usual limit.
const TRUSTEDROUTER_CATALOG_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const LIVE_CATALOG_USER_AGENT: &str = concat!("hermes-agent/", env!("CARGO_PKG_VERSION"));

fn live_catalog_http_policy() -> crate::auth_http::AuthHttpPolicy {
    crate::auth_http::AuthHttpPolicy::new(
        std::time::Duration::from_secs(3),
        std::time::Duration::from_secs(8),
        LIVE_CATALOG_MAX_BODY_BYTES,
        LIVE_CATALOG_USER_AGENT,
    )
}

fn live_catalog_http_policy_for(provider: &str) -> crate::auth_http::AuthHttpPolicy {
    let mut policy = live_catalog_http_policy();
    if provider == "trustedrouter" {
        policy.max_response_bytes = TRUSTEDROUTER_CATALOG_MAX_BODY_BYTES;
    }
    policy
}

fn validated_catalog_endpoint(
    base_url: &str,
    query: &[(&str, &str)],
) -> Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError> {
    let base = crate::auth_http::validate_http_url(base_url, false)?;
    crate::auth_http::join_endpoint_path(&base, "/models", query)
}

fn openai_compatible_models_endpoint(
    provider: &str,
    base_url: &str,
) -> Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError> {
    let query: &[(&str, &str)] = if is_catalogue_plugin_provider(provider)
        || provider == "aiapi-network"
    {
        &[]
    } else if provider == "trustedrouter" {
        &[("output_modalities", "text")]
    } else {
        &[("output_modalities", "all")]
    };
    if is_local_openai_compatible_provider(provider) && !is_safe_remote_catalog_base_url(base_url) {
        let base = crate::auth_http::validate_local_catalog_url(base_url)?;
        return crate::auth_http::join_endpoint_path(&base, "/models", query);
    }
    if let Some(base) = custom_loopback_endpoint(provider, base_url) {
        return crate::auth_http::join_endpoint_path(&base, "/models", query);
    }
    validated_catalog_endpoint(base_url, query)
}

/// The listing of the server a local provider's own variable names: any host,
/// over plain HTTP too, except cloud metadata and link-local addresses.
async fn local_override_models_endpoint(
    base_url: &str,
) -> Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError> {
    local_override_models_endpoint_with(base_url, |host, port| async move {
        tokio::net::lookup_host((host, port))
            .await
            .map(Iterator::collect)
    })
    .await
}

const BLOCKED_LOCAL_HOST_MSG: &str = "cloud metadata or link-local host, or its lookup timed out";

async fn resolve_pinned_local_addrs<F, Fut>(
    base_url: &str,
    base: &crate::auth_http::ValidatedHttpEndpoint,
    host: &str,
    lookup_host: F,
) -> Result<Vec<std::net::SocketAddr>, crate::auth_http::AuthHttpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<std::net::SocketAddr>>>,
{
    if host.parse::<std::net::IpAddr>().is_ok() || base.pinned_localhost_port().is_some() {
        if hermes_tools::tools::url_safety::is_always_blocked_url(base_url) {
            return Err(crate::auth_http::AuthHttpError::InvalidUrl(
                BLOCKED_LOCAL_HOST_MSG,
            ));
        }
        return Ok(Vec::new());
    }
    let lookup = lookup_host(host.to_string(), base.port_or_known_default());
    let addrs = match tokio::time::timeout(live_catalog_http_policy().connect_timeout, lookup).await
    {
        Ok(Ok(addrs)) if !addrs.is_empty() => addrs,
        _ => {
            return Err(crate::auth_http::AuthHttpError::InvalidUrl(
                BLOCKED_LOCAL_HOST_MSG,
            ))
        }
    };
    if addrs.iter().any(|addr| {
        hermes_tools::tools::url_safety::is_always_blocked_url(&format!("http://{addr}"))
    }) {
        return Err(crate::auth_http::AuthHttpError::InvalidUrl(
            BLOCKED_LOCAL_HOST_MSG,
        ));
    }
    Ok(addrs)
}

async fn local_override_models_endpoint_with<F, Fut>(
    base_url: &str,
    lookup_host: F,
) -> Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<std::net::SocketAddr>>>,
{
    let base = crate::auth_http::validate_local_override_url(base_url)?;
    let host = base.host_str().trim_matches(['[', ']']);
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata.internal"
    ) {
        return Err(crate::auth_http::AuthHttpError::InvalidUrl(
            BLOCKED_LOCAL_HOST_MSG,
        ));
    }
    let pinned = resolve_pinned_local_addrs(base_url, &base, host, lookup_host).await?;
    let endpoint =
        crate::auth_http::join_endpoint_path(&base, "/models", &[("output_modalities", "all")])?;
    Ok(endpoint.with_pinned_addrs(pinned))
}

/// Why live discovery refused a local provider's base URL. Names the setting
/// and never the URL, which may hold a password.
pub(crate) async fn local_base_url_refusal(
    provider: &str,
    config: &GatewayConfig,
) -> Option<String> {
    let catalog_provider = canonical_provider_id(provider);
    let variable = local_provider_base_url_env_var(&catalog_provider)?;
    let configured = configured_llm_provider(config, provider)
        .or_else(|| configured_llm_provider(config, &catalog_provider))
        .and_then(|(_, cfg)| cfg.base_url.as_deref())
        .filter(|url| !url.is_empty());
    let (setting, err) = match configured {
        Some(url) => (
            "base_url",
            openai_compatible_models_endpoint(&catalog_provider, url).err()?,
        ),
        None => {
            let url = local_provider_resolved_base_url(&catalog_provider)?;
            (variable, local_override_models_endpoint(&url).await.err()?)
        }
    };
    Some(format!("Live model discovery refused {setting}: {err}."))
}

#[cfg(test)]
pub(super) fn openai_compatible_models_url(provider: &str, base_url: &str) -> String {
    openai_compatible_models_endpoint(provider, base_url)
        .map(|ep| ep.as_str().to_string())
        .unwrap_or_default()
}

fn validated_bearer_token(api_key: Option<&str>) -> Result<Option<&str>, ()> {
    let Some(raw) = api_key else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(());
    }
    Ok(Some(trimmed))
}

pub(super) async fn fetch_openai_compatible_live_models(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Vec<String> {
    let endpoint = openai_compatible_models_endpoint(provider, base_url);
    fetch_validated_live_models(provider, endpoint, api_key).await
}

pub(super) async fn fetch_local_override_live_models(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Vec<String> {
    let endpoint = local_override_models_endpoint(base_url).await;
    fetch_validated_live_models(provider, endpoint, api_key).await
}

async fn fetch_validated_live_models(
    provider: &str,
    endpoint: Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError>,
    api_key: Option<&str>,
) -> Vec<String> {
    match endpoint {
        Ok(endpoint) => {
            let policy = live_catalog_http_policy_for(provider);
            fetch_model_catalog_ids_with_policy(provider, &endpoint, api_key, &policy).await
        }
        Err(err) => {
            tracing::warn!("Live model discovery refused the base URL for {provider}: {err}");
            Vec::new()
        }
    }
}

async fn fetch_model_catalog_ids_with_policy(
    provider: &str,
    endpoint: &crate::auth_http::ValidatedHttpEndpoint,
    api_key: Option<&str>,
    policy: &crate::auth_http::AuthHttpPolicy,
) -> Vec<String> {
    // Tests list every provider, so only a server on this machine may answer.
    #[cfg(test)]
    if !endpoint.is_loopback() {
        return Vec::new();
    }
    let Ok(bearer) = validated_bearer_token(api_key) else {
        return Vec::new();
    };
    let Ok(deadline) = crate::auth_http::compute_deadline(policy.total_timeout) else {
        return Vec::new();
    };
    let payload: Value =
        match crate::auth_http::send_bounded_json(endpoint, policy, deadline, |client, url| {
            let mut request = client.get(url);
            if provider == "together" {
                request = request.header(
                    "User-Agent",
                    hermes_agent::provider_profiles::TOGETHER_USER_AGENT,
                );
            }
            if let Some(key) = bearer {
                request = request.bearer_auth(key);
            }
            request
        })
        .await
        {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };
    catalog_model_ids(provider, &payload)
}

fn auth_state_nonempty(auth_state: Option<&Value>, key: &str) -> Option<String> {
    auth_state?
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(super) async fn resolve_nous_catalog_endpoint_and_token() -> Option<(String, String)> {
    if let Some(creds) = crate::auth::resolve_nous_runtime_credentials(
        false,
        true,
        crate::auth::NOUS_ACCESS_TOKEN_REFRESH_SKEW_SECONDS,
        crate::auth::DEFAULT_NOUS_AGENT_KEY_MIN_TTL_SECONDS,
    )
    .await
    .ok()
    .filter(|creds| !creds.api_key.trim().is_empty())
    {
        return Some((creds.base_url, creds.api_key));
    }
    let auth_state = crate::auth::read_provider_auth_state("nous").ok().flatten();
    let token = first_nonempty_env(&["NOUS_API_KEY"])
        .or_else(|| auth_state_nonempty(auth_state.as_ref(), "agent_key"))
        .or_else(|| auth_state_nonempty(auth_state.as_ref(), "access_token"))?;
    let base_url = std::env::var("NOUS_INFERENCE_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            auth_state
                .as_ref()?
                .get("inference_base_url")
                .and_then(Value::as_str)
                .and_then(hermes_core::nous_urls::trusted_nous_inference_url)
        })
        .unwrap_or_else(|| NOUS_DEFAULT_INFERENCE_BASE_URL.to_string());
    Some((base_url, token))
}

pub(super) async fn fetch_nous_live_models() -> Vec<String> {
    // Tests list every provider, so a developer's saved sign-in must stay unread.
    #[cfg(test)]
    if crate::account_home().is_none_or(|home| !home.starts_with(std::env::temp_dir())) {
        return Vec::new();
    }
    let Some((base_url, token)) = resolve_nous_catalog_endpoint_and_token().await else {
        return Vec::new();
    };
    let endpoint = validated_catalog_endpoint(&base_url, &[]);
    fetch_validated_live_models("nous", endpoint, Some(token.as_str())).await
}

#[cfg(test)]
#[path = "live_catalog_tests.rs"]
mod live_catalog_tests;

#[cfg(test)]
#[path = "live_catalog_config_tests.rs"]
mod live_catalog_config_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "live_catalog_coverage_gen.rs"]
mod coverage_gen_model_switch_live_catalog;

#[cfg(test)]
#[path = "live_catalog_hardening_tests.rs"]
mod live_catalog_hardening_tests;
