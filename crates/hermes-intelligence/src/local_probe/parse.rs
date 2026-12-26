//! URL safety checks and payload parsers for local inference server probing.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use reqwest::Url;
use serde_json::Value;

use crate::model_metadata::is_local_endpoint;

use super::{LocalProbeError, LocalProbeErrorKind};

/// Lowest plausible context window accepted from a local server.
const MIN_PROBED_CONTEXT_LENGTH: u64 = 1_024;

/// Highest plausible context window accepted from a local server.
const MAX_PROBED_CONTEXT_LENGTH: u64 = 10_000_000;

/// AWS IPv6 EC2 instance metadata address (`fd00:ec2::254`).
const AWS_METADATA_IPV6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Alibaba Cloud IPv4 instance metadata address (`100.100.100.200`).
const ALIBABA_METADATA_IPV4: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 200);

/// Validate that `base_url` is an `http`/`https` local endpoint without embedded
/// credentials or cloud-metadata / link-local hosts.
pub fn validate_local_probe_url(base_url: &str) -> Result<Url, LocalProbeError> {
    let trimmed = base_url.trim();
    let parsed = Url::parse(trimmed).map_err(|err| LocalProbeError {
        kind: LocalProbeErrorKind::NotLocal,
        url: redact_raw_url(trimmed),
        message: format!("invalid URL: {err}"),
    })?;
    let safe_url = redact_url_for_error(&parsed);
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(LocalProbeError {
            kind: LocalProbeErrorKind::NotLocal,
            url: safe_url,
            message: format!("unsupported scheme '{}'", parsed.scheme()),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(LocalProbeError {
            kind: LocalProbeErrorKind::NotLocal,
            url: safe_url,
            message: "embedded URL credentials are not permitted".to_string(),
        });
    }
    if !is_permitted_local_host(&parsed, trimmed) {
        return Err(LocalProbeError {
            kind: LocalProbeErrorKind::NotLocal,
            url: safe_url,
            message: "endpoint is not a permitted local address".to_string(),
        });
    }
    Ok(parsed)
}

/// Strip a trailing `/` and optional `/v1` segment to reach server-root endpoints
/// such as `/props` and `/api/show`.
#[must_use]
pub fn server_root_url(base: &Url) -> String {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    let trimmed = url.as_str().trim_end_matches('/');
    trimmed
        .strip_suffix("/v1")
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

/// Build the OpenAI-compatible `/v1/models` URL from a local provider base URL.
#[must_use]
pub fn openai_models_url(base: &Url) -> String {
    let mut url = base.clone();
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/');
    let trimmed = url.as_str().trim_end_matches('/');
    if path.is_empty() {
        format!("{trimmed}/v1/models")
    } else {
        format!("{trimmed}/models")
    }
}

/// Parse `llama.cpp` `/props` JSON for effective `n_ctx` and optional loaded model name.
///
/// Newer `llama.cpp` builds expose `n_ctx` at the top level; older builds nest it
/// under `default_generation_settings.n_ctx`.
#[must_use]
pub fn parse_llama_cpp_props(body: &str) -> Option<(u64, Option<String>)> {
    let value: Value = serde_json::from_str(body).ok()?;
    let n_ctx = value
        .get("n_ctx")
        .and_then(Value::as_u64)
        .filter(|&n| is_plausible_context_length(n))
        .or_else(|| {
            value
                .pointer("/default_generation_settings/n_ctx")
                .and_then(Value::as_u64)
                .filter(|&n| is_plausible_context_length(n))
        })?;
    let model_id = ["model_alias", "model_path"]
        .into_iter()
        .find_map(|key| non_empty_str(value.get(key)));
    Some((n_ctx, model_id))
}

/// Parse OpenAI-compatible `/v1/models` JSON for a matching model's context length.
#[must_use]
pub fn parse_openai_models_context(
    body: &str,
    requested_model: &str,
) -> Option<(u64, Option<String>)> {
    let value: Value = serde_json::from_str(body).ok()?;
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(Value::as_array)?;
    let entry = select_model_entry(entries, requested_model)?;
    let context_length = extract_model_context_length(entry)?;
    let model_id = non_empty_str(entry.get("id"));
    Some((context_length, model_id))
}

/// Parse Ollama `/api/show` JSON for the loaded model's context length.
///
/// Prefers an explicit `num_ctx` line in `parameters` over the trained
/// `model_info["*.context_length"]` ceiling.
#[must_use]
pub fn parse_ollama_show_context(body: &str) -> Option<u64> {
    let value: Value = serde_json::from_str(body).ok()?;
    if let Some(params) = value.get("parameters").and_then(Value::as_str) {
        if let Some(num_ctx) = parse_ollama_num_ctx_parameter(params) {
            return Some(num_ctx);
        }
    }
    let model_info = value.get("model_info").and_then(Value::as_object)?;
    model_info
        .iter()
        .filter(|(key, _)| key.ends_with(".context_length"))
        .filter_map(|(_, val)| val.as_u64())
        .find(|&n| is_plausible_context_length(n))
}

/// Check whether a reported context length sits within plausible bounds.
#[must_use]
pub const fn is_plausible_context_length(tokens: u64) -> bool {
    tokens >= MIN_PROBED_CONTEXT_LENGTH && tokens <= MAX_PROBED_CONTEXT_LENGTH
}

/// Return `true` when `provider` names a known local inference server backend
/// (`ollama`, `llama-cpp`, `vllm`, `mlx`, `sglang`, `tgi`, `lmstudio`, etc.).
#[must_use]
pub fn is_local_inference_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "ollama"
            | "ollama-local"
            | "llama-cpp"
            | "llama.cpp"
            | "llamacpp"
            | "vllm"
            | "mlx"
            | "sglang"
            | "tgi"
            | "lmstudio"
            | "lm-studio"
            | "lmdeploy"
            | "localai"
            | "local-ai"
            | "koboldcpp"
            | "tabbyapi"
    )
}

