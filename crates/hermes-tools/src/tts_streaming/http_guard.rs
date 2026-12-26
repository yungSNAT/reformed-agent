// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Hardened HTTP endpoint validation, redirect-free client construction, and
//! bounded response body readers shared across `hermes-tools`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response, Url};

use crate::tools::url_safety::authority_ambiguity;
use hermes_core::ToolError;

pub(crate) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_GATEWAY_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

const LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

/// Validated HTTP(S) base endpoint URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedEndpoint {
    pub(crate) url: Url,
    pub(crate) is_loopback_http: bool,
}

fn has_disallowed_url_chars(raw: &str, trimmed: &str) -> bool {
    trimmed.is_empty()
        || raw.chars().any(char::is_control)
        || trimmed.chars().any(|ch| ch.is_whitespace() || ch == '\\')
}

fn is_canonical_loopback_host(host: &str) -> bool {
    host == "127.0.0.1" || host == "[::1]" || host.eq_ignore_ascii_case("localhost")
}

fn raw_host_from_http_url(trimmed: &str) -> &str {
    let after_scheme = trimmed.split_once("://").map_or("", |(_, rest)| rest);
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if let Some(end) = authority.strip_prefix('[').and_then(|rest| rest.find(']')) {
        &authority[..end + 2]
    } else {
        authority
            .split_once(':')
            .map_or(authority, |(host, _)| host)
    }
}

fn validate_scheme_and_host(
    trimmed: &str,
    url: &Url,
    context: &str,
    allow_any_http: bool,
) -> Result<bool, ToolError> {
    match url.scheme() {
        "https" => Ok(false),
        "http" => {
            let raw_host = raw_host_from_http_url(trimmed);
            let canonical = is_canonical_loopback_host(raw_host)
                && url.host_str().is_some_and(is_canonical_loopback_host);
            if !canonical && !allow_any_http {
                return Err(ToolError::ExecutionFailed(format!(
                    "Invalid {context} URL: HTTP is only allowed for canonical loopback hosts (127.0.0.1, [::1], localhost)"
                )));
            }
            Ok(canonical)
        }
        _ => Err(ToolError::ExecutionFailed(format!(
            "Invalid {context} URL: only https:// or http:// is allowed"
        ))),
    }
}

/// Validates a base HTTP endpoint URL for authenticated tool requests.
///
/// Requires `https://` or canonical loopback `http://` (`127.0.0.1`, `[::1]`,
/// or `localhost`), with no embedded userinfo, control characters, backslashes,
/// query strings, or `#fragment` components.
pub(crate) fn validate_endpoint_url(
    raw: &str,
    context: &str,
) -> Result<ValidatedEndpoint, ToolError> {
    validate_endpoint(raw, context, false)
}

/// Like [`validate_endpoint_url`] for a user-configured self-hosted gateway:
/// plain `http://` is accepted for any host. Only canonical loopback hosts
/// are flagged `is_loopback_http`, so every other host keeps normal proxy
/// and DNS handling. All other refusals still apply.
pub(crate) fn validate_gateway_endpoint_url(
    raw: &str,
    context: &str,
) -> Result<ValidatedEndpoint, ToolError> {
    validate_endpoint(raw, context, true)
}

fn validate_endpoint(
    raw: &str,
    context: &str,
    allow_any_http: bool,
) -> Result<ValidatedEndpoint, ToolError> {
    let trimmed = raw.trim();
    if has_disallowed_url_chars(raw, trimmed) {
        return Err(ToolError::ExecutionFailed(format!(
            "Invalid {context} URL: disallowed control, whitespace, or backslash characters"
        )));
    }
    if let Some(reason) = authority_ambiguity(trimmed, false) {
        return Err(ToolError::ExecutionFailed(format!(
            "Invalid {context} URL: {reason}"
        )));
    }
    let url = Url::parse(trimmed)
        .map_err(|_| ToolError::ExecutionFailed(format!("Invalid {context} URL")))?;
    if url.fragment().is_some() || url.query().is_some() {
        return Err(ToolError::ExecutionFailed(format!(
            "Invalid {context} URL: query and fragment components are not allowed"
        )));
    }
    let is_loopback_http = validate_scheme_and_host(trimmed, &url, context, allow_any_http)?;
    Ok(ValidatedEndpoint {
        url,
        is_loopback_http,
    })
}

