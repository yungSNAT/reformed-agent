// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Real vision backend: call OpenAI-compatible multimodal API.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde_json::{json, Value};

use crate::cloud_guard::{client_for, is_strict_loopback_url, parse_checked_http_url};
use crate::tools::vision::VisionBackend;
use hermes_core::ToolError;

#[path = "vision_guard.rs"]
mod guard;

use guard::{
    exec_err, extract_url_scheme, invalid, read_local_image_data_url,
    validate_remote_image_url_content, MAX_LOCAL_IMAGE_BYTES,
};

const VISION_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const VISION_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_VISION_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

enum VisionClientState {
    Invalid(String),
    Ready {
        client: OnceLock<Client>,
        is_loopback: bool,
    },
}

/// Vision backend that calls an OpenAI-compatible vision endpoint.
pub struct OpenAiVisionBackend {
    client: VisionClientState,
    api_key: String,
    base_url: String,
    model: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VisionEndpointConfig {
    provider: String,
    api_key: String,
    base_url: String,
    model: String,
}

fn client_setup_err(err: impl std::fmt::Display) -> ToolError {
    exec_err(format!("Vision client setup failed: {err}"))
}

fn validate_vision_base_url(base_url: &str) -> Result<bool, ToolError> {
    let loopback = is_strict_loopback_url(base_url);
    if loopback {
        return Ok(true);
    }
    if !validate_image_url_for_vision(base_url) {
        return Err(exec_err(
            "Vision endpoint base_url is blocked by vision URL safety policy",
        ));
    }
    Ok(false)
}

#[cfg(test)]
fn build_vision_http_client(base_url: &str) -> Result<Client, ToolError> {
    let is_loopback = validate_vision_base_url(base_url)?;
    build_vision_http_client_for(base_url, is_loopback, false)
}

fn build_vision_http_client_for(
    base_url: &str,
    is_loopback: bool,
    no_proxy: bool,
) -> Result<Client, ToolError> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(VISION_CONNECT_TIMEOUT)
        .timeout(VISION_REQUEST_TIMEOUT);
    if is_loopback || no_proxy {
        builder = builder.no_proxy();
    }
    if is_loopback {
        let parsed = parse_checked_http_url(base_url).expect("loopback vision URL validated");
        if parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("localhost"))
        {
            let port = parsed.port_or_known_default().unwrap_or(11434);
            let addrs = [
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
            ];
            builder = builder.resolve_to_addrs("localhost", &addrs);
        }
    }
    builder.build().map_err(client_setup_err)
}

/// The variables that name a proxy.
pub(crate) const PROXY_ENV: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

fn has_proxy_env() -> bool {
    PROXY_ENV
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
}

fn init_vision_client(base_url: &str) -> Result<VisionClientState, ToolError> {
    let is_loopback = validate_vision_base_url(base_url)?;
    let client = OnceLock::new();
    if has_proxy_env() {
        let built = build_vision_http_client_for(base_url, is_loopback, false)?;
        let _ = client.set(built);
    }
    Ok(VisionClientState::Ready {
        client,
        is_loopback,
    })
}

impl OpenAiVisionBackend {
    pub fn new(api_key: String, base_url: String, model: String) -> Self {
        let client = match init_vision_client(&base_url) {
            Ok(client) => client,
            Err(err) => VisionClientState::Invalid(err.to_string()),
        };
        let base_url = base_url.trim().trim_end_matches('/').to_string();
        Self {
            client,
            api_key,
            base_url,
            model,
        }
    }

    pub fn from_env() -> Result<Self, ToolError> {
        let cfg = VisionEndpointConfig::from_env()?;
        let client = init_vision_client(&cfg.base_url)?;
        Ok(Self {
            client,
            api_key: cfg.api_key,
            base_url: cfg.base_url,
            model: cfg.model,
        })
    }

    fn http_client(&self) -> Result<&Client, ToolError> {
        match &self.client {
            VisionClientState::Invalid(msg) => Err(exec_err(msg.clone())),
            VisionClientState::Ready {
                client,
                is_loopback,
            } => Ok(client.get_or_init(|| {
                build_vision_http_client_for(&self.base_url, *is_loopback, true)
                    .expect("validated vision HTTP client builds")
            })),
        }
    }

    async fn encode_image_if_local(&self, image_url: &str) -> Result<Value, ToolError> {
        if image_url.chars().any(char::is_control) {
            return Err(invalid("Image URL contains invalid control characters"));
        }
        let trimmed = image_url.trim();
        if trimmed.is_empty() {
            return Err(invalid("Image URL must not be empty"));
        }
        if let Some(scheme) = extract_url_scheme(trimmed) {
            return validate_remote_image_url_content(trimmed, scheme);
        }
        let owned = trimmed.to_string();
        // The blocking pool does not carry the call's worktree over.
        let tree = hermes_core::traits::tool_worktree();
        map_blocking_join(
            tokio::task::spawn_blocking(move || {
                let read = || {
                    read_local_image_data_url(
                        &owned,
                        resolve_home_dir().as_deref(),
                        cfg!(windows),
                        MAX_LOCAL_IMAGE_BYTES,
                    )
                };
                match tree {
                    Some(root) => hermes_core::traits::with_tool_worktree(root, read),
                    None => read(),
                }
            })
            .await,
        )
    }
}

