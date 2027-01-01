// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn is_local_openai_compatible_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "ollama-local"
            | "llama-cpp"
            | "vllm"
            | "mlx"
            | "apple-ane"
            | "sglang"
            | "tgi"
            | "lmstudio"
            | "lmdeploy"
            | "localai"
            | "koboldcpp"
            | "text-generation-webui"
            | "tabbyapi"
    )
}

fn local_provider_default_base_url(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama-local" => Some(OLLAMA_LOCAL_DEFAULT_BASE_URL),
        "llama-cpp" => Some(LLAMA_CPP_DEFAULT_BASE_URL),
        "vllm" => Some(VLLM_DEFAULT_BASE_URL),
        "mlx" => Some(MLX_DEFAULT_BASE_URL),
        "apple-ane" => Some(APPLE_ANE_DEFAULT_BASE_URL),
        "sglang" => Some(SGLANG_DEFAULT_BASE_URL),
        "tgi" => Some(TGI_DEFAULT_BASE_URL),
        "lmstudio" => Some(LMSTUDIO_DEFAULT_BASE_URL),
        "lmdeploy" => Some(LMDEPLOY_DEFAULT_BASE_URL),
        "localai" => Some(LOCALAI_DEFAULT_BASE_URL),
        "koboldcpp" => Some(KOBOLDCPP_DEFAULT_BASE_URL),
        "text-generation-webui" => Some(TEXT_GENERATION_WEBUI_DEFAULT_BASE_URL),
        "tabbyapi" => Some(TABBYAPI_DEFAULT_BASE_URL),
        _ => None,
    }
}

fn local_provider_base_url_env_var(provider: &str) -> Option<&'static str> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama-local" => Some("OLLAMA_BASE_URL"),
        "llama-cpp" => Some("LLAMA_CPP_BASE_URL"),
        "vllm" => Some("VLLM_BASE_URL"),
        "mlx" => Some("MLX_BASE_URL"),
        "apple-ane" => Some("APPLE_ANE_BASE_URL"),
        "sglang" => Some("SGLANG_BASE_URL"),
        "tgi" => Some("TGI_BASE_URL"),
        "lmstudio" => Some("LMSTUDIO_BASE_URL"),
        "lmdeploy" => Some("LMDEPLOY_BASE_URL"),
        "localai" => Some("LOCALAI_BASE_URL"),
        "koboldcpp" => Some("KOBOLDCPP_BASE_URL"),
        "text-generation-webui" => Some("TEXT_GENERATION_WEBUI_BASE_URL"),
        "tabbyapi" => Some("TABBYAPI_BASE_URL"),
        _ => None,
    }
}