pub(super) fn strip_provider_prefix(model: &str) -> &str {
    let trimmed = model.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        let rest = rest.trim();
        let lower = prefix.trim().to_ascii_lowercase();
        if (is_local_inference_provider(&lower)
            || matches!(lower.as_str(), "openai" | "openai-compatible" | "custom"))
            && !rest.is_empty()
        {
            return rest;
        }
    }
    trimmed
}

fn redact_url_for_error(url: &Url) -> String {
    let mut clean = url.clone();
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    clean.to_string()
}

fn redact_raw_url(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return raw.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(authority_end);
    match authority.rsplit_once('@') {
        Some((_, host_port)) => format!("{scheme}://{host_port}{suffix}"),
        None => raw.to_string(),
    }
}

/// Return `true` when `ip` is a permitted local or private address (loopback,
/// RFC 1918, IPv6 ULA or non-metadata CGNAT), excluding link-local,
/// unspecified and cloud metadata addresses (including IPv4-mapped IPv6).
#[must_use]
pub fn is_permitted_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_permitted_local_ipv4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => is_permitted_local_ipv4(mapped),
            None => v6.is_loopback() || (v6.is_unique_local() && v6 != AWS_METADATA_IPV6),
        },
    }
}

fn is_permitted_local_ipv4(v4: Ipv4Addr) -> bool {
    v4.is_loopback() || v4.is_private() || (is_cgnat_ipv4(v4) && v4 != ALIBABA_METADATA_IPV4)
}

fn is_cgnat_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    octets[0] == 100 && (64..=127).contains(&octets[1])
}

fn is_permitted_local_host(url: &Url, raw_trimmed: &str) -> bool {
    url.host_str().is_some_and(|host| {
        let clean = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        match clean.parse::<IpAddr>() {
            Ok(ip) => is_permitted_local_ip(ip),
            Err(_) => is_local_endpoint(raw_trimmed),
        }
    })
}

fn select_model_entry<'a>(entries: &'a [Value], requested_model: &str) -> Option<&'a Value> {
    let full = requested_model.trim();
    let bare = strip_provider_prefix(full);
    if !full.is_empty() {
        if let Some(found) = entries.iter().find(|entry| {
            non_empty_str(entry.get("id"))
                .is_some_and(|id| id.eq_ignore_ascii_case(full) || id.eq_ignore_ascii_case(bare))
        }) {
            return Some(found);
        }
    }
    (entries.len() == 1).then(|| &entries[0])
}

fn extract_model_context_length(entry: &Value) -> Option<u64> {
    for key in [
        "context_length",
        "max_model_len",
        "max_context_length",
        "loaded_context_length",
        "n_ctx",
    ] {
        if let Some(n) = entry
            .get(key)
            .and_then(Value::as_u64)
            .filter(|&n| is_plausible_context_length(n))
        {
            return Some(n);
        }
    }
    entry
        .pointer("/meta/n_ctx_train")
        .and_then(Value::as_u64)
        .filter(|&n| is_plausible_context_length(n))
}

fn parse_ollama_num_ctx_parameter(parameters: &str) -> Option<u64> {
    for line in parameters.lines() {
        let mut parts = line.split_whitespace();
        if let (Some(key), Some(raw_val)) = (parts.next(), parts.next()) {
            if key == "num_ctx" {
                if let Ok(n) = raw_val.parse::<u64>() {
                    if is_plausible_context_length(n) {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

fn non_empty_str(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}
