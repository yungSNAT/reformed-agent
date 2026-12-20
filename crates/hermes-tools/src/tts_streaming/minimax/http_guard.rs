//! Endpoint validation, hardened HTTP client construction, bounded body reads,
//! and credential redaction for the MiniMax TTS backend.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response, Url};
use url::Host;

use hermes_core::ToolError;

const MINIMAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MINIMAX_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const MAX_SUCCESS_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_ERROR_RESPONSE_BYTES: usize = 64 * 1024;
const ERROR_DETAIL_CHARS: usize = 500;

const REDACTED_MARKER: &str = "[REDACTED]";
const LOCALHOST_SOCKET_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ValidatedEndpoint {
    pub(super) url: String,
    pub(super) is_loopback: bool,
}

fn contains_forbidden_characters(raw: &str, trimmed: &str) -> bool {
    trimmed.is_empty()
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.contains('#')
}

fn split_raw_authority(trimmed: &str) -> Result<(&str, &str), String> {
    let Some((scheme, remainder)) = trimmed.split_once("://") else {
        return Err("Invalid MiniMax base URL: expected https:// or loopback http://".into());
    };
    let authority = remainder.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(
            "Invalid MiniMax base URL: host is required and embedded credentials are forbidden"
                .into(),
        );
    }
    Ok((scheme, authority))
}

fn extract_raw_host(authority: &str) -> &str {
    if let Some(close) = authority.strip_prefix('[').and_then(|rest| rest.find(']')) {
        &authority[..=close + 1]
    } else {
        authority.split(':').next().unwrap_or("")
    }
}

fn is_canonical_loopback(raw_host: &str, host: Host<&str>) -> bool {
    match host {
        Host::Ipv4(addr) => addr == Ipv4Addr::LOCALHOST && raw_host == "127.0.0.1",
        Host::Ipv6(addr) => addr == Ipv6Addr::LOCALHOST && raw_host == "[::1]",
        Host::Domain(name) => {
            name.eq_ignore_ascii_case("localhost") && raw_host.eq_ignore_ascii_case("localhost")
        }
    }
}

pub(super) fn validate_minimax_base_url(raw: &str) -> Result<ValidatedEndpoint, String> {
    let trimmed = raw.trim();
    if contains_forbidden_characters(raw, trimmed) {
        return Err(
            "Invalid MiniMax base URL: control characters, whitespace, backslashes, and fragments are forbidden"
                .into(),
        );
    }
    let (scheme, authority) = split_raw_authority(trimmed)?;
    let is_https = scheme.eq_ignore_ascii_case("https");
    let is_http = scheme.eq_ignore_ascii_case("http");
    if !is_https && !is_http {
        return Err(format!(
            "Invalid MiniMax base URL scheme '{scheme}': only https:// or loopback http:// is allowed"
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|err| format!("Invalid MiniMax base URL: {err}"))?;
    let raw_host = extract_raw_host(authority);
    let is_loopback = parsed
        .host()
        .is_some_and(|host| is_canonical_loopback(raw_host, host));
    if is_http && !is_loopback {
        return Err(
            "Invalid MiniMax base URL: remote http:// is not allowed; use https:// or loopback http:// (127.0.0.1, [::1], localhost)"
                .into(),
        );
    }
    Ok(ValidatedEndpoint {
        url: parsed.as_str().to_string(),
        is_loopback,
    })
}

pub(super) fn finalize_minimax_client(builder: ClientBuilder) -> Result<Client, String> {
    builder
        .build()
        .map_err(|err| format!("MiniMax HTTP client build failed: {err}"))
}

pub(super) fn build_minimax_client(
    builder: ClientBuilder,
    is_loopback: bool,
) -> Result<Client, String> {
    let mut builder = builder
        .redirect(Policy::none())
        .connect_timeout(MINIMAX_CONNECT_TIMEOUT)
        .timeout(MINIMAX_REQUEST_TIMEOUT)
        .referer(false);
    if is_loopback {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &LOCALHOST_SOCKET_ADDRS);
    }
    finalize_minimax_client(builder)
}

fn is_bearer_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric()
}

fn is_token_terminator(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'"' | b'\'' | b',' | b';' | b'}' | b')')
}

fn redact_bearer_tokens(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(rel) = lower[cursor..].find("bearer") {
        let start = cursor + rel;
        let after_kw = start + 6;
        let ws_len = bytes[after_kw..]
            .iter()
            .take_while(|byte| matches!(byte, b' ' | b'\t'))
            .count();
        if ws_len == 0 || !is_bearer_boundary(bytes, start) {
            out.push_str(&input[cursor..after_kw]);
            cursor = after_kw;
            continue;
        }
        let tok_start = after_kw + ws_len;
        let tok_len = bytes[tok_start..]
            .iter()
            .take_while(|byte| !is_token_terminator(**byte))
            .count();
        out.push_str(&input[cursor..tok_start]);
        if tok_len > 0 {
            out.push_str(REDACTED_MARKER);
        }
        cursor = tok_start + tok_len;
    }
    out.push_str(&input[cursor..]);
    out
}

pub(super) fn redact_secret(text: &str, api_key: &str) -> String {
    let masked = if api_key.is_empty() {
        text.to_string()
    } else {
        text.replace(api_key, REDACTED_MARKER)
    };
    redact_bearer_tokens(&masked)
}

pub(super) async fn read_bounded_success_body(
    mut resp: Response,
    max_bytes: usize,
    api_key: &str,
) -> Result<Vec<u8>, ToolError> {
    if resp
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return Err(ToolError::ExecutionFailed(format!(
            "MiniMax response exceeded {max_bytes} byte limit"
        )));
    }
    let mut payload = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|err| {
        let detail = redact_secret(&err.to_string(), api_key);
        ToolError::ExecutionFailed(format!("MiniMax response read failed: {detail}"))
    })? {
        if chunk.len() > max_bytes.saturating_sub(payload.len()) {
            return Err(ToolError::ExecutionFailed(format!(
                "MiniMax response exceeded {max_bytes} byte limit"
            )));
        }
        payload.extend_from_slice(&chunk);
    }
    Ok(payload)
}

pub(super) async fn read_bounded_error_detail(
    mut resp: Response,
    max_bytes: usize,
    api_key: &str,
) -> String {
    if resp
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return format!("error body exceeded {max_bytes} byte limit");
    }
    let char_budget = (ERROR_DETAIL_CHARS * 4)
        .saturating_add((ERROR_DETAIL_CHARS / 10).saturating_mul(api_key.len()))
        .min(max_bytes);
    let mut raw = Vec::new();
    while raw.len() < char_budget {
        let Ok(Some(chunk)) = resp.chunk().await else {
            break;
        };
        let remaining = char_budget - raw.len();
        raw.extend_from_slice(&chunk[..remaining.min(chunk.len())]);
    }
    let text = String::from_utf8_lossy(&raw);
    redact_secret(&text, api_key)
        .chars()
        .take(ERROR_DETAIL_CHARS)
        .collect()
}
