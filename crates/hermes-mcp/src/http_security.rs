//! Shared HTTP endpoint validation, redirect policies, SSRF public-IP pinning,
//! and bounded body readers for `hermes-mcp`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, Response, Url};
use tokio::time::Instant;

use crate::McpError;

pub(crate) const OAUTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const OAUTH_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const OAUTH_TOKEN_MAX_BYTES: usize = 64 * 1024;

pub(crate) const RESOURCE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const RESOURCE_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const RESOURCE_MAX_BYTES: usize = 1024 * 1024;

pub(crate) const DEFAULT_RESOURCE_FETCH_CONFIG: ResourceFetchConfig = ResourceFetchConfig {
    connect_timeout: RESOURCE_CONNECT_TIMEOUT,
    total_timeout: RESOURCE_TOTAL_TIMEOUT,
    max_bytes: RESOURCE_MAX_BYTES,
};

pub(crate) const ERROR_BODY_MAX_BYTES: usize = 64 * 1024;
const MAX_SAME_ORIGIN_REDIRECTS: usize = 10;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceFetchConfig {
    pub(crate) connect_timeout: Duration,
    pub(crate) total_timeout: Duration,
    pub(crate) max_bytes: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResourceReadLimits {
    pub(crate) deadline: Instant,
    pub(crate) max_bytes: usize,
}

#[derive(Debug)]
pub(crate) enum BodyReadError {
    TooLarge { attempted: usize, limit: usize },
    Timeout,
    Transport(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PublicTarget {
    Ip(SocketAddr),
    Domain { host: String, port: u16 },
}

pub(crate) fn authority_has_userinfo(raw: &str, url: &Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return true;
    }
    raw.split_once("://")
        .map(|(_, rest)| &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())])
        .is_some_and(|authority| authority.contains('@'))
}

pub(crate) fn is_loopback_host(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// Validates an administrator-configured HTTP endpoint (transport or OAuth):
/// requires HTTPS, or HTTP solely for exact `localhost` or loopback IPs (`127/8`, `::1`),
/// and rejects embedded URL credentials.
pub(crate) fn validate_configured_http_url(raw: &str, context: &str) -> Result<Url, McpError> {
    let url = Url::parse(raw).map_err(|_| McpError::Config(format!("Invalid {context} URL")))?;
    let Some(host) = url.host_str() else {
        return Err(McpError::Config(format!(
            "{context} URL must include a host"
        )));
    };
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback_host(host));
    if !scheme_ok || authority_has_userinfo(raw, &url) {
        return Err(McpError::Config(format!(
            "{context} requires HTTPS or loopback HTTP without URL credentials"
        )));
    }
    Ok(url)
}

