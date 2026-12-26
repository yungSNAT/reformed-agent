//! Local inference server context-window probing (`llama.cpp`, OpenAI-compatible
//! local servers and Ollama).
//!
//! Uses a dedicated short-timeout HTTP client with redirects disabled so local
//! context discovery never blocks long completions or follows off-host redirects.

mod ip_policy;
mod parse;

use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::fmt;
use std::hash::BuildHasher;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, Instant};

use hermes_core::sync::RwLockExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::redirect::Policy;
use reqwest::{Client, Response, Url};
use serde_json::Value;

use crate::model_metadata::get_model_context_length;

pub use ip_policy::{
    is_permitted_local_ipv4_bits, is_permitted_local_ipv6_halves, is_plausible_context_length,
};
pub use parse::{
    is_local_inference_provider, is_permitted_local_ip, openai_models_url, parse_llama_cpp_props,
    parse_ollama_show_context, parse_openai_models_context, server_root_url,
    should_forward_auth_to_root_probe, validate_local_probe_url,
};
use parse::{model_id_matches, parse_openai_models_probe, strip_provider_prefix};

/// Default timeout for each local server metadata request.
pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum response payload read from a local probe endpoint (1 MiB).
const MAX_PROBE_BODY_BYTES: usize = 1_048_576;

/// Process-local cache lifetime for probed local server context windows.
const PROBE_CACHE_TTL: Duration = Duration::from_secs(60);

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
    /// `true` when the server matched the requested model ID; `false` for
    /// server-wide `/props` without a matching alias or single-entry `/v1/models`
    /// fallbacks.
    pub model_matched: bool,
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

type ProbeCacheKey = (String, String, Option<u64>);

static PROBE_CACHE: LazyLock<RwLock<HashMap<ProbeCacheKey, CachedProbeEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

static CACHE_AUTH_HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);

struct LocalOnlyDnsResolver;

impl Resolve for LocalOnlyDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let resolved = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|err| -> Box<dyn std::error::Error + Send + Sync> { Box::new(err) })?;
            let permitted = filter_permitted_local_addrs(resolved)?;
            let addrs: Addrs = Box::new(permitted.into_iter());
            Ok(addrs)
        })
    }
}

fn filter_permitted_local_addrs(
    addrs: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let permitted: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|addr| is_permitted_local_ip(addr.ip()))
        .collect();
    if permitted.is_empty() {
        return Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "resolved address is not a permitted local endpoint",
        )));
    }
    Ok(permitted)
}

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
    /// Build a prober with an explicit per-request timeout, redirects disabled,
    /// no proxy and a local-only DNS resolver.
    #[must_use]
    pub fn new(timeout: Duration) -> Self {
        let http = Client::builder()
            .timeout(timeout)
            .redirect(Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(LocalOnlyDnsResolver))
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
        let root_auth = auth.filter(|_| should_forward_auth_to_root_probe(&parsed));
        let mut last_err = None;

        if let Some(found) = self
            .try_llama_cpp_props(&root, model, root_auth, &mut last_err)
            .await?
        {
            return Ok(found);
        }
        if let Some(found) = self
            .try_openai_models(&parsed, model, auth, &mut last_err)
            .await?
        {
            return Ok(found);
        }
        let bare = strip_provider_prefix(model);
        let ollama = if bare.is_empty() {
            None
        } else {
            self.try_ollama_show(&root, bare, root_auth).await?
        };
        ollama.ok_or_else(|| {
            last_err.unwrap_or_else(|| LocalProbeError {
                kind: LocalProbeErrorKind::NoContextLength,
                url: root,
                message: "local server did not report a plausible context length".to_string(),
            })
        })
    }

    async fn try_llama_cpp_props(
        &self,
        root: &str,
        model: &str,
        auth: Option<&str>,
        last_err: &mut Option<LocalProbeError>,
    ) -> Result<Option<LocalModelProbe>, LocalProbeError> {
        let props_url = format!("{root}/props");
        match self.fetch_text(&props_url, None, auth).await {
            Ok(body) => Ok(
                parse_llama_cpp_props(&body).map(|(context_length, model_id)| {
                    let model_matched = model_id
                        .as_deref()
                        .is_some_and(|id| model_id_matches(id, model));
                    LocalModelProbe {
                        context_length,
                        model_id,
                        source: LocalProbeSource::LlamaCppProps,
                        model_matched,
                    }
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
            Ok(body) => Ok(parse_openai_models_probe(&body, model).map(
                |(context_length, model_id, model_matched)| LocalModelProbe {
                    context_length,
                    model_id,
                    source: LocalProbeSource::OpenAiModels,
                    model_matched,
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
    ) -> Result<Option<LocalModelProbe>, LocalProbeError> {
        let show_url = format!("{root}/api/show");
        let payload = serde_json::json!({ "name": bare });
        let body = self.fetch_text(&show_url, Some(&payload), auth).await?;
        Ok(
            parse_ollama_show_context(&body).map(|context_length| LocalModelProbe {
                context_length,
                model_id: Some(bare.to_string()),
                source: LocalProbeSource::OllamaShow,
                model_matched: true,
            }),
        )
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
        auth_cache_fingerprint(api_key),
    );
    if let Some(cached) = read_cached_probe(&cache_key) {
        return cached.unwrap_or_else(|| get_model_context_length(model));
    }

    let probed = match LocalContextProber::default()
        .probe(raw_url, model, api_key)
        .await
    {
        Ok(entry) => Some(entry.context_length),
        Err(err) => {
            tracing::debug!(error = %err, "local context probe failed; using static fallback");
            None
        }
    };
    write_cached_probe(cache_key, probed);
    probed.unwrap_or_else(|| get_model_context_length(model))
}

fn auth_cache_fingerprint(api_key: Option<&str>) -> Option<u64> {
    normalize_api_key(api_key).map(|key| CACHE_AUTH_HASHER.hash_one(key))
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

fn is_entry_fresh(now: Instant, expires_at: Instant) -> bool {
    now < expires_at
}

fn read_cached_probe(key: &ProbeCacheKey) -> Option<Option<u64>> {
    let cache = PROBE_CACHE.read_or_recover();
    let entry = cache.get(key)?;
    is_entry_fresh(Instant::now(), entry.expires_at).then_some(entry.context_length)
}

fn write_cached_probe(key: ProbeCacheKey, context_length: Option<u64>) {
    let mut cache = PROBE_CACHE.write_or_recover();
    let now = Instant::now();
    cache.retain(|_, entry| is_entry_fresh(now, entry.expires_at));
    cache.insert(
        key,
        CachedProbeEntry {
            context_length,
            expires_at: now + PROBE_CACHE_TTL,
        },
    );
}

#[cfg(test)]
mod http_tests;
#[cfg(test)]
mod tests;