fn map_blocking_join(
    res: Result<Result<Value, ToolError>, tokio::task::JoinError>,
) -> Result<Value, ToolError> {
    res.unwrap_or_else(|e| Err(exec_err(format!("Vision image task failed: {e}"))))
}

fn resolve_home_dir() -> Option<PathBuf> {
    env_nonempty(&["HOME", "USERPROFILE"])
        .map(PathBuf::from)
        .or_else(dirs::home_dir)
}

fn resolve_vision_base_url(provider: &str, explicit: Option<String>) -> Result<String, ToolError> {
    let configured = if provider == "ollama" {
        env_nonempty(&["OLLAMA_VISION_BASE_URL"])
            .or(explicit)
            .or_else(|| env_nonempty(&["OLLAMA_BASE_URL"]))
    } else if provider == "openai" {
        explicit.or_else(|| env_nonempty(&["OPENAI_BASE_URL"]))
    } else {
        explicit
    };
    let resolved = configured.or_else(|| default_vision_base_url(provider).map(str::to_string));
    match resolved {
        Some(url) => Ok(url),
        None => Err(exec_err(format!(
            "Unsupported vision provider `{provider}`; set AUXILIARY_VISION_BASE_URL for OpenAI-compatible custom endpoints"
        ))),
    }
}

fn resolve_vision_model(provider: &str) -> Result<String, ToolError> {
    let ollama = if provider == "ollama" {
        env_nonempty(&["OLLAMA_VISION_MODEL"])
    } else {
        None
    };
    let resolved = ollama
        .or_else(|| env_nonempty(&["AUXILIARY_VISION_MODEL", "VISION_MODEL"]))
        .or_else(|| default_vision_model(provider).map(str::to_string));
    match resolved {
        Some(model) => Ok(model),
        None => Err(exec_err(format!(
            "No vision model configured for provider `{provider}`; set AUXILIARY_VISION_MODEL"
        ))),
    }
}

fn resolve_vision_api_key(provider: &str) -> Result<String, ToolError> {
    let resolved = env_nonempty(&["AUXILIARY_VISION_API_KEY", "VISION_API_KEY"])
        .or_else(|| provider_vision_api_key(provider));
    match resolved {
        Some(key) => Ok(key),
        None => Err(exec_err(format!(
            "No API key configured for vision provider `{provider}`; set AUXILIARY_VISION_API_KEY or the provider-specific key"
        ))),
    }
}

impl VisionEndpointConfig {
    fn from_env() -> Result<Self, ToolError> {
        let explicit = env_nonempty(&["AUXILIARY_VISION_BASE_URL", "VISION_BASE_URL"]);
        let fallback = if explicit.is_some() {
            "custom"
        } else {
            "openai"
        };
        let raw_provider = match env_nonempty(&["AUXILIARY_VISION_PROVIDER", "VISION_PROVIDER"]) {
            Some(p) => p,
            None => fallback.to_string(),
        };
        let provider = canonical_vision_provider(&raw_provider);
        let base_url = resolve_vision_base_url(&provider, explicit)?;
        validate_vision_base_url(&base_url)?;
        let api_key = resolve_vision_api_key(&provider)?;
        let model = resolve_vision_model(&provider)?;
        Ok(Self {
            provider,
            api_key,
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
        })
    }
}

fn env_nonempty(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn canonical_vision_provider(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "openrouter" | "open-router" => "openrouter".to_string(),
        "nous" | "nousresearch" | "nous-research" => "nous".to_string(),
        "google" | "google-ai-studio" | "google-gemini" => "gemini".to_string(),
        "custom" | "openai-compatible" | "openai-compatible-endpoint" => "custom".to_string(),
        "x-ai" | "grok" => "xai".to_string(),
        "z-ai" | "glm" => "zai".to_string(),
        "ollama" | "ollama-local" => "ollama".to_string(),
        other => other.to_string(),
    }
}

const DEFAULT_VISION_BASE_URLS: &[(&str, &str)] = &[
    ("openai", "https://api.openai.com/v1"),
    ("openrouter", "https://openrouter.ai/api/v1"),
    ("nous", "https://inference-api.nousresearch.com/v1"),
    (
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
    ),
    ("xai", "https://api.x.ai/v1"),
    ("zai", "https://api.z.ai/api/paas/v4"),
    ("gmi", "https://api.gmi-serving.com/v1"),
    ("huggingface", "https://router.huggingface.co/v1"),
    ("ollama", "http://127.0.0.1:11434/v1"),
];