/// Configures a `reqwest::ClientBuilder` with `Policy::none()`, connect and
/// total timeouts, disabled referer headers, and loopback proxy/DNS pinning
/// when `is_loopback_http` is set.
pub(crate) fn hardened_client_builder(
    is_loopback_http: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> ClientBuilder {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .referer(false);
    if is_loopback_http {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &LOOPBACK_ADDRS);
    }
    builder
}

/// Finalizes a `reqwest::ClientBuilder` into a `Client`.
pub(crate) fn finish_client_builder(builder: ClientBuilder) -> Result<Client, ToolError> {
    builder
        .build()
        .map_err(|err| ToolError::ExecutionFailed(format!("http client: {err}")))
}

/// Builds a hardened `reqwest::Client` for a validated endpoint.
pub(crate) fn build_endpoint_client(
    endpoint: &ValidatedEndpoint,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<Client, ToolError> {
    finish_client_builder(hardened_client_builder(
        endpoint.is_loopback_http,
        connect_timeout,
        request_timeout,
    ))
}

fn response_too_large(context: &str, limit: usize) -> ToolError {
    ToolError::ExecutionFailed(format!(
        "{context}: response body exceeded limit of {limit} bytes"
    ))
}

/// Streams a `reqwest::Response` body up to `max_bytes`, failing immediately
/// when `Content-Length` or accumulated chunks exceed the limit.
pub(crate) async fn read_bounded_bytes(
    mut response: Response,
    max_bytes: usize,
    context: &str,
) -> Result<Vec<u8>, ToolError> {
    if response
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return Err(response_too_large(context, max_bytes));
    }
    let mut out = Vec::new();
    loop {
        let next = response.chunk().await.map_err(|err| {
            ToolError::ExecutionFailed(format!("{context}: {}", err.without_url()))
        })?;
        let Some(chunk) = next else {
            return Ok(out);
        };
        if chunk.len() > max_bytes - out.len() {
            return Err(response_too_large(context, max_bytes));
        }
        out.extend_from_slice(&chunk);
    }
}

/// Streams a UTF-8 (lossy) `reqwest::Response` body up to `max_bytes`,
/// refusing oversized responses.
pub(crate) async fn read_bounded_text(
    response: Response,
    max_bytes: usize,
    context: &str,
) -> Result<String, ToolError> {
    let bytes = read_bounded_bytes(response, max_bytes, context).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Masks every occurrence of a non-empty `secret` in `text`.
#[must_use]
pub(crate) fn redact_secret(text: &str, secret: Option<&str>) -> String {
    match secret.filter(|value| !value.is_empty()) {
        Some(value) => text.replace(value, "[REDACTED]"),
        None => text.to_string(),
    }
}

pub(crate) fn cap_and_redact_error_bytes(
    bytes: &[u8],
    max_bytes: usize,
    secret: Option<&str>,
    mut exceeded: bool,
) -> String {
    let mut text = redact_secret(&String::from_utf8_lossy(bytes), secret);
    if text.len() > max_bytes {
        let cut = text.floor_char_boundary(max_bytes);
        text.truncate(cut);
        exceeded = true;
    }
    if exceeded {
        text.push_str("...[truncated]");
    }
    text
}

/// Keeps a bounded diagnostic for a non-2xx response. An incomplete body can
/// end halfway through an echoed credential, before exact redaction can match.
pub(crate) async fn read_bounded_error_text(
    mut response: Response,
    max_bytes: usize,
    secret: Option<&str>,
) -> String {
    let mut buf = Vec::new();
    loop {
        let chunk = match response.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => return cap_and_redact_error_bytes(&buf, max_bytes, secret, false),
            Err(_) => return "[incomplete response]".to_owned(),
        };
        let remaining = max_bytes - buf.len();
        if chunk.len() > remaining {
            if secret.is_some_and(|value| !value.is_empty()) {
                return "[REDACTED]...[truncated]".to_owned();
            }
            buf.extend_from_slice(&chunk[..remaining]);
            return cap_and_redact_error_bytes(&buf, max_bytes, None, true);
        }
        buf.extend_from_slice(&chunk);
    }
}

#[cfg(test)]
pub(crate) use tests::spawn_raw_http_once;

#[cfg(test)]
#[path = "http_guard_tests.rs"]
mod tests;
