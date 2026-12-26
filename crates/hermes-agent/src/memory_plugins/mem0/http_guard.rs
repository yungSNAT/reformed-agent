// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Shared hardened blocking HTTP transport, base URL validation, client
//! pooling, credential redaction, and bounded response reading for memory
//! provider plugins.

use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;

use hermes_core::sync::MutexExt;
use reqwest::blocking::Client;
use reqwest::blocking::ClientBuilder;
use reqwest::blocking::Response;
use reqwest::redirect::Policy;
use reqwest::Method;
use reqwest::Url;
use serde_json::json;
use serde_json::Value;
use url::Origin;

pub(in crate::memory_plugins) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(in crate::memory_plugins) const MAX_JSON_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(in crate::memory_plugins) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(in crate::memory_plugins) const MAX_FILE_CONTENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PARSE_ERROR_PREVIEW_BYTES: usize = 512;
const MAX_CACHED_CLIENTS: usize = 32;

const LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

static POOLED_CLIENTS: OnceLock<Mutex<HashMap<(bool, u64), Client>>> = OnceLock::new();

#[derive(Debug, Clone)]
pub(in crate::memory_plugins) struct ValidatedBaseUrl {
    pub(in crate::memory_plugins) base: String,
    pub(in crate::memory_plugins) origin: Origin,
    pub(in crate::memory_plugins) is_loopback: bool,
}

pub(in crate::memory_plugins) struct JsonRequestSpec<'a> {
    pub(in crate::memory_plugins) label: &'a str,
    pub(in crate::memory_plugins) base_url: &'a str,
    pub(in crate::memory_plugins) method: Method,
    pub(in crate::memory_plugins) path: &'a str,
    pub(in crate::memory_plugins) timeout: Duration,
    pub(in crate::memory_plugins) api_key: Option<&'a str>,
    pub(in crate::memory_plugins) extra_headers: &'a [(&'a str, &'a str)],
    pub(in crate::memory_plugins) query: Option<&'a [(&'a str, String)]>,
    pub(in crate::memory_plugins) body: Option<&'a Value>,
}

fn is_valid_raw_port(port: &str) -> bool {
    if port == "0" {
        return true;
    }
    !port.is_empty()
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn split_bracketed_authority(authority: &str) -> Option<(&str, bool)> {
    let rest = authority.strip_prefix('[')?;
    let (host, after) = rest.split_once(']')?;
    if host.is_empty() || host.contains(['[', ']']) {
        return None;
    }
    if !after.is_empty() {
        let port = after.strip_prefix(':')?;
        if !is_valid_raw_port(port) {
            return None;
        }
    }
    Some((host, true))
}

fn split_raw_authority(authority: &str) -> Option<(&str, bool)> {
    if authority.is_empty() || authority.contains(['@', '%']) {
        return None;
    }
    if authority.starts_with('[') {
        return split_bracketed_authority(authority);
    }
    if authority.contains(['[', ']']) {
        return None;
    }
    if let Some((host, port)) = authority.split_once(':') {
        if host.is_empty() || !is_valid_raw_port(port) {
            return None;
        }
        return Some((host, false));
    }
    Some((authority, false))
}

fn is_canonical_loopback(raw_host: &str, is_bracketed_v6: bool) -> bool {
    if is_bracketed_v6 {
        raw_host == "::1"
    } else {
        raw_host == "127.0.0.1" || raw_host.eq_ignore_ascii_case("localhost")
    }
}

fn has_disallowed_chars(raw: &str, trimmed: &str) -> bool {
    trimmed.is_empty()
        || raw.chars().any(char::is_control)
        || trimmed.chars().any(|c| c.is_whitespace() || c == '\\')
}

fn parse_scheme<'a>(trimmed: &'a str, label: &str) -> Result<(bool, &'a str), String> {
    let Some((scheme, after)) = trimmed.split_once("://") else {
        return Err(format!(
            "Invalid {label} base URL: must use http:// or https://"
        ));
    };
    if scheme.eq_ignore_ascii_case("https") {
        Ok((true, after))
    } else if scheme.eq_ignore_ascii_case("http") {
        Ok((false, after))
    } else {
        Err(format!(
            "Invalid {label} base URL: unsupported scheme '{scheme}'"
        ))
    }
}

pub(in crate::memory_plugins) fn validate_base_url(
    raw: &str,
    label: &str,
) -> Result<ValidatedBaseUrl, String> {
    let trimmed = raw.trim();
    if has_disallowed_chars(raw, trimmed) {
        return Err(format!(
            "Invalid {label} base URL: empty or contains control, whitespace, or backslash characters"
        ));
    }
    let (is_https, after_scheme) = parse_scheme(trimmed, label)?;
    if after_scheme.contains(['?', '#']) {
        return Err(format!(
            "Invalid {label} base URL: query and fragment components are not allowed"
        ));
    }
    let authority = after_scheme
        .split_once('/')
        .map_or(after_scheme, |(auth, _)| auth);
    let Some((raw_host, is_v6)) = split_raw_authority(authority) else {
        return Err(format!(
            "Invalid {label} base URL: invalid host or embedded userinfo"
        ));
    };
    let is_loopback = is_canonical_loopback(raw_host, is_v6);
    if !is_https && !is_loopback {
        return Err(format!(
            "Invalid {label} base URL: plain http:// is allowed only for 127.0.0.1, [::1], or localhost"
        ));
    }
    let url = Url::parse(trimmed).map_err(|e| format!("Invalid {label} base URL: {e}"))?;
    Ok(ValidatedBaseUrl {
        base: url.as_str().trim_end_matches('/').to_string(),
        origin: url.origin(),
        is_loopback,
    })
}

