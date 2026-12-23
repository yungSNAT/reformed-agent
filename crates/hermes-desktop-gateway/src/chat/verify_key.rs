//! `provider.verify_key`: privileged local-only API-key and local-Ollama connectivity verification.
//!
//! Enforces the effective `[safety].cloud_escalation` and `HERMES_CLOUD_ESCALATION` policy,
//! refuses client-supplied arbitrary `base_url` parameters, never falls back to ambient
//! environment or stored credentials, and never logs or echoes secret values.

use std::env::VarError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use hermes_agent::provider_profiles::{is_minimax, is_minimax_china, minimax_entry};
use hermes_provider_runtime::{
    is_strict_loopback_url, normalize_runtime_provider_name, verify_api_key,
    ApiKeyVerificationRequest, ApiKeyVerificationStatus, CloudEscalationPolicy,
    CLOUD_ESCALATION_ENV, DEFAULT_VERIFY_TIMEOUT_SECONDS,
};
use serde_json::{json, Map, Value};

use super::{Handler, Origin, Request, RpcError};

pub(super) const METHODS: &[(&str, Handler)] =
    &[("provider.verify_key", |r| Box::pin(handle_verify_key(r)))];

pub(super) const INVALID_PARAMS: i64 = 4000;
pub(super) const LOCAL_ONLY: i64 = 4003;
pub(super) const POLICY_DENIED: i64 = 4004;
pub(super) const RATE_LIMITED: i64 = 4029;
pub(super) const TRANSPORT_ERROR: i64 = 5002;
pub(super) const PROVIDER_ERROR: i64 = 5003;
pub(super) const POLICY_ERROR: i64 = 5004;

const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";
const MAX_OLLAMA_PROBE_BYTES: usize = 256 * 1024;

struct ParsedParams {
    provider: String,
    runtime_provider: String,
    api_key: String,
    model: Option<String>,
}

async fn handle_verify_key(req: Request) -> Result<Value, RpcError> {
    if req.conn.origin != Origin::Local {
        return Err((
            LOCAL_ONLY,
            "provider key verification is allowed only from this machine".into(),
        ));
    }
    // A request answered busy is dropped after this first poll (`Handler`): yield before
    // reading disk or opening sockets so a busy reply performs zero work.
    tokio::task::yield_now().await;
    verify_key_with_env(
        req.chat.home(),
        &req.params,
        std::env::var(CLOUD_ESCALATION_ENV),
    )
    .await
}

pub(super) async fn verify_key_with_env(
    home: &Path,
    params: &Map<String, Value>,
    env_policy: Result<String, VarError>,
) -> Result<Value, RpcError> {
    let parsed = parse_params(params)?;
    let config = load_config_value(home)?;
    let effective_policy = resolve_effective_policy(config.as_ref(), env_policy)?;
    let configured_url =
        configured_base_url(config.as_ref(), &parsed.provider, &parsed.runtime_provider);

    if parsed.api_key.is_empty() {
        if is_ollama_provider(&parsed.provider, &parsed.runtime_provider) {
            let endpoint = configured_url.as_deref().unwrap_or(DEFAULT_OLLAMA_BASE_URL);
            return probe_unauthenticated_local_ollama(endpoint).await;
        }
        return Err((
            INVALID_PARAMS,
            "api_key is required for this provider".into(),
        ));
    }

    let allow_custom_base_url = configured_url.is_some();
    let request = ApiKeyVerificationRequest {
        provider: parsed.provider,
        api_key: parsed.api_key,
        model: parsed.model,
        base_url: configured_url,
        allow_custom_base_url,
        timeout_seconds: Some(DEFAULT_VERIFY_TIMEOUT_SECONDS),
        cloud_escalation: effective_policy,
    };
    let result = verify_api_key(&request).await;
    map_verification_status(result.status)
}

