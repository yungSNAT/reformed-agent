// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Shared HTTP client, configured-endpoint validation, and timeout helpers for
//! the Modal terminal backends.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Method, RequestBuilder, Response, Url};
use serde::de::DeserializeOwned;

use hermes_core::AgentError;

pub(crate) const MODAL_API_ROOT: &str = "https://api.modal.com";
const TIMEOUT_BUFFER_SECS: u64 = 10;
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_JSON_BODY_BYTES: usize = 16 * 1024 * 1024;
const LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

pub(crate) fn loopback_client_builder() -> ClientBuilder {
    Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .resolve_to_addrs("localhost", &LOOPBACK_ADDRS)
}

pub(crate) struct ModalRequestSpec<'a> {
    pub(crate) method: Method,
    pub(crate) root: &'a str,
    pub(crate) segments: &'a [&'a str],
    pub(crate) query: &'a [(&'a str, &'a str)],
    pub(crate) bearer: Option<&'a str>,
    pub(crate) timeout: Duration,
}

#[derive(Debug)]
pub(crate) struct ModalHttpClient {
    https: Client,
    loopback: Client,
}

impl ModalHttpClient {
    pub(crate) fn new() -> Self {
        let https = Client::builder()
            .redirect(Policy::none())
            .build()
            .expect("initialise Modal HTTPS client");
        let loopback = loopback_client_builder()
            .build()
            .expect("initialise Modal loopback HTTP client");
        Self { https, loopback }
    }

    pub(crate) fn for_url(&self, url: &Url) -> &Client {
        if url.scheme() == "http" || is_loopback_host(url) {
            &self.loopback
        } else {
            &self.https
        }
    }
}

pub(crate) fn request_timeout(base_secs: u64) -> Duration {
    Duration::from_secs(base_secs.saturating_add(TIMEOUT_BUFFER_SECS))
}

fn is_loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

pub(crate) fn validate_configured_endpoint(url: &Url) -> Result<(), AgentError> {
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback_host(url));
    if !scheme_ok || !url.username().is_empty() || url.password().is_some() {
        return Err(AgentError::Config(
            "Modal endpoint URL must be HTTPS or loopback HTTP without user information".into(),
        ));
    }
    Ok(())
}

fn is_dot_segment(segment: &str) -> bool {
    segment.eq_ignore_ascii_case(".")
        || segment.eq_ignore_ascii_case("..")
        || segment.eq_ignore_ascii_case("%2e")
        || segment.eq_ignore_ascii_case(".%2e")
        || segment.eq_ignore_ascii_case("%2e.")
        || segment.eq_ignore_ascii_case("%2e%2e")
}

pub(crate) fn validate_path_segment(segment: &str) -> Result<(), AgentError> {
    if segment.is_empty()
        || segment.bytes().any(|b| b.is_ascii_control())
        || segment.contains(['/', '\\', '?', '#'])
        || is_dot_segment(segment)
    {
        return Err(AgentError::Config(
            "Invalid Modal endpoint path segment".into(),
        ));
    }
    Ok(())
}