pub(in crate::memory_plugins) fn join_base_and_path(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

pub(in crate::memory_plugins) fn build_request_url(
    validated: &ValidatedBaseUrl,
    path: &str,
    label: &str,
) -> Result<Url, String> {
    if path
        .chars()
        .any(|c| c.is_control() || c == '\\' || c == '#')
    {
        return Err(format!("Invalid {label} request path"));
    }
    let joined = join_base_and_path(&validated.base, path);
    let url = Url::parse(&joined).map_err(|e| format!("Invalid {label} request URL: {e}"))?;
    if url.origin() != validated.origin {
        return Err(format!("Invalid {label} request URL: origin mismatch"));
    }
    Ok(url)
}

pub(in crate::memory_plugins) fn sanitize_timeout_secs(secs: f64) -> Duration {
    let clamped = if secs.is_finite() {
        secs.clamp(1.0, 60.0)
    } else {
        10.0
    };
    Duration::from_secs_f64(clamped)
}

fn client_builder(is_loopback: bool, request_timeout: Duration) -> ClientBuilder {
    let connect_timeout = request_timeout.min(DEFAULT_CONNECT_TIMEOUT);
    let mut builder = Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(Policy::none())
        .referer(false);
    if is_loopback {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &LOOPBACK_ADDRS);
    }
    builder
}

pub(super) fn build_client_from_builder(
    builder: ClientBuilder,
    label: &str,
) -> Result<Client, String> {
    builder
        .build()
        .map_err(|e| format!("{label} HTTP client build failed: {e}"))
}

pub(super) fn pooled_client_in<F>(
    cache: &Mutex<HashMap<(bool, u64), Client>>,
    key: (bool, u64),
    max_entries: usize,
    build: F,
) -> Result<Client, String>
where
    F: FnOnce() -> Result<Client, String>,
{
    if let Some(existing) = cache.lock_or_recover().get(&key).cloned() {
        return Ok(existing);
    }
    let built = build()?;
    let mut guard = cache.lock_or_recover();
    if guard.len() >= max_entries {
        guard.clear();
    }
    Ok(guard.entry(key).or_insert(built).clone())
}

pub(in crate::memory_plugins) fn pooled_client(
    is_loopback: bool,
    request_timeout: Duration,
    label: &str,
) -> Result<Client, String> {
    let timeout_ms = u64::try_from(request_timeout.as_millis()).unwrap_or(u64::MAX);
    let cache = POOLED_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    pooled_client_in(cache, (is_loopback, timeout_ms), MAX_CACHED_CLIENTS, || {
        build_client_from_builder(client_builder(is_loopback, request_timeout), label)
    })
}

fn redact_prefix_token(mut input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    while let Some(start) = input
        .as_bytes()
        .windows(prefix.len())
        .position(|window| window.eq_ignore_ascii_case(prefix.as_bytes()))
    {
        let (before, matched) = input.split_at(start);
        let (label, rest) = matched.split_at(prefix.len());
        out.push_str(before);
        out.push_str(label);
        let trimmed = rest.trim_start_matches([' ', '\t']);
        let ws_len = rest.len() - trimmed.len();
        out.push_str(&rest[..ws_len]);
        let tok_len = trimmed
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';'))
            .unwrap_or(trimmed.len());
        out.push_str("[REDACTED]");
        input = &trimmed[tok_len..];
    }
    out.push_str(input);
    out
}

pub(in crate::memory_plugins) fn redact_credentials(text: &str, secret: Option<&str>) -> String {
    let mut out = redact_prefix_token(text, "bearer ");
    out = redact_prefix_token(&out, "x-api-key:");
    if let Some(raw) = secret.map(str::trim).filter(|s| !s.is_empty()) {
        let stripped = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
        out = out.replace(stripped, "[REDACTED]");
        out = out.replace(raw, "[REDACTED]");
    }
    out
}

pub(super) fn truncate_utf8_preview(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let end = text.floor_char_boundary(max_bytes);
    format!("{}...[truncated]", &text[..end])
}

pub(in crate::memory_plugins) fn format_transport_error(
    context: &str,
    err: reqwest::Error,
    secret: Option<&str>,
) -> String {
    let detail = redact_credentials(&err.without_url().to_string(), secret);
    format!("{context}: {detail}")
}

