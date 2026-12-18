//! Hardened HTTP client and bounded reader for `HERMES_CONTEXT_SUMMARY_URL`.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response, Url};
use serde_json::{json, Value};

pub(super) const MAX_SUMMARY_JSON_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_SUMMARY_ERROR_BYTES: usize = 64 * 1024;
const MAX_CONNECT_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SummaryEndpoint {
    pub(super) url: Url,
    pub(super) loopback: bool,
    pub(super) localhost_port: Option<u16>,
}

fn parse_summary_host(authority: &str) -> Result<&str, &'static str> {
    if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return Err("unclosed IPv6 literal");
        };
        let tail = &authority[close + 1..];
        if !tail.is_empty() && !tail.starts_with(':') {
            return Err("invalid suffix after IPv6 literal");
        }
        return Ok(&authority[..=close]);
    }
    if authority.contains(']') {
        return Err("unexpected IPv6 bracket");
    }
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() {
        return Err("missing host");
    }
    Ok(host)
}

fn canonical_loopback_kind(host: &str, url: &Url) -> (bool, Option<u16>) {
    if host.eq_ignore_ascii_case("localhost") {
        return (true, url.port_or_known_default());
    }
    if host == "[::1]" {
        return (true, None);
    }
    let is_v4 = host
        .parse::<Ipv4Addr>()
        .ok()
        .is_some_and(|addr| addr.is_loopback() && addr.to_string() == host);
    (is_v4, None)
}

fn extract_summary_authority(trimmed: &str) -> Result<&str, &'static str> {
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err("missing URL scheme");
    };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err("unsupported URL scheme");
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return Err("disallowed authority or embedded credentials");
    }
    Ok(authority)
}

fn check_summary_url(url: Url, raw_host: &str) -> Result<SummaryEndpoint, &'static str> {
    if url.fragment().is_some() {
        return Err("disallowed URL fragment");
    }
    let (loopback, localhost_port) = canonical_loopback_kind(raw_host, &url);
    if url.scheme() == "http" && !loopback {
        return Err("non-loopback plain http URL rejected");
    }
    Ok(SummaryEndpoint {
        url,
        loopback,
        localhost_port,
    })
}

pub(super) fn validate_summary_endpoint(raw: &str) -> Result<SummaryEndpoint, &'static str> {
    if raw.chars().any(char::is_control) {
        return Err("control characters in URL");
    }
    let trimmed = raw.trim();
    let authority = extract_summary_authority(trimmed)?;
    let raw_host = parse_summary_host(authority)?;
    let url = Url::parse(trimmed).map_err(|_| "malformed URL")?;
    check_summary_url(url, raw_host)
}

pub(super) fn finalize_summary_client(builder: ClientBuilder) -> Option<Client> {
    match builder.build() {
        Ok(client) => Some(client),
        Err(err) => {
            tracing::warn!("context summary HTTP client setup failed: {err}");
            None
        }
    }
}

pub(super) fn summary_client_builder(
    endpoint: &SummaryEndpoint,
    timeout: Duration,
) -> ClientBuilder {
    let connect_cap = Duration::from_secs(MAX_CONNECT_TIMEOUT_SECS);
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(timeout.min(connect_cap))
        .timeout(timeout)
        .referer(false);
    if endpoint.loopback {
        builder = builder.no_proxy();
        if let Some(port) = endpoint.localhost_port {
            let addrs = [
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
            ];
            builder = builder.resolve_to_addrs("localhost", &addrs);
        }
    }
    builder
}

async fn read_error_snippet(mut response: Response, max_bytes: usize) -> String {
    let mut bytes = Vec::with_capacity(max_bytes.min(1024));
    let mut truncated = false;
    while let Ok(Some(chunk)) = response.chunk().await {
        let take = chunk.len().min(max_bytes.saturating_sub(bytes.len()));
        bytes.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            truncated = true;
            break;
        }
    }
    let body = String::from_utf8_lossy(&bytes);
    if truncated {
        format!("{body}...[truncated]")
    } else {
        body.into_owned()
    }
}

async fn read_json_payload_bounded(mut response: Response, max_bytes: usize) -> Option<Value> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        tracing::warn!("context summary response exceeded {max_bytes}-byte content-length limit");
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(frame) = match response.chunk().await {
        Ok(frame) => frame,
        Err(err) => {
            let err = err.without_url();
            tracing::warn!("context summary response stream failed: {err}");
            return None;
        }
    } {
        if frame.len() > max_bytes.saturating_sub(bytes.len()) {
            tracing::warn!("context summary response exceeded {max_bytes}-byte streaming limit");
            return None;
        }
        bytes.extend_from_slice(&frame);
    }
    serde_json::from_slice::<Value>(&bytes).ok()
}

pub(super) async fn request_summary_with_limits(
    endpoint_raw: &str,
    payload: &Value,
    timeout: Duration,
    max_json_bytes: usize,
    max_err_bytes: usize,
) -> Option<String> {
    let endpoint = match validate_summary_endpoint(endpoint_raw) {
        Ok(endpoint) => endpoint,
        Err(reason) => {
            tracing::warn!("ignoring invalid HERMES_CONTEXT_SUMMARY_URL: {reason}");
            return None;
        }
    };
    let client = finalize_summary_client(summary_client_builder(&endpoint, timeout))?;
    let response = client.post(endpoint.url).json(payload).send().await.ok()?;
    let status = response.status();
    if !status.is_success() {
        let snippet = read_error_snippet(response, max_err_bytes).await;
        tracing::warn!("context summary endpoint returned {status}: {snippet}");
        return None;
    }
    let value = read_json_payload_bounded(response, max_json_bytes).await?;
    let summary = value.get("summary").and_then(Value::as_str)?.trim();
    (!summary.is_empty()).then(|| summary.to_string())
}

pub(super) async fn request_summary_from_env(
    removed_messages: &[Value],
    removed_count: usize,
    removed_tokens: u64,
) -> Option<String> {
    let endpoint = std::env::var("HERMES_CONTEXT_SUMMARY_URL").ok()?;
    if endpoint.trim().is_empty() {
        return None;
    }
    let timeout_secs = std::env::var("HERMES_CONTEXT_SUMMARY_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(8)
        .clamp(1, 60);
    let payload = json!({
        "messages": removed_messages,
        "removed_count": removed_count,
        "removed_tokens": removed_tokens,
        "format": "concise-bullets"
    });
    request_summary_with_limits(
        &endpoint,
        &payload,
        Duration::from_secs(timeout_secs),
        MAX_SUMMARY_JSON_BYTES,
        MAX_SUMMARY_ERROR_BYTES,
    )
    .await
}
