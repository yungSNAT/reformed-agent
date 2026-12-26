//! Local inference server context-window probing (`llama.cpp`, OpenAI-compatible
//! local servers and Ollama).
//!
//! Uses a dedicated short-timeout HTTP client with redirects disabled so local
//! context discovery never blocks long completions or follows off-host redirects.

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, Instant};

use hermes_core::sync::RwLockExt;
use reqwest::redirect::Policy;
use reqwest::{Client, Response, Url};
use serde_json::Value;

use crate::model_metadata::{get_model_context_length, is_local_endpoint};

/// Default timeout for each local server metadata request.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum response payload read from a local probe endpoint (1 MiB).
const MAX_PROBE_BODY_BYTES: usize = 1_048_576;

/// Lowest plausible context window accepted from a local server.
const MIN_PROBED_CONTEXT_LENGTH: u64 = 1_024;

/// Highest plausible context window accepted from a local server.
const MAX_PROBED_CONTEXT_LENGTH: u64 = 10_000_000;

/// Process-local cache lifetime for probed local server context windows.
const PROBE_CACHE_TTL: Duration = Duration::from_secs(60);

/// AWS IPv6 EC2 instance metadata address (`fd00:ec2::254`).
const AWS_METADATA_IPV6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Alibaba Cloud IPv4 instance metadata address (`100.100.100.200`).
const ALIBABA_METADATA_IPV4: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 200);

/// Endpoint kind that reported a local model's context length.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalProbeSource {
    /// `GET /props` (`llama.cpp` / `llamafile`).
    LlamaCppProps,
    /// `GET /v1/models` (OpenAI-compatible servers such as vLLM, LM Studio, MLX, SGLang).
    OpenAiModels,
    /// `POST /api/show` (Ollama).
    OllamaShow,
}

impl LocalProbeSource {
    /// Human-readable label for diagnostics and capability reports.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LlamaCppProps => "llama.cpp /props",
            Self::OpenAiModels => "OpenAI /v1/models",
            Self::OllamaShow => "Ollama /api/show",
        }
    }
}

/// Classification of a failed local context probe.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalProbeErrorKind {
    /// Endpoint is not a permitted local or private address (or carries credentials).
    NotLocal,
    /// Probe request timed out.
    Timeout,
    /// Server could not be reached or refused the connection.
    Unreachable,
    /// Server returned a non-2xx HTTP status (including redirects).
    HttpStatus,
    /// Response body was oversized or could not be decoded as UTF-8/JSON.
    Decode,
    /// Server responded, but none of the supported endpoints reported a context length.
    NoContextLength,
}

/// Result of a successful local context-window probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalModelProbe {
    /// Effective context window in tokens reported by the local server.
    pub context_length: u64,
    /// Loaded model identifier or alias reported by the server, if any.
    pub model_id: Option<String>,
    /// Which server endpoint supplied the context length.
    pub source: LocalProbeSource,
}

/// Structured error returned when local context probing fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalProbeError {
    /// Failure category for caller hints and diagnostics.
    pub kind: LocalProbeErrorKind,
    /// Endpoint URL associated with the failure.
    pub url: String,
    /// Concise error description.
    pub message: String,
}

impl fmt::Display for LocalProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}): {}", self.url, self.kind.as_str(), self.message)
    }
}

impl std::error::Error for LocalProbeError {}

impl LocalProbeErrorKind {
    /// Short snake_case label for logs and error formatting.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotLocal => "not_local",
            Self::Timeout => "timeout",
            Self::Unreachable => "unreachable",
            Self::HttpStatus => "http_status",
            Self::Decode => "decode",
            Self::NoContextLength => "no_context_length",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CachedProbeEntry {
    context_length: Option<u64>,
    expires_at: Instant,
}

static PROBE_CACHE: LazyLock<RwLock<HashMap<(String, String), CachedProbeEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Short-timeout HTTP prober for local inference servers.
#[derive(Debug, Clone)]
pub struct LocalContextProber {
    http: Client,
}

impl Default for LocalContextProber {
    fn default() -> Self {
        Self::new(DEFAULT_PROBE_TIMEOUT)
    }
}

impl LocalContextProber {
    /// Build a prober with an explicit per-request timeout, redirects disabled and no proxy.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        let http = Client::builder()
            .timeout(timeout)
            .redirect(Policy::none())
            .no_proxy()
            .build()
            .expect("local probe HTTP client builds");
        Self { http }
    }