/// Follows up to 10 redirects strictly within the initial URL's origin and
/// refuses any redirect carrying embedded userinfo.
pub(crate) fn same_origin_redirects() -> Policy {
    Policy::custom(|attempt| {
        let same_origin = attempt
            .previous()
            .first()
            .is_some_and(|first| first.origin() == attempt.url().origin());
        let no_userinfo = attempt.url().username().is_empty() && attempt.url().password().is_none();
        if same_origin && no_userinfo && attempt.previous().len() <= MAX_SAME_ORIGIN_REDIRECTS {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

pub(crate) fn build_same_origin_client(connect_timeout: Duration) -> Client {
    Client::builder()
        .redirect(same_origin_redirects())
        .connect_timeout(connect_timeout)
        .build()
        .expect("HTTP client builds as Client::new() does")
}

pub(crate) fn build_no_redirect_client(connect_timeout: Duration) -> Client {
    Client::builder()
        .redirect(Policy::none())
        .connect_timeout(connect_timeout)
        .build()
        .expect("HTTP client builds as Client::new() does")
}

pub(crate) fn is_http_or_https_uri(uri: &str) -> bool {
    uri.split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

pub(crate) fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let non_public = o[0] == 0
        || o[0] == 10
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        || o[0] == 127
        || (o[0] == 169 && o[1] == 254)
        || (o[0] == 172 && (16..=31).contains(&o[1]))
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        || (o[0] == 192 && o[1] == 88 && o[2] == 99)
        || (o[0] == 192 && o[1] == 168)
        || (o[0] == 198 && (18..=19).contains(&o[1]))
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || o[0] >= 224;
    !non_public
}

pub(crate) fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let seg = ip.segments();
    if (seg[0] & 0xe000) != 0x2000 {
        return false;
    }
    let special = (seg[0] == 0x2001 && (seg[1] < 0x0200 || seg[1] == 0x0db8))
        || seg[0] == 0x2002
        || (seg[0] == 0x3fff && seg[1] < 0x1000);
    !special
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_forbidden_domain(domain: &str) -> bool {
    let bare = domain.trim_end_matches('.').to_ascii_lowercase();
    bare.is_empty()
        || bare == "localhost"
        || bare.ends_with(".localhost")
        || bare.ends_with(".local")
        || bare.ends_with(".internal")
        || bare == "metadata.goog"
}

/// Validates a dynamic web resource URI: strictly requires public HTTPS
/// without embedded credentials and rejects local, metadata, or non-public
/// IP literals before any DNS resolution.
pub(crate) fn validate_public_https_url(raw: &str) -> Result<(Url, PublicTarget), McpError> {
    let url =
        Url::parse(raw).map_err(|_| McpError::Forbidden("Invalid dynamic resource URL".into()))?;
    if url.scheme() != "https" || authority_has_userinfo(raw, &url) {
        return Err(McpError::Forbidden(
            "Dynamic web resources require public HTTPS without URL credentials".into(),
        ));
    }
    let raw_host = url.host_str().unwrap_or("");
    let port = url.port_or_known_default().unwrap_or(443);
    let host_unbracketed = raw_host.trim_matches(['[', ']']);
    let target = if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(McpError::Forbidden(
                "Dynamic web resource target IP is not public".into(),
            ));
        }
        PublicTarget::Ip(SocketAddr::new(ip, port))
    } else {
        if is_forbidden_domain(raw_host) {
            return Err(McpError::Forbidden(
                "Dynamic web resource host is not public".into(),
            ));
        }
        PublicTarget::Domain {
            host: raw_host.to_string(),
            port,
        }
    };
    Ok((url, target))
}

pub(crate) fn vet_public_socket_addrs(addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, McpError> {
    if addrs.is_empty() {
        return Err(McpError::Forbidden(
            "Dynamic web resource host resolved to no addresses".into(),
        ));
    }
    if addrs.iter().any(|addr| !is_public_ip(addr.ip())) {
        return Err(McpError::Forbidden(
            "Dynamic web resource host resolved to a non-public address".into(),
        ));
    }
    Ok(addrs)
}

pub(crate) fn remaining_timeout(deadline: Instant) -> Result<Duration, McpError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(McpError::ConnectionError(
            "HTTP request timed out before completion".into(),
        ));
    }
    Ok(deadline.saturating_duration_since(now))
}

pub(crate) async fn system_lookup_host(
    host: String,
    port: u16,
) -> std::io::Result<Vec<SocketAddr>> {
    Ok(tokio::net::lookup_host((host.as_str(), port))
        .await?
        .collect())
}

pub(crate) async fn resolve_public_addrs<F, Fut>(
    host: &str,
    port: u16,
    deadline: Instant,
    resolver: F,
) -> Result<Vec<SocketAddr>, McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let remaining = remaining_timeout(deadline)?;
    let addrs = tokio::time::timeout(remaining, resolver(host.to_string(), port))
        .await
        .map_err(|_| McpError::ConnectionError("Dynamic resource DNS resolution timed out".into()))?
        .map_err(|e| {
            McpError::ConnectionError(format!("Dynamic resource DNS lookup failed: {e}"))
        })?;
    vet_public_socket_addrs(addrs)
}

pub(crate) fn build_pinned_resource_client(
    pin_domain: Option<(&str, &[SocketAddr])>,
    connect_timeout: Duration,
) -> Client {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(connect_timeout);
    if let Some((domain, addrs)) = pin_domain {
        builder = builder.resolve_to_addrs(domain, addrs);
    }
    builder
        .build()
        .expect("HTTP client builds as Client::new() does")
}

pub(crate) async fn prepare_public_resource_client<F, Fut>(
    raw_uri: &str,
    config: ResourceFetchConfig,
    deadline: Instant,
    resolver: F,
) -> Result<(Url, Client), McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let (url, target) = validate_public_https_url(raw_uri)?;
    let pinned = match target {
        PublicTarget::Ip(_) => None,
        PublicTarget::Domain { host, port } => {
            let addrs = resolve_public_addrs(&host, port, deadline, resolver).await?;
            Some((host, addrs))
        }
    };
    let pin_ref = pinned.as_ref().map(|(h, a)| (h.as_str(), a.as_slice()));
    let client = build_pinned_resource_client(pin_ref, config.connect_timeout);
    Ok((url, client))
}

/// Streams a response body chunk-by-chunk under a shared total deadline,
/// checking decoded byte counts before appending any chunk.
pub(crate) async fn read_bounded_body(
    response: &mut Response,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, BodyReadError> {
    let mut bytes = Vec::new();
    loop {
        let chunk = tokio::time::timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| BodyReadError::Timeout)?
            .map_err(|e| BodyReadError::Transport(e.to_string()))?;
        let Some(chunk) = chunk else {
            return Ok(bytes);
        };
        let attempted = bytes.len().saturating_add(chunk.len());
        if attempted > max_bytes {
            return Err(BodyReadError::TooLarge {
                attempted,
                limit: max_bytes,
            });
        }
        bytes.extend_from_slice(&chunk);
    }
}

/// Reads an error response body up to `max_bytes` under `deadline`, falling
/// back to `"unknown error"` if reading fails or exceeds the cap.
pub(crate) async fn read_bounded_error_text(
    response: &mut Response,
    max_bytes: usize,
    deadline: Instant,
) -> String {
    match read_bounded_body(response, max_bytes, deadline).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => "unknown error".to_string(),
    }
}
