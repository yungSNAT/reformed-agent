// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! HTTP URL hygiene, loopback client pinning, and bounded response-body readers
//! shared by the relay connector and gateway platform adapters.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response};
use serde::de::DeserializeOwned;
use url::Url;

/// Maximum response body size for relay token responses and platform HTTP error bodies (64 KiB).
pub(crate) const SMALL_HTTP_BODY_MAX_BYTES: usize = 64 * 1024;

/// Maximum response body size for platform API JSON responses (4 MiB).
#[cfg(any(feature = "telegram", feature = "slack", test))]
pub(crate) const PLATFORM_JSON_MAX_BYTES: usize = 4 * 1024 * 1024;

const LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

/// Reject control characters and empty values before `Url::parse` can strip ASCII
/// tab, carriage return, or line feed characters.
pub(crate) fn reject_control_chars(raw: &str) -> Result<&str, String> {
    if raw.chars().any(char::is_control) {
        return Err("relay URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("relay URL must not be empty".to_string());
    }
    Ok(trimmed)
}

fn raw_authority_has_at(trimmed: &str) -> bool {
    trimmed.split_once(':').is_some_and(|(_, rest)| {
        // Special URL schemes normalise missing or extra authority slashes.
        let rest = rest.trim_start_matches(['/', '\\']);
        let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
        rest[..end].contains('@')
    })
}

/// Reject URLs carrying embedded `username`, `password`, or empty `@` userinfo in authority.
pub(crate) fn ensure_no_url_userinfo(trimmed: &str, url: Url) -> Result<Url, String> {
    if !url.username().is_empty() || url.password().is_some() || raw_authority_has_at(trimmed) {
        return Err("relay URL must not contain embedded userinfo credentials".to_string());
    }
    Ok(url)
}

/// Build a hardened `ClientBuilder` for relay token requests.
///
/// Always disables redirects and applies `timeout`. When `url` targets loopback,
/// bypasses ambient HTTP proxies and pins `localhost` directly to loopback addresses.
pub(crate) fn relay_http_client_builder(url: &Url, timeout: Duration) -> ClientBuilder {
    let builder = Client::builder().timeout(timeout).redirect(Policy::none());
    let Some(host) = url.host().filter(super::is_loopback_relay_host) else {
        return builder;
    };
    let builder = builder.no_proxy();
    match host {
        url::Host::Domain(domain) => builder.resolve_to_addrs(domain, &LOOPBACK_ADDRS),
        _ => builder,
    }
}

pub(crate) fn build_relay_http_client_from_builder(
    builder: ClientBuilder,
) -> Result<Client, String> {
    builder.build().map_err(|err| err.to_string())
}

/// Build a hardened `Client` for a validated relay HTTP endpoint.
pub(crate) fn build_relay_http_client(url: &Url, timeout: Duration) -> Result<Client, String> {
    build_relay_http_client_from_builder(relay_http_client_builder(url, timeout))
}

fn oversize_body_error(max_bytes: usize) -> String {
    format!("response body exceeds maximum size of {max_bytes} bytes")
}

/// Read an HTTP response body into memory while enforcing a hard `max_bytes` cap.
///
/// Fails fast when `Content-Length` exceeds `max_bytes` and aborts streaming before
/// buffering any chunk that would exceed the cap.
pub(crate) async fn read_bounded_bytes(
    mut response: Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return Err(oversize_body_error(max_bytes));
    }
    // Even a larger platform response starts with at most one small body.
    let cap = response
        .content_length()
        .map_or(0, |len| len.min(SMALL_HTTP_BODY_MAX_BYTES as u64) as usize);
    let mut body = Vec::with_capacity(cap);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| err.without_url().to_string())?
    {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(oversize_body_error(max_bytes));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Read an HTTP response body as lossy UTF-8 text within `max_bytes`.
#[cfg(any(feature = "telegram", test))]
pub(crate) async fn read_bounded_text(
    response: Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_bounded_bytes(response, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Read and deserialize a JSON HTTP response body within `max_bytes`.
pub(crate) async fn read_bounded_json<T: DeserializeOwned>(
    response: Response,
    max_bytes: usize,
) -> Result<T, String> {
    let bytes = read_bounded_bytes(response, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|err| err.to_string())
}