    /// Query a local inference server for the active model's context length.
    ///
    /// Probes `llama.cpp` `/props`, then OpenAI `/v1/models`, then Ollama `/api/show`.
    /// Stops immediately on transport errors (`Timeout` / `Unreachable`) so a dead port
    /// does not incur repeated timeouts.
    pub async fn probe(
        &self,
        base_url: &str,
        model: &str,
        api_key: Option<&str>,
    ) -> Result<LocalModelProbe, LocalProbeError> {
        let parsed = validate_local_probe_url(base_url)?;
        let root = server_root_url(&parsed);
        let auth = normalize_api_key(api_key);
        let mut last_err = None;

        if let Some(found) = self.try_llama_cpp_props(&root, auth, &mut last_err).await? {
            return Ok(found);
        }
        if let Some(found) = self
            .try_openai_models(&parsed, model, auth, &mut last_err)
            .await?
        {
            return Ok(found);
        }
        let bare = strip_provider_prefix(model);
        if !bare.is_empty() {
            if let Some(found) = self
                .try_ollama_show(&root, bare, auth, &mut last_err)
                .await?
            {
                return Ok(found);
            }
        }

        Err(last_err.unwrap_or_else(|| LocalProbeError {
            kind: LocalProbeErrorKind::NoContextLength,
            url: root,
            message: "local server did not report a plausible context length".to_string(),
        }))
    }

    async fn try_llama_cpp_props(
        &self,
        root: &str,
        auth: Option<&str>,
        last_err: &mut Option<LocalProbeError>,
    ) -> Result<Option<LocalModelProbe>, LocalProbeError> {
        let props_url = format!("{root}/props");
        match self.fetch_text(&props_url, None, auth).await {
            Ok(body) => Ok(
                parse_llama_cpp_props(&body).map(|(context_length, model_id)| LocalModelProbe {
                    context_length,
                    model_id,
                    source: LocalProbeSource::LlamaCppProps,
                }),
            ),
            Err(err) if is_transport_failure(err.kind) => Err(err),
            Err(err) => {
                *last_err = Some(err);
                Ok(None)
            }
        }
    }

    async fn try_openai_models(
        &self,
        parsed: &Url,
        model: &str,
        auth: Option<&str>,
        last_err: &mut Option<LocalProbeError>,
    ) -> Result<Option<LocalModelProbe>, LocalProbeError> {
        let models_url = openai_models_url(parsed);
        match self.fetch_text(&models_url, None, auth).await {
            Ok(body) => Ok(parse_openai_models_context(&body, model).map(
                |(context_length, model_id)| LocalModelProbe {
                    context_length,
                    model_id,
                    source: LocalProbeSource::OpenAiModels,
                },
            )),
            Err(err) if is_transport_failure(err.kind) => Err(err),
            Err(err) => {
                *last_err = Some(err);
                Ok(None)
            }
        }
    }

    async fn try_ollama_show(
        &self,
        root: &str,
        bare: &str,
        auth: Option<&str>,
        last_err: &mut Option<LocalProbeError>,
    ) -> Result<Option<LocalModelProbe>, LocalProbeError> {
        let show_url = format!("{root}/api/show");
        let payload = serde_json::json!({ "name": bare });
        match self.fetch_text(&show_url, Some(&payload), auth).await {
            Ok(body) => {
                Ok(
                    parse_ollama_show_context(&body).map(|context_length| LocalModelProbe {
                        context_length,
                        model_id: Some(bare.to_string()),
                        source: LocalProbeSource::OllamaShow,
                    }),
                )
            }
            Err(err) if is_transport_failure(err.kind) => Err(err),
            Err(err) => {
                *last_err = Some(err);
                Ok(None)
            }
        }
    }

    async fn fetch_text(
        &self,
        url: &str,
        post_json: Option<&Value>,
        api_key: Option<&str>,
    ) -> Result<String, LocalProbeError> {
        let mut req = match post_json {
            Some(body) => self.http.post(url).json(body),
            None => self.http.get(url),
        };
        if let Some(token) = api_key {
            req = req.bearer_auth(token);
        }
        let resp = req
            .send()
            .await
            .map_err(|err| classify_reqwest_error(url, &err))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(LocalProbeError {
                kind: LocalProbeErrorKind::HttpStatus,
                url: url.to_string(),
                message: format!("HTTP {}", status.as_u16()),
            });
        }
        read_bounded_utf8(url, resp).await
    }
}