fn parse_params(params: &Map<String, Value>) -> Result<ParsedParams, RpcError> {
    if params.get("base_url").is_some_and(|v| !v.is_null()) {
        return Err((
            INVALID_PARAMS,
            "custom base_url is not permitted on provider.verify_key".into(),
        ));
    }
    let provider = required_trimmed_string(params, "provider")?;
    let runtime_provider = normalize_runtime_provider_name(&provider);
    let api_key = optional_trimmed_string(params, "api_key")?.unwrap_or_default();
    let model = optional_trimmed_string(params, "model")?;
    Ok(ParsedParams {
        provider,
        runtime_provider,
        api_key,
        model,
    })
}

fn required_trimmed_string(params: &Map<String, Value>, key: &str) -> Result<String, RpcError> {
    match params.get(key) {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Err((INVALID_PARAMS, format!("{key} must not be empty")))
            } else {
                Ok(trimmed.to_owned())
            }
        }
        _ => Err((INVALID_PARAMS, format!("{key} must be a non-empty string"))),
    }
}

fn optional_trimmed_string(
    params: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, RpcError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
        }
        Some(_) => Err((INVALID_PARAMS, format!("{key} must be a string"))),
    }
}

fn load_config_value(home: &Path) -> Result<Option<Value>, RpcError> {
    let path = home.join("config.yaml");
    hermes_config::try_load_effective_config_yaml_value(&path).map_err(|_| {
        (
            POLICY_ERROR,
            "config.yaml could not be read to evaluate safety policy".into(),
        )
    })
}

fn parse_strict_policy_value(raw: &str, source: &str) -> Result<CloudEscalationPolicy, RpcError> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("allow") {
        Ok(CloudEscalationPolicy::Allow)
    } else if trimmed.eq_ignore_ascii_case("ask") || trimmed.eq_ignore_ascii_case("never") {
        // `ask` is reserved and enforced fail-closed as `Never` in v0.23.0.
        Ok(CloudEscalationPolicy::Never)
    } else {
        Err((POLICY_ERROR, format!("invalid {source} value")))
    }
}

pub(super) fn resolve_effective_policy(
    config: Option<&Value>,
    env_policy: Result<String, VarError>,
) -> Result<CloudEscalationPolicy, RpcError> {
    let configured = match config.and_then(|v| v.get("safety")) {
        None => CloudEscalationPolicy::Allow,
        Some(Value::Object(safety)) => match safety.get("cloud_escalation") {
            None => CloudEscalationPolicy::Allow,
            Some(Value::String(s)) => parse_strict_policy_value(s, "[safety].cloud_escalation")?,
            Some(_) => {
                return Err((
                    POLICY_ERROR,
                    "invalid [safety].cloud_escalation value".into(),
                ))
            }
        },
        Some(_) => {
            return Err((
                POLICY_ERROR,
                "invalid [safety] section in config.yaml".into(),
            ))
        }
    };
    let env = match env_policy {
        Err(VarError::NotPresent) => CloudEscalationPolicy::Allow,
        Err(VarError::NotUnicode(_)) => {
            return Err((
                POLICY_ERROR,
                "invalid HERMES_CLOUD_ESCALATION environment value".into(),
            ))
        }
        Ok(raw) => parse_strict_policy_value(&raw, CLOUD_ESCALATION_ENV)?,
    };
    Ok(match (configured, env) {
        (CloudEscalationPolicy::Never, _) | (_, CloudEscalationPolicy::Never) => {
            CloudEscalationPolicy::Never
        }
        (CloudEscalationPolicy::Allow, CloudEscalationPolicy::Allow) => {
            CloudEscalationPolicy::Allow
        }
    })
}

fn is_ollama_provider(raw_provider: &str, runtime_provider: &str) -> bool {
    raw_provider.eq_ignore_ascii_case("ollama") || runtime_provider.eq_ignore_ascii_case("ollama")
}