const PROVIDER_VISION_KEY_ENVS: &[(&str, &[&str])] = &[
    ("openai", &["HERMES_OPENAI_API_KEY", "OPENAI_API_KEY"]),
    ("custom", &["HERMES_OPENAI_API_KEY", "OPENAI_API_KEY"]),
    ("openrouter", &["OPENROUTER_API_KEY"]),
    ("nous", &["NOUS_API_KEY", "HERMES_MOA_API_KEY"]),
    ("gemini", &["GEMINI_API_KEY", "GOOGLE_API_KEY"]),
    ("xai", &["XAI_API_KEY"]),
    ("zai", &["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"]),
    ("gmi", &["GMI_API_KEY"]),
    ("huggingface", &["HF_TOKEN", "HUGGINGFACE_API_KEY"]),
];

fn default_vision_base_url(provider: &str) -> Option<&'static str> {
    DEFAULT_VISION_BASE_URLS
        .iter()
        .find_map(|&(name, url)| (name == provider).then_some(url))
}

fn default_vision_model(provider: &str) -> Option<&'static str> {
    match provider {
        "openai" | "custom" => Some("gpt-4o"),
        "openrouter" | "nous" => Some("openai/gpt-4o"),
        "gemini" => Some("gemini-2.5-flash"),
        "xai" => Some("grok-2-vision-1212"),
        "zai" => Some("glm-4.5v"),
        "gmi" => Some("google/gemini-2.5-flash"),
        "ollama" => Some("llava"),
        _ => None,
    }
}

fn provider_vision_api_key(provider: &str) -> Option<String> {
    if provider == "ollama" {
        return env_nonempty(&["OLLAMA_API_KEY"]).or_else(|| Some("ollama".to_string()));
    }
    let keys = PROVIDER_VISION_KEY_ENVS
        .iter()
        .find_map(|&(name, vars)| (name == provider).then_some(vars))
        .unwrap_or(&[]);
    env_nonempty(keys)
}

#[cfg(test)]
pub(crate) fn determine_image_mime_type(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|v| v.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

pub(crate) fn validate_image_url_for_vision(image_url: &str) -> bool {
    guard::validate_image_url(image_url)
}

pub(crate) fn vision_response_content(data: &Value) -> String {
    data["choices"][0]["message"]["content"]
        .as_str()
        .map(str::trim)
        .filter(|content| !content.is_empty())
        .unwrap_or("No analysis available")
        .to_string()
}

async fn read_bounded_response(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, ToolError> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(exec_err(format!(
            "Vision response exceeded {max_bytes}-byte limit"
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        exec_err(format!(
            "Failed to read vision response: {}",
            e.without_url()
        ))
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(exec_err(format!(
                "Vision response exceeded {max_bytes}-byte limit"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|e| exec_err(format!("Failed to read vision response: {e}")))
}

#[async_trait]
impl VisionBackend for OpenAiVisionBackend {
    async fn analyze(&self, image_url: &str, question: &str) -> Result<String, ToolError> {
        let url = format!("{}/chat/completions", self.base_url);
        let timeout = Some(VISION_REQUEST_TIMEOUT);
        let models = [self.model.as_str()];
        let client = client_for("Image reading", &url, &models, self.http_client()?, timeout)?;
        let image_content = self.encode_image_if_local(image_url).await?;
        let body = json!({
            "model": self.model,
            "messages": [{"role": "user", "content": [{"type": "text", "text": question}, image_content]}],
            "max_tokens": 1024,
        });
        let resp = client
            .post(url)
            .header("Authorization", format!("Bearer {}", self.api_key))
            .json(&body)
            .send()
            .await
            .map_err(|e| exec_err(format!("Vision API request failed: {}", e.without_url())))?;
        let status = resp.status();
        if !status.is_success() {
            // A provider may echo credentials or the input in its error body.
            return Err(exec_err(format!("Vision API error ({status})")));
        }
        let text = read_bounded_response(resp, MAX_VISION_RESPONSE_BYTES).await?;
        let data: Value = serde_json::from_str(&text)
            .map_err(|e| exec_err(format!("Failed to parse vision response: {e}")))?;
        Ok(vision_response_content(&data))
    }
}

#[cfg(test)]
#[path = "vision_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "vision_ollama_tests.rs"]
mod ollama_tests;

#[cfg(test)]
#[path = "vision_security_tests.rs"]
mod security_tests;

#[cfg(test)]
#[path = "vision_local_security_tests.rs"]
mod local_security_tests;

#[cfg(test)]
#[path = "vision_mutants_tests.rs"]
mod mutants_tests;