fn validate_raw_root(trimmed: &str) -> Result<(), AgentError> {
    if trimmed.bytes().any(|b| b.is_ascii_control()) || trimmed.contains('\\') {
        return Err(AgentError::Config(
            "Modal endpoint URL must not contain control characters or backslashes".into(),
        ));
    }
    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err(AgentError::Config("Invalid Modal endpoint URL".into()));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(AgentError::Config(
            "Modal endpoint URL must use http:// or https://".into(),
        ));
    }
    let (authority, rest) = match after_scheme.find(['/', '?', '#']) {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(AgentError::Config(
            "Modal endpoint URL requires an explicit authority without user information".into(),
        ));
    }
    let raw_path = rest.split_once(['?', '#']).map_or(rest, |(path, _)| path);
    if raw_path.split('/').any(is_dot_segment) {
        return Err(AgentError::Config(
            "Modal endpoint root URL must not contain dot path segments".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_root_url(raw: &str) -> Result<Url, AgentError> {
    let trimmed = raw.trim();
    validate_raw_root(trimmed)?;
    let url =
        Url::parse(trimmed).map_err(|_| AgentError::Config("Invalid Modal endpoint URL".into()))?;
    validate_configured_endpoint(&url)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(AgentError::Config(
            "Modal endpoint root URL must not include a query or fragment".into(),
        ));
    }
    Ok(url)
}

pub(crate) fn validate_final_url(root: &Url, final_url: &Url) -> Result<(), AgentError> {
    validate_configured_endpoint(final_url)?;
    if final_url.origin() != root.origin() {
        return Err(AgentError::Config(
            "Modal request URL must stay on the configured endpoint origin".into(),
        ));
    }
    Ok(())
}

pub(crate) fn build_endpoint_url(
    root_raw: &str,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<Url, AgentError> {
    let root = validate_root_url(root_raw)?;
    let mut url = root.clone();
    {
        let mut path = url
            .path_segments_mut()
            .expect("validated Modal endpoint URL");
        path.pop_if_empty();
        for segment in segments {
            validate_path_segment(segment)?;
            path.push(segment);
        }
    }
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    validate_final_url(&root, &url)?;
    Ok(url)
}

pub(crate) fn build_request(
    client: &ModalHttpClient,
    spec: &ModalRequestSpec<'_>,
) -> Result<RequestBuilder, AgentError> {
    let url = build_endpoint_url(spec.root, spec.segments, spec.query)?;
    let mut req = client
        .for_url(&url)
        .request(spec.method.clone(), url)
        .timeout(spec.timeout);
    if let Some(token) = spec.bearer {
        req = req.bearer_auth(token);
    }
    Ok(req)
}

fn map_http_error(operation: &str, err: reqwest::Error) -> AgentError {
    if err.is_timeout() {
        AgentError::Timeout(format!("{operation} timed out"))
    } else {
        AgentError::Io(format!("{operation} failed: {err}"))
    }
}

pub(crate) async fn send_request(
    req: RequestBuilder,
    operation: &str,
) -> Result<Response, AgentError> {
    req.send()
        .await
        .map_err(|err| map_http_error(operation, err))
}

enum BoundedReadError {
    Oversized(usize),
    Transport(reqwest::Error),
}

async fn read_bounded_bytes(
    mut resp: Response,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedReadError> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(BoundedReadError::Oversized(max_bytes));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(BoundedReadError::Transport)? {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(BoundedReadError::Oversized(max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The first `max_bytes` of an error body. A longer one is cut, not refused, so
/// that the caller can still report the HTTP status.
async fn read_error_body_with_limit(
    mut resp: Response,
    operation: &str,
    max_bytes: usize,
) -> Result<String, AgentError> {
    let mut body = Vec::new();
    while body.len() < max_bytes {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                let keep = chunk.len().min(max_bytes - body.len());
                body.extend_from_slice(&chunk[..keep]);
            }
            Ok(None) => break,
            Err(err) if err.is_timeout() => return Err(map_http_error(operation, err)),
            Err(_) => return Ok(String::new()),
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

pub(crate) async fn read_error_body(resp: Response, operation: &str) -> Result<String, AgentError> {
    read_error_body_with_limit(resp, operation, MAX_ERROR_BODY_BYTES).await
}

async fn parse_json_with_limit<T: DeserializeOwned>(
    resp: Response,
    operation: &str,
    max_bytes: usize,
) -> Result<T, AgentError> {
    let bytes = match read_bounded_bytes(resp, max_bytes).await {
        Ok(bytes) => bytes,
        Err(BoundedReadError::Oversized(limit)) => {
            return Err(AgentError::Io(format!(
                "{operation} response exceeded {limit} byte limit"
            )));
        }
        Err(BoundedReadError::Transport(err)) => return Err(map_http_error(operation, err)),
    };
    serde_json::from_slice(&bytes)
        .map_err(|err| AgentError::Io(format!("{operation} failed: {err}")))
}

pub(crate) async fn parse_json<T: DeserializeOwned>(
    resp: Response,
    operation: &str,
) -> Result<T, AgentError> {
    parse_json_with_limit(resp, operation, MAX_JSON_BODY_BYTES).await
}

#[cfg(test)]
#[path = "modal_http_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "modal_http_bounds_tests.rs"]
mod bounds_tests;