pub(in crate::memory_plugins) fn read_bounded_reader<R: Read>(
    reader: R,
    declared_len: Option<u64>,
    max_bytes: usize,
    context: &str,
    source: &str,
) -> Result<Vec<u8>, String> {
    if declared_len.is_some_and(|len| len > max_bytes as u64) {
        return Err(format!(
            "{context}: {source} exceeded maximum size of {max_bytes} bytes"
        ));
    }
    let limit = (max_bytes as u64).saturating_add(1);
    let mut body = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut body)
        .map_err(|e| format!("{context}: failed to read {source} body: {e}"))?;
    if body.len() > max_bytes {
        return Err(format!(
            "{context}: {source} exceeded maximum size of {max_bytes} bytes"
        ));
    }
    Ok(body)
}

pub(in crate::memory_plugins) fn read_bounded_response(
    resp: Response,
    max_bytes: usize,
    context: &str,
) -> Result<Vec<u8>, String> {
    let declared = resp.content_length();
    read_bounded_reader(resp, declared, max_bytes, context, "response")
}

pub(in crate::memory_plugins) fn read_bounded_error_reader<R: Read>(
    reader: R,
    max_bytes: usize,
    secret: Option<&str>,
) -> String {
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    if reader.take(limit).read_to_end(&mut buf).is_err() {
        return "[incomplete response]".to_string();
    }
    let truncated = buf.len() > max_bytes;
    if truncated {
        // The limit can split a raw key, so exact replacements cannot protect a partial body.
        if secret.is_some() {
            return "[REDACTED]...[truncated]".to_string();
        }
        buf.truncate(max_bytes);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str("...[truncated]");
    }
    redact_credentials(&text, secret)
}

pub(in crate::memory_plugins) fn parse_json_body(
    bytes: &[u8],
    label: &str,
    empty_as_object: bool,
    secret: Option<&str>,
) -> Result<Value, String> {
    if empty_as_object && bytes.trim_ascii().is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice::<Value>(bytes).map_err(|e| {
        let body_text = String::from_utf8_lossy(bytes);
        let redacted = redact_credentials(&body_text, secret);
        let preview = truncate_utf8_preview(&redacted, MAX_PARSE_ERROR_PREVIEW_BYTES);
        format!("{label} response parse error: {e}; body={preview}")
    })
}

pub(in crate::memory_plugins) fn read_bounded_json(
    resp: Response,
    max_bytes: usize,
    label: &str,
    empty_as_object: bool,
    secret: Option<&str>,
) -> Result<Value, String> {
    let bytes = read_bounded_response(resp, max_bytes, label)?;
    parse_json_body(&bytes, label, empty_as_object, secret)
}

fn handle_json_response(resp: Response, spec: &JsonRequestSpec<'_>) -> Result<Value, String> {
    let status = resp.status();
    if status.is_redirection() {
        return Err(format!(
            "{} request {} rejected redirect {}",
            spec.label, spec.method, status
        ));
    }
    if !status.is_success() {
        let body_text = read_bounded_error_reader(resp, MAX_ERROR_BODY_BYTES, spec.api_key);
        return Err(format!(
            "{} request {} returned {}: {}",
            spec.label, spec.method, status, body_text
        ));
    }
    read_bounded_json(
        resp,
        MAX_JSON_RESPONSE_BYTES,
        spec.label,
        true,
        spec.api_key,
    )
}

fn build_json_request(
    client: &Client,
    url: Url,
    spec: &JsonRequestSpec<'_>,
) -> reqwest::blocking::RequestBuilder {
    let mut req = client
        .request(spec.method.clone(), url)
        // The client timeout alone resets on each blocking body read.
        .timeout(spec.timeout)
        .header("Content-Type", "application/json");
    if let Some(key) = spec.api_key {
        req = req
            .header("Authorization", format!("Bearer {key}"))
            .header("X-API-Key", key);
    }
    for (name, value) in spec.extra_headers {
        req = req.header(*name, *value);
    }
    if let Some(items) = spec.query {
        req = req.query(items);
    }
    if let Some(json_body) = spec.body {
        req = req.json(json_body);
    }
    req
}

pub(in crate::memory_plugins) fn send_json_request(
    spec: &JsonRequestSpec<'_>,
) -> Result<Value, String> {
    let validated = validate_base_url(spec.base_url, spec.label)?;
    let url = build_request_url(&validated, spec.path, spec.label)?;
    let client = pooled_client(validated.is_loopback, spec.timeout, spec.label)?;
    let req = build_json_request(&client, url, spec);
    let resp = req.send().map_err(|e| {
        format_transport_error(
            &format!("{} request {} failed", spec.label, spec.method),
            e,
            spec.api_key,
        )
    })?;
    handle_json_response(resp, spec)
}

#[cfg(test)]
#[test]
fn memory_json_request_sets_a_total_deadline() {
    let spec = JsonRequestSpec {
        label: "test",
        base_url: "http://127.0.0.1:9",
        method: Method::GET,
        path: "/",
        timeout: Duration::from_millis(123),
        api_key: None,
        extra_headers: &[],
        query: None,
        body: None,
    };
    let url = Url::parse(spec.base_url).unwrap();
    let request = build_json_request(&Client::new(), url, &spec)
        .build()
        .unwrap();
    assert_eq!(request.timeout(), Some(&spec.timeout));
}
