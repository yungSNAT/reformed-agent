// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! HTTP client helpers shared by the Skills Hub commands and the ContextLattice
//! status probe.

use hermes_core::AgentError;

/// Parses an endpoint URL and reports whether its host is loopback.
///
/// Plain `http://` stays accepted for any host, because self-hosted services
/// often run without TLS on a LAN or container network. URLs carrying
/// credentials, whitespace, control characters or backslashes are refused.
pub(crate) fn parse_endpoint_url(raw: &str) -> Result<(reqwest::Url, bool), &'static str> {
    let bad = |c: char| c.is_control() || c.is_whitespace() || c == '\\';
    if raw.chars().any(bad) {
        return Err("invalid endpoint URL");
    }
    let mut url = reqwest::Url::parse(raw).map_err(|_| "invalid endpoint URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("endpoint URL must use http or https");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("endpoint URL must not contain credentials");
    }
    if url.host_str() == Some("localhost.") {
        url.set_host(Some("localhost"))
            .map_err(|_| "invalid endpoint URL")?;
    }
    let host = url.host_str().unwrap_or_default();
    let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>();
    let loopback = host == "localhost" || ip.is_ok_and(|ip| ip.to_canonical().is_loopback());
    Ok((url, loopback))
}

/// Builds a client with the given redirect policy and (connect, total) timeouts
/// in seconds. Loopback clients skip proxies and pin `localhost` to loopback.
pub(crate) fn build_http_client(
    redirect: reqwest::redirect::Policy,
    loopback: bool,
    timeouts: (u64, u64),
) -> Result<reqwest::Client, reqwest::Error> {
    let mut b = reqwest::Client::builder()
        .redirect(redirect)
        .connect_timeout(std::time::Duration::from_secs(timeouts.0))
        .timeout(std::time::Duration::from_secs(timeouts.1));
    if loopback {
        let v4 = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let v6 = std::net::SocketAddr::from(([0u16, 0, 0, 0, 0, 0, 0, 1], 0));
        b = b.no_proxy().resolve_to_addrs("localhost", &[v4, v6]);
    }
    b.build()
}

pub(crate) fn map_client_err(err: reqwest::Error) -> AgentError {
    AgentError::Io(format!("HTTP client init failed: {err}"))
}

/// Reads at most `max` body bytes; the flag is true when the body was longer.
pub(crate) async fn read_bounded_body(
    mut resp: reqwest::Response,
    max: usize,
) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let take = chunk.len().min(max.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            return Ok((buf, true));
        }
    }
    Ok((buf, false))
}