/// Resolve the effective context window for `model`, probing `base_url` when it is
/// a permitted local endpoint and caching the result briefly per `(endpoint, model)`.
///
/// Falls back to [`get_model_context_length`] when `base_url` is absent, remote, or
/// unreachable.
#[must_use]
pub async fn resolve_context_length_for_endpoint(
    model: &str,
    base_url: Option<&str>,
    api_key: Option<&str>,
) -> u64 {
    let Some(raw_url) = base_url else {
        return get_model_context_length(model);
    };
    let Ok(parsed) = validate_local_probe_url(raw_url) else {
        return get_model_context_length(model);
    };
    let cache_key = (
        server_root_url(&parsed),
        strip_provider_prefix(model).to_ascii_lowercase(),
    );
    if let Some(cached) = read_cached_probe(&cache_key) {
        return cached.unwrap_or_else(|| get_model_context_length(model));
    }

    let probed = LocalContextProber::default()
        .probe(raw_url, model, api_key)
        .await
        .ok()
        .map(|entry| entry.context_length);
    write_cached_probe(cache_key, probed);
    probed.unwrap_or_else(|| get_model_context_length(model))
}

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
    if is_disallowed_metadata_or_link_local(&parsed) || !is_local_endpoint(trimmed) {
        return Err(LocalProbeError {
            kind: LocalProbeErrorKind::NotLocal,
            url: safe_url,
            message: "endpoint is not a permitted local address".to_string(),
        });
    }
    Ok(parsed)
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

fn is_disallowed_metadata_or_link_local(url: &Url) -> bool {
    url.host_str().is_none_or(|host| {
        let clean = host
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(host);
        match clean.parse::<IpAddr>() {
            Ok(IpAddr::V4(v4)) => {
                v4.is_link_local() || v4 == Ipv4Addr::UNSPECIFIED || v4 == ALIBABA_METADATA_IPV4
            }
            Ok(IpAddr::V6(v6)) => {
                v6.is_unicast_link_local()
                    || v6 == AWS_METADATA_IPV6
                    || v6 == Ipv6Addr::UNSPECIFIED
                    || v6.to_ipv4_mapped().is_some_and(|v4| {
                        v4.is_link_local()
                            || v4 == Ipv4Addr::UNSPECIFIED
                            || v4 == ALIBABA_METADATA_IPV4
                    })
            }
            Err(_) => {
                clean.eq_ignore_ascii_case("metadata.google.internal")
                    || clean.eq_ignore_ascii_case("metadata.goog")
            }
        }
    })
}

fn is_transport_failure(kind: LocalProbeErrorKind) -> bool {
    matches!(
        kind,
        LocalProbeErrorKind::Timeout | LocalProbeErrorKind::Unreachable
    )
}

fn normalize_api_key(api_key: Option<&str>) -> Option<&str> {
    let key = api_key?.trim();
    if key.is_empty() || key == "local-no-key" {
        return None;
    }
    Some(key)
}

fn strip_provider_prefix(model: &str) -> &str {
    let trimmed = model.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        let rest = rest.trim();
        if matches!(
            prefix.trim().to_ascii_lowercase().as_str(),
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
                | "openai"
                | "openai-compatible"
                | "custom"
        ) && !rest.is_empty()
        {
            return rest;
        }
    }
    trimmed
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

fn classify_reqwest_error(url: &str, err: &reqwest::Error) -> LocalProbeError {
    let kind = if err.is_timeout() {
        LocalProbeErrorKind::Timeout
    } else {
        LocalProbeErrorKind::Unreachable
    };
    LocalProbeError {
        kind,
        url: url.to_string(),
        message: err.to_string(),
    }
}

async fn read_bounded_utf8(url: &str, mut resp: Response) -> Result<String, LocalProbeError> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| classify_reqwest_error(url, &err))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_PROBE_BODY_BYTES {
            return Err(LocalProbeError {
                kind: LocalProbeErrorKind::Decode,
                url: url.to_string(),
                message: format!("response exceeded {MAX_PROBE_BODY_BYTES} bytes"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|err| LocalProbeError {
        kind: LocalProbeErrorKind::Decode,
        url: url.to_string(),
        message: format!("invalid UTF-8 response: {err}"),
    })
}

fn read_cached_probe(key: &(String, String)) -> Option<Option<u64>> {
    let cache = PROBE_CACHE.read_or_recover();
    let entry = cache.get(key)?;
    (Instant::now() < entry.expires_at).then_some(entry.context_length)
}

fn write_cached_probe(key: (String, String), context_length: Option<u64>) {
    let mut cache = PROBE_CACHE.write_or_recover();
    let now = Instant::now();
    cache.retain(|_, entry| now < entry.expires_at);
    cache.insert(
        key,
        CachedProbeEntry {
            context_length,
            expires_at: now + PROBE_CACHE_TTL,
        },
    );
}

#[cfg(test)]
mod tests;