fn local_provider_api_key(provider: &str) -> Option<String> {
    match provider.trim().to_ascii_lowercase().as_str() {
        "ollama-local" => std::env::var("OLLAMA_LOCAL_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("OLLAMA_API_KEY").ok())
            .filter(|v| !v.trim().is_empty()),
        "llama-cpp" => std::env::var("LLAMA_CPP_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "vllm" => std::env::var("VLLM_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "mlx" => std::env::var("MLX_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "apple-ane" => std::env::var("APPLE_ANE_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "sglang" => std::env::var("SGLANG_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "tgi" => std::env::var("TGI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "lmstudio" => std::env::var("LMSTUDIO_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "lmdeploy" => std::env::var("LMDEPLOY_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "localai" => std::env::var("LOCALAI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "koboldcpp" => std::env::var("KOBOLDCPP_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "text-generation-webui" => std::env::var("TEXT_GENERATION_WEBUI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        "tabbyapi" => std::env::var("TABBYAPI_API_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty()),
        _ => None,
    }
}

// Choose the first non-empty override before decoding it. An invalid value
// must not send a request to a fallback host.
fn catalog_base_override(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).filter(|value| !value.is_empty())
}

fn local_provider_resolved_base_url(provider: &str) -> Option<String> {
    match local_provider_base_url_env_var(provider).and_then(catalog_base_override) {
        Some(value) => value.into_string().ok(),
        None => local_provider_default_base_url(provider).map(str::to_owned),
    }
}

fn parse_boolish_env(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .is_some_and(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
}

fn huggingface_live_catalog_disabled() -> bool {
    parse_boolish_env("HERMES_HF_CATALOG_DISABLE_LIVE")
}

fn huggingface_catalog_limit() -> usize {
    std::env::var("HERMES_HF_CATALOG_LIMIT")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .map(|v| v.clamp(10, 500))
        .unwrap_or(120)
}

fn resolve_huggingface_catalog_endpoint_and_token() -> Option<(String, Option<String>)> {
    let base_url = catalog_base_override("HF_BASE_URL")
        .or_else(|| catalog_base_override("HUGGINGFACE_BASE_URL"))
        .unwrap_or_else(|| HUGGINGFACE_ROUTER_DEFAULT_BASE_URL.into())
        .into_string()
        .ok()?;
    let token = std::env::var("HF_TOKEN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("HUGGINGFACE_API_KEY").ok())
        .filter(|v| !v.trim().is_empty());
    Some((base_url, token))
}

/// A direct provider's catalogue endpoint: its base URL variable, default base
/// URL and API key variables. Upstream's CoreWeave profile declares no base URL
/// variable.
type CatalogEndpoint = (Option<&'static str>, &'static str, &'static [&'static str]);

fn openai_compatible_catalog_endpoint(provider: &str) -> Option<CatalogEndpoint> {
    let endpoint: CatalogEndpoint = match provider {
        "gmi" => (
            Some("GMI_BASE_URL"),
            "https://api.gmi-serving.com/v1",
            &["GMI_API_KEY"],
        ),
        "arcee" => (
            Some("ARCEE_BASE_URL"),
            "https://api.arcee.ai/api/v1",
            &["ARCEEAI_API_KEY", "ARCEE_API_KEY"],
        ),
        "deepinfra" => (
            Some("DEEPINFRA_BASE_URL"),
            "https://api.deepinfra.com/v1/openai",
            &["DEEPINFRA_API_KEY"],
        ),
        "upstage" => (
            Some("UPSTAGE_BASE_URL"),
            "https://api.upstage.ai/v1",
            &["UPSTAGE_API_KEY"],
        ),
        "coreweave" => (
            None,
            "https://api.inference.wandb.ai/v1",
            &["COREWEAVE_API_KEY"],
        ),
        "together" => (
            Some("TOGETHER_BASE_URL"),
            "https://api.together.ai/v1",
            &["TOGETHER_API_KEY"],
        ),
        "reka" => (
            Some("REKA_BASE_URL"),
            "https://api.reka.ai/v1",
            &["REKA_API_KEY"],
        ),
        "bf16" => (
            Some("BF16_BASE_URL"),
            "https://api.bf16.ai/v1",
            &["BF16_API_KEY"],
        ),
        "trustedrouter" => (
            Some("TRUSTEDROUTER_BASE_URL"),
            hermes_agent::provider_profiles::TRUSTEDROUTER_BASE_URL,
            &["TRUSTEDROUTER_API_KEY"],
        ),
        "xiaomi" => (
            Some("XIAOMI_BASE_URL"),
            "https://api.xiaomimimo.com/v1",
            &["XIAOMI_API_KEY"],
        ),
        "tencent-tokenhub" => (
            Some("TOKENHUB_BASE_URL"),
            "https://tokenhub.tencentmaas.com/v1",
            &["TOKENHUB_API_KEY"],
        ),
        _ => return None,
    };
    Some(endpoint)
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

fn is_safe_configured_catalog_base_url(catalog_provider: &str, base_url: &str) -> bool {
    if is_safe_remote_catalog_base_url(base_url) {
        return true;
    }
    if is_local_openai_compatible_provider(catalog_provider) {
        return crate::auth_http::validate_local_catalog_url(base_url).is_ok();
    }
    custom_loopback_endpoint(catalog_provider, base_url).is_some()
}

fn openai_compatible_catalog_credentials(provider: &str) -> Option<(String, String)> {
    let (base_env, default_base, key_envs) = openai_compatible_catalog_endpoint(provider)?;
    let token = key_envs.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })?;
    let base_url = match base_env.and_then(catalog_base_override) {
        Some(value) => {
            let override_url = value.into_string().ok()?;
            if !is_safe_remote_catalog_base_url(&override_url) {
                return None;
            }
            override_url
        }
        None => default_base.to_string(),
    };
    Some((base_url, token))
}

/// Providers ported from upstream catalogue plugins. Their listings send no
/// query, keep model ids exactly as listed, and Together's carries its
/// plugin's User-Agent.
fn is_catalogue_plugin_provider(provider: &str) -> bool {
    matches!(provider, "coreweave" | "together" | "reka" | "bf16")
}

const LIVE_CATALOG_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// TrustedRouter's listing carries prices and parameters for every route, and
/// its text models alone come close to the usual limit.
const TRUSTEDROUTER_CATALOG_MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const LIVE_CATALOG_USER_AGENT: &str = concat!("hermes-agent/", env!("CARGO_PKG_VERSION"));
const LIVE_CATALOG_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const LIVE_CATALOG_LOOPBACK_CONNECT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(250);
const LIVE_CATALOG_TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

fn live_catalog_http_policy() -> crate::auth_http::AuthHttpPolicy {
    crate::auth_http::AuthHttpPolicy::new(
        LIVE_CATALOG_CONNECT_TIMEOUT,
        LIVE_CATALOG_TOTAL_TIMEOUT,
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

fn is_strict_loopback_endpoint(endpoint: &crate::auth_http::ValidatedHttpEndpoint) -> bool {
    let host = endpoint.host_str();
    endpoint.is_loopback()
        && (matches!(host, "127.0.0.1" | "[::1]")
            || host.eq_ignore_ascii_case("localhost")
            || host.eq_ignore_ascii_case("localhost."))
}

fn live_catalog_http_policy_for_endpoint(
    provider: &str,
    endpoint: &crate::auth_http::ValidatedHttpEndpoint,
) -> crate::auth_http::AuthHttpPolicy {
    let mut policy = live_catalog_http_policy_for(provider);
    if is_strict_loopback_endpoint(endpoint) {
        policy.connect_timeout = LIVE_CATALOG_LOOPBACK_CONNECT_TIMEOUT;
    }
    policy
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CatalogProbeKey {
    url: String,
    bearer: Option<String>,
    profile: &'static str,
}

fn catalog_probe_profile(provider: &str) -> &'static str {
    match provider {
        "together" => "together",
        "reka" => "reka",
        "trustedrouter" => "trustedrouter",
        "coreweave" | "bf16" => "exact",
        _ => "default",
    }
}

#[derive(Default)]
struct CatalogProbeCache {
    probes: Mutex<HashMap<CatalogProbeKey, Arc<tokio::sync::OnceCell<Vec<String>>>>>,
}

impl CatalogProbeCache {
    fn probe_cell(&self, key: CatalogProbeKey) -> Arc<tokio::sync::OnceCell<Vec<String>>> {
        let mut guard = self.probes.lock_or_recover();
        Arc::clone(
            guard
                .entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new())),
        )
    }

    async fn fetch_validated(
        &self,
        provider: &str,
        endpoint: Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError>,
        api_key: Option<&str>,
    ) -> Vec<String> {
        let Some((endpoint, bearer)) = prepare_live_catalog_request(provider, endpoint, api_key)
        else {
            return Vec::new();
        };
        let key = CatalogProbeKey {
            url: endpoint.as_str().to_string(),
            bearer: bearer.map(str::to_string),
            profile: catalog_probe_profile(provider),
        };
        let cell = self.probe_cell(key);
        cell.get_or_init(|| async {
            let policy = live_catalog_http_policy_for_endpoint(provider, &endpoint);
            fetch_model_catalog_ids_with_policy(provider, &endpoint, bearer, &policy).await
        })
        .await
        .clone()
    }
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
    let query: &[(&str, &str)] = if is_catalogue_plugin_provider(provider) {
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

async fn local_override_models_endpoint_with<F, Fut>(
    base_url: &str,
    lookup_host: F,
) -> Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<std::net::SocketAddr>>>,
{
    const BLOCKED_MSG: &str = "cloud metadata or link-local host, or its lookup timed out";
    let base = crate::auth_http::validate_local_override_url(base_url)?;
    let host = base.host_str().trim_matches(['[', ']']);
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "metadata.google.internal" | "metadata.goog" | "metadata.internal"
    ) {
        return Err(crate::auth_http::AuthHttpError::InvalidUrl(BLOCKED_MSG));
    }
    let pinned =
        if host.parse::<std::net::IpAddr>().is_ok() || base.pinned_localhost_port().is_some() {
            if hermes_tools::tools::url_safety::is_always_blocked_url(base_url) {
                return Err(crate::auth_http::AuthHttpError::InvalidUrl(BLOCKED_MSG));
            }
            Vec::new()
        } else {
            let port = base.port_or_known_default();
            let lookup = lookup_host(host.to_string(), port);
            let addrs =
                match tokio::time::timeout(live_catalog_http_policy().connect_timeout, lookup).await
                {
                    Ok(Ok(addrs)) => addrs,
                    _ => return Err(crate::auth_http::AuthHttpError::InvalidUrl(BLOCKED_MSG)),
                };
            if addrs.is_empty()
                || addrs.iter().any(|addr| {
                    hermes_tools::tools::url_safety::is_always_blocked_url(&format!(
                        "http://{addr}"
                    ))
                })
            {
                return Err(crate::auth_http::AuthHttpError::InvalidUrl(BLOCKED_MSG));
            }
            addrs
        };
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
fn openai_compatible_models_url(provider: &str, base_url: &str) -> String {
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

#[cfg(test)]
async fn fetch_openai_compatible_live_models(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Vec<String> {
    let endpoint = openai_compatible_models_endpoint(provider, base_url);
    fetch_validated_live_models(provider, endpoint, api_key).await
}

#[cfg(test)]
async fn fetch_local_override_live_models(
    provider: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> Vec<String> {
    let endpoint = local_override_models_endpoint(base_url).await;
    fetch_validated_live_models(provider, endpoint, api_key).await
}

fn prepare_live_catalog_request<'a>(
    provider: &str,
    endpoint: Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError>,
    api_key: Option<&'a str>,
) -> Option<(crate::auth_http::ValidatedHttpEndpoint, Option<&'a str>)> {
    let endpoint = match endpoint {
        Ok(endpoint) => endpoint,
        Err(err) => {
            tracing::warn!("Live model discovery refused the base URL for {provider}: {err}");
            return None;
        }
    };
    let bearer = validated_bearer_token(api_key).ok()?;
    Some((endpoint, bearer))
}

#[cfg(test)]
async fn fetch_validated_live_models(
    provider: &str,
    endpoint: Result<crate::auth_http::ValidatedHttpEndpoint, crate::auth_http::AuthHttpError>,
    api_key: Option<&str>,
) -> Vec<String> {
    let Some((endpoint, bearer)) = prepare_live_catalog_request(provider, endpoint, api_key) else {
        return Vec::new();
    };
    let policy = live_catalog_http_policy_for_endpoint(provider, &endpoint);
    fetch_model_catalog_ids_with_policy(provider, &endpoint, bearer, &policy).await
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

/// The model ids a `/models` payload (`{"data": [...]}` or a bare array) offers
/// `provider`'s picker, without repeats. Together keeps only chat models (a row
/// without a `type` counts as chat), Reka only models that can run an agent turn,
/// with its preferred models first, and TrustedRouter leaves out models that
/// declare no tool support and also puts its bundled models first. The catalogue
/// plugin providers keep ids exactly as listed; other providers' ids are trimmed
/// and de-duplicated ignoring case. A Reka listing also records each model's
/// declared reasoning levels for its requests.
fn catalog_model_ids(provider: &str, payload: &Value) -> Vec<String> {
    let rows = match payload {
        Value::Array(rows) => rows.as_slice(),
        _ => payload
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    };
    let exact = is_catalogue_plugin_provider(provider);
    let keep = |row: &&Value| match provider {
        "together" => match row.get("type") {
            None | Some(Value::Null) => true,
            Some(kind) => matches!(kind.as_str(), Some("chat" | "")),
        },
        "reka" => reka_agent_capable(row),
        "trustedrouter" => !declares_no_tool_support(row),
        _ => true,
    };
    let mut models: Vec<String> = rows
        .iter()
        .filter(keep)
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .map(|id| if exact { id } else { id.trim() })
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
        .collect();
    if provider == "reka" {
        // Requests read each model's declared reasoning levels; reversed, so
        // a repeated id keeps its first row's levels, as upstream.
        for row in rows.iter().rev().filter(|row| reka_agent_capable(row)) {
            if let (Some(id), Some(levels)) = (
                row.get("id").and_then(Value::as_str),
                row.get("reasoning_efforts").and_then(Value::as_array),
            ) {
                let levels: Vec<&str> = levels.iter().filter_map(Value::as_str).collect();
                hermes_agent::provider_profiles::record_reka_reasoning_levels(id, &levels);
            }
        }
    }
    if matches!(provider, "reka" | "trustedrouter") {
        // The bundled models lead in their own order (for Reka, upstream's
        // picker order); a stable sort keeps the listing's order for the rest.
        let preferred = provider_curated_models(provider);
        models.sort_by_key(|id| {
            preferred
                .iter()
                .position(|model| *model == id.as_str())
                .unwrap_or(preferred.len())
        });
    }
    let mut seen = HashSet::new();
    models.retain(|model| {
        seen.insert(if exact {
            model.clone()
        } else {
            model.to_ascii_lowercase()
        })
    });
    models
}

/// Whether a row lists its request parameters and `tools` is not one of them. An
/// agent turn always sends tools, so such a model could not run one.
fn declares_no_tool_support(row: &Value) -> bool {
    row.get("supported_parameters")
        .and_then(Value::as_array)
        .is_some_and(|parameters| !parameters.iter().any(|name| name == "tools"))
}

/// Upstream Reka plugin's `agent_capable`: an exact, well-formed id, not marked
/// unready, text output when outputs are listed, a whole-number context of at
/// least 64,000 tokens and declared tool support. A field the row leaves out
/// counts as undeclared, never as support.
fn reka_agent_capable(row: &Value) -> bool {
    const MINIMUM_CONTEXT: u64 = 64_000;
    let strings = |field: &str| -> Vec<&str> {
        row.get(field)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let well_formed_id = row.get("id").and_then(Value::as_str).is_some_and(|id| {
        (1..=128).contains(&id.chars().count())
            && id
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
    });
    let outputs = strings("output_modalities");
    well_formed_id
        && row.get("is_ready") != Some(&Value::Bool(false))
        && (outputs.is_empty() || outputs.contains(&"text"))
        && row
            .get("context_length")
            .and_then(Value::as_u64)
            .is_some_and(|context| context >= MINIMUM_CONTEXT)
        && strings("supported_features").contains(&"tools")
}

async fn resolve_nous_catalog_endpoint_and_token() -> Option<(String, String)> {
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
    let token = std::env::var("NOUS_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            auth_state.as_ref().and_then(|state| {
                state
                    .get("agent_key")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        })
        .or_else(|| {
            auth_state.as_ref().and_then(|state| {
                state
                    .get("access_token")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
        })?;

    let base_url = std::env::var("NOUS_INFERENCE_BASE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            auth_state.as_ref().and_then(|state| {
                state
                    .get("inference_base_url")
                    .and_then(Value::as_str)
                    .and_then(hermes_core::nous_urls::trusted_nous_inference_url)
            })
        })
        .unwrap_or_else(|| NOUS_DEFAULT_INFERENCE_BASE_URL.to_string());
    Some((base_url, token))
}

async fn fetch_nous_live_models_in(probes: &CatalogProbeCache) -> Vec<String> {
    // Tests list every provider, so a developer's saved sign-in must stay unread.
    #[cfg(test)]
    if crate::account_home().is_none_or(|home| !home.starts_with(std::env::temp_dir())) {
        return Vec::new();
    }
    let Some((base_url, token)) = resolve_nous_catalog_endpoint_and_token().await else {
        return Vec::new();
    };
    let endpoint = validated_catalog_endpoint(&base_url, &[]);
    probes
        .fetch_validated("nous", endpoint, Some(token.as_str()))
        .await
}

#[cfg(test)]
async fn fetch_nous_live_models() -> Vec<String> {
    let probes = CatalogProbeCache::default();
    fetch_nous_live_models_in(&probes).await
}

#[cfg(test)]
#[path = "live_catalog_tests.rs"]
mod live_catalog_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "live_catalog_coverage_gen.rs"]
mod coverage_gen_model_switch_live_catalog;

#[cfg(test)]
#[path = "live_catalog_hardening_tests.rs"]
mod live_catalog_hardening_tests;