pub(super) fn configured_base_url(
    config: Option<&Value>,
    raw_provider: &str,
    runtime_provider: &str,
) -> Option<String> {
    let root = config?;
    let raw_lower = raw_provider.to_ascii_lowercase();
    if let Some(url) = root.get("llm_providers").and_then(|providers| {
        // A MiniMax key goes only to an address saved for its own service.
        let names = if is_minimax(raw_provider) {
            let own = minimax_entry(providers.as_object()?.keys(), raw_provider);
            [own.map(String::as_str), None]
        } else {
            [Some(raw_lower.as_str()), Some(runtime_provider)]
        };
        names.into_iter().flatten().find_map(|key| {
            providers
                .get(key)
                .and_then(|entry| entry.get("base_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
    }) {
        return Some(url.to_owned());
    }
    let model = root.get("model")?;
    let model_provider = model.get("provider").and_then(Value::as_str)?;
    let matches_provider = model_provider.eq_ignore_ascii_case(raw_provider)
        || normalize_runtime_provider_name(model_provider) == runtime_provider
            && is_minimax_china(model_provider) == is_minimax_china(raw_provider);
    if !matches_provider {
        return None;
    }
    model
        .get("base_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

async fn read_bounded_ollama_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, RpcError> {
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if response.content_length().is_some_and(|len| len > limit) {
        return Err((
            PROVIDER_ERROR,
            "local Ollama endpoint response exceeded size limit".into(),
        ));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        (
            TRANSPORT_ERROR,
            "failed to read local Ollama response".into(),
        )
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err((
                PROVIDER_ERROR,
                "local Ollama endpoint response exceeded size limit".into(),
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn build_local_ollama_client(parsed: &url::Url) -> Result<reqwest::Client, RpcError> {
    let port = parsed.port_or_known_default().unwrap_or(11434);
    let timeout = Duration::from_secs(DEFAULT_VERIFY_TIMEOUT_SECONDS);
    let connect_timeout = Duration::from_secs(DEFAULT_VERIFY_TIMEOUT_SECONDS.min(5));
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .referer(false)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(timeout);
    if let Some(host) = parsed
        .host_str()
        .filter(|h| h.eq_ignore_ascii_case("localhost"))
    {
        let addrs = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port),
        ];
        builder = builder.resolve_to_addrs(host, &addrs);
    }
    builder
        .build()
        .map_err(|_| (TRANSPORT_ERROR, "failed to build local HTTP client".into()))
}

async fn handle_ollama_tags_response(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<Value, RpcError> {
    let status = response.status();
    if status.is_success() {
        let body = read_bounded_ollama_body(response, max_bytes).await?;
        let payload: Value = serde_json::from_slice(&body).map_err(|_| {
            (
                PROVIDER_ERROR,
                "local Ollama endpoint returned an invalid JSON response".into(),
            )
        })?;
        if !payload.get("models").is_some_and(Value::is_array) {
            return Err((
                PROVIDER_ERROR,
                "local Ollama endpoint returned an unexpected response structure".into(),
            ));
        }
        return Ok(json!({ "valid": true }));
    }
    if matches!(
        status,
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        return Ok(json!({ "valid": false }));
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err((
            RATE_LIMITED,
            "local Ollama endpoint rate limited the verification request".into(),
        ));
    }
    Err((
        PROVIDER_ERROR,
        format!("local Ollama endpoint returned HTTP {}", status.as_u16()),
    ))
}

async fn probe_unauthenticated_local_ollama(endpoint: &str) -> Result<Value, RpcError> {
    probe_unauthenticated_local_ollama_with_limit(endpoint, MAX_OLLAMA_PROBE_BYTES).await
}

pub(super) async fn probe_unauthenticated_local_ollama_with_limit(
    endpoint: &str,
    max_bytes: usize,
) -> Result<Value, RpcError> {
    let parsed = url::Url::parse(endpoint)
        .ok()
        .filter(|_| is_strict_loopback_url(endpoint))
        .ok_or_else(|| {
            (
                POLICY_DENIED,
                "unauthenticated Ollama verification requires a loopback endpoint".into(),
            )
        })?;
    let probe_url = format!("{}/api/tags", parsed.origin().ascii_serialization());
    let client = build_local_ollama_client(&parsed)?;
    let response = client.get(&probe_url).send().await.map_err(|_| {
        (
            TRANSPORT_ERROR,
            "could not reach local Ollama endpoint".into(),
        )
    })?;
    handle_ollama_tags_response(response, max_bytes).await
}

pub(super) fn map_verification_status(status: ApiKeyVerificationStatus) -> Result<Value, RpcError> {
    match status {
        ApiKeyVerificationStatus::Valid => Ok(json!({ "valid": true })),
        ApiKeyVerificationStatus::Unauthorized | ApiKeyVerificationStatus::Forbidden => {
            Ok(json!({ "valid": false }))
        }
        ApiKeyVerificationStatus::BlockedByPolicy => Err((
            POLICY_DENIED,
            "provider verification blocked by cloud_escalation policy".into(),
        )),
        ApiKeyVerificationStatus::InvalidInput => Err((
            INVALID_PARAMS,
            "invalid provider verification parameters".into(),
        )),
        ApiKeyVerificationStatus::RateLimited => Err((
            RATE_LIMITED,
            "provider rate limited the verification request".into(),
        )),
        ApiKeyVerificationStatus::NetworkError => Err((
            TRANSPORT_ERROR,
            "could not reach provider verification endpoint".into(),
        )),
        ApiKeyVerificationStatus::ProviderError => Err((
            PROVIDER_ERROR,
            "provider returned an unexpected verification error".into(),
        )),
    }
}

#[cfg(test)]
mod sec_tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    async fn serve_raw_once(
        bind_addr: &str,
        response: &'static [u8],
    ) -> Option<(u16, tokio::task::JoinHandle<()>)> {
        let listener = tokio::net::TcpListener::bind(bind_addr).await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept test connection");
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(response).await;
        });
        Some((port, task))
    }

    #[tokio::test]
    async fn ollama_probe_enforces_content_length_and_chunked_limits() {
        let (cl_port, cl_task) = serve_raw_once(
            "127.0.0.1:0",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n{}",
        )
        .await
        .expect("bind ipv4");
        let cl_err = probe_unauthenticated_local_ollama_with_limit(
            &format!("http://127.0.0.1:{cl_port}/v1"),
            64,
        )
        .await
        .expect_err("oversized content-length should fail");
        let _ = cl_task.await;
        assert_eq!(cl_err.0, PROVIDER_ERROR);
        assert!(cl_err.1.contains("size limit"));

        // A body of exactly the limit is read.
        let (exact_port, exact_task) = serve_raw_once(
            "127.0.0.1:0",
            b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n{\"models\":[]}",
        )
        .await
        .expect("bind ipv4 exact");
        let exact = probe_unauthenticated_local_ollama_with_limit(
            &format!("http://127.0.0.1:{exact_port}/v1"),
            13,
        )
        .await
        .expect("a body of exactly the limit should be read");
        let _ = exact_task.await;
        assert_eq!(exact, json!({ "valid": true }));

        let (chunked_port, chunked_task) = serve_raw_once(
            "127.0.0.1:0",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nd\r\n{\"models\":[]}\r\n0\r\n\r\n",
        )
        .await
        .expect("bind ipv4 chunked");
        let chunked_err = probe_unauthenticated_local_ollama_with_limit(
            &format!("http://127.0.0.1:{chunked_port}/v1"),
            4,
        )
        .await
        .expect_err("oversized chunked body should fail");
        let _ = chunked_task.await;
        assert_eq!(chunked_err.0, PROVIDER_ERROR);
        assert!(chunked_err.1.contains("size limit"));
    }

    #[tokio::test]
    async fn ollama_probe_pins_ipv6_localhost() {
        let (v6_port, v6_task) = serve_raw_once(
            "[::1]:0",
            b"HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n{\"models\":[]}",
        )
        .await
        .expect("this test needs an IPv6 loopback address (::1)");
        // Hold the same port on 127.0.0.1 without listening, so the probe's IPv4 attempt is
        // refused and only the IPv6 server can answer.
        let v4_hold = tokio::net::TcpSocket::new_v4().expect("ipv4 socket");
        v4_hold
            .bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), v6_port))
            .expect("hold the same port on 127.0.0.1");
        let ok = probe_unauthenticated_local_ollama_with_limit(
            &format!("http://localhost:{v6_port}/v1"),
            1024,
        )
        .await
        .expect("ipv6 localhost probe should succeed");
        let _ = v6_task.await;
        assert_eq!(ok, json!({ "valid": true }));
    }
}
