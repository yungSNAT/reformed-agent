// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use reqwest::Url;

use super::AuthHttpError;

/// Validated HTTP(S) endpoint with pre-parsed canonical host/loopback metadata.
#[derive(Clone)]
pub struct ValidatedHttpEndpoint {
    url: Url,
    loopback: bool,
    pin_localhost: Option<u16>,
    pinned_addrs: Vec<SocketAddr>,
}

impl fmt::Debug for ValidatedHttpEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedHttpEndpoint")
            .field("scheme", &self.url.scheme())
            .field("host", &self.host_str())
            .field("port", &self.port_or_known_default())
            .field("path", &self.url.path())
            .field("loopback", &self.loopback)
            .finish()
    }
}

impl ValidatedHttpEndpoint {
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }

    pub fn is_https(&self) -> bool {
        self.url.scheme() == "https"
    }

    pub fn is_loopback(&self) -> bool {
        self.loopback
    }

    pub(crate) fn pinned_localhost_port(&self) -> Option<u16> {
        self.pin_localhost
    }

    pub(crate) fn with_pinned_addrs(mut self, addrs: Vec<SocketAddr>) -> Self {
        self.pinned_addrs = addrs;
        self
    }

    pub(crate) fn pinned_addrs(&self) -> &[SocketAddr] {
        &self.pinned_addrs
    }

    pub fn host_str(&self) -> &str {
        self.url.host_str().unwrap_or("")
    }

    pub fn port_or_known_default(&self) -> u16 {
        self.url.port_or_known_default().unwrap_or(443)
    }

    pub fn origin_key(&self) -> (&str, String, u16) {
        (
            self.url.scheme(),
            self.host_str().to_ascii_lowercase(),
            self.port_or_known_default(),
        )
    }
}

fn has_control_or_backslash(raw: &str) -> bool {
    raw.bytes().any(|b| b < 0x20 || b == 0x7f || b == b'\\')
}

fn split_raw_authority(rest: &str) -> Result<(&str, &str), AuthHttpError> {
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        return Err(AuthHttpError::InvalidUrl("empty authority"));
    }
    if authority
        .bytes()
        .any(|b| matches!(b, b'@' | b'%' | b' ' | b'\t'))
    {
        return Err(AuthHttpError::InvalidUrl(
            "forbidden character in authority",
        ));
    }
    Ok((authority, &rest[end..]))
}

fn split_host_and_port(authority: &str) -> Result<(&str, Option<u16>), AuthHttpError> {
    let (host, port_str) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or(AuthHttpError::InvalidUrl("unterminated IPv6 host"))?;
        let host = &authority[..=close];
        let rem = &authority[close + 1..];
        let port = match rem.strip_prefix(':') {
            Some(p) => Some(p),
            None if rem.is_empty() => None,
            None => return Err(AuthHttpError::InvalidUrl("unexpected suffix after IPv6")),
        };
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err(AuthHttpError::InvalidUrl("empty host"));
    }
    let port = match port_str {
        None => None,
        Some(p) => Some(parse_canonical_port(p)?),
    };
    Ok((host, port))
}

fn parse_canonical_port(raw: &str) -> Result<u16, AuthHttpError> {
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AuthHttpError::InvalidUrl("invalid port"));
    }
    raw.parse::<u16>()
        .map_err(|_| AuthHttpError::InvalidUrl("port out of range"))
}

fn classify_canonical_host(
    raw_host: &str,
    parsed_host: &str,
    port: u16,
) -> Result<(bool, Option<u16>), AuthHttpError> {
    let lowered = raw_host.to_ascii_lowercase();
    if lowered != parsed_host {
        return Err(AuthHttpError::InvalidUrl("non-canonical host"));
    }
    if lowered == "localhost" {
        return Ok((true, Some(port)));
    }
    if let Ok(ip) = lowered.trim_matches(['[', ']']).parse::<Ipv6Addr>() {
        let embedded_special = ip
            .to_ipv4()
            .is_some_and(|v4| v4.is_loopback() || v4.is_unspecified());
        if ip.is_unspecified() || embedded_special {
            return Err(AuthHttpError::InvalidUrl("disallowed IPv6 address"));
        }
        return Ok((ip.is_loopback(), None));
    }
    if let Ok(ip) = lowered.parse::<Ipv4Addr>() {
        if ip.is_unspecified() || (ip.is_loopback() && lowered != "127.0.0.1") {
            return Err(AuthHttpError::InvalidUrl("disallowed IPv4 address"));
        }
        return Ok((ip.is_loopback(), None));
    }
    if lowered.ends_with('.') || lowered.contains("..") {
        return Err(AuthHttpError::InvalidUrl("invalid hostname syntax"));
    }
    Ok((false, None))
}

const METADATA_IPV6: [std::net::Ipv6Addr; 3] = [
    std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254),
    std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0023),
    std::net::Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254),
];

/// Judges the raw and parsed host of a local provider's URL: whether it is
/// loopback, or `None` to refuse it.
type LocalHostRule = fn(&str, &str) -> Option<bool>;

/// Only explicitly local catalogue providers may use a private LAN over HTTP.
pub(crate) fn validate_local_catalog_url(
    raw: &str,
) -> Result<ValidatedHttpEndpoint, AuthHttpError> {
    validate_endpoint(raw, false, Some(local_catalog_host))
}

/// A base URL the user set for their own server may name any host over HTTP.
/// The caller must still refuse cloud metadata hosts, which can need a lookup.
pub(crate) fn validate_local_override_url(
    raw: &str,
) -> Result<ValidatedHttpEndpoint, AuthHttpError> {
    validate_endpoint(raw, false, Some(local_override_host))
}

fn local_override_host(_raw: &str, host: &str) -> Option<bool> {
    let bare = host.trim_matches(['[', ']']);
    let blocked = match bare.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_unicast_link_local()
                || METADATA_IPV6.contains(&ip)
                || ip.to_ipv4().is_some_and(|v4| v4.is_link_local())
        }
        Err(_) => false,
    };
    (!blocked).then(|| local_catalog_host(host, host) == Some(true))
}

fn local_catalog_host(raw: &str, host: &str) -> Option<bool> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if !raw.eq_ignore_ascii_case(host) {
        // URL serialisation rewrites IPv4-mapped IPv6 addresses in hexadecimal.
        raw.strip_prefix('[')?
            .strip_suffix(']')?
            .parse::<Ipv6Addr>()
            .ok()
            .filter(|ip| bare.parse::<Ipv6Addr>().ok() == Some(*ip))?;
    }
    match bare.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) if ip.is_private() => Some(false),
        Ok(std::net::IpAddr::V4(ip)) if ip.is_loopback() => Some(true),
        Ok(std::net::IpAddr::V6(ip))
            if ip.is_loopback() || ip.to_ipv4().is_some_and(|v4| v4.is_loopback()) =>
        {
            Some(true)
        }
        Ok(std::net::IpAddr::V6(ip))
            if (ip.segments()[0] & 0xfe00) == 0xfc00 && !METADATA_IPV6.contains(&ip) =>
        {
            Some(false)
        }
        Err(_) if host == "localhost." => Some(true),
        Err(_) if matches!(host, "ollama" | "host.docker.internal") => Some(false),
        Err(_)
            if host
                .trim_end_matches('.')
                .strip_suffix(".local")
                .is_some_and(|prefix| !prefix.is_empty())
                && !host.contains("..") =>
        {
            Some(false)
        }
        _ => None,
    }
}

/// Validates a raw HTTP(S) URL before trimming, parsing, or joining.
pub fn validate_http_url(
    raw: &str,
    allow_query: bool,
) -> Result<ValidatedHttpEndpoint, AuthHttpError> {
    validate_endpoint(raw, allow_query, None)
}

fn validate_endpoint(
    raw: &str,
    allow_query: bool,
    local_host: Option<LocalHostRule>,
) -> Result<ValidatedHttpEndpoint, AuthHttpError> {
    if raw.is_empty() || raw.trim() != raw || has_control_or_backslash(raw) {
        return Err(AuthHttpError::InvalidUrl("whitespace or control character"));
    }
    let (is_https, rest) = if let Some(r) = raw.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = raw.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(AuthHttpError::InvalidUrl("unsupported scheme"));
    };
    let (authority, tail) = split_raw_authority(rest)?;
    if tail.contains('#') {
        return Err(AuthHttpError::InvalidUrl("fragment not allowed"));
    }
    if !allow_query && tail.contains('?') {
        return Err(AuthHttpError::InvalidUrl("query not allowed"));
    }
    let raw_path = tail.split_once('?').map_or(tail, |(p, _)| p);
    if raw_path.contains('%') {
        return Err(AuthHttpError::InvalidUrl(
            "percent-encoded path not allowed",
        ));
    }
    let (raw_host, raw_port) = split_host_and_port(authority)?;
    let url = Url::parse(raw).map_err(|_| AuthHttpError::InvalidUrl("malformed URL"))?;
    let parsed_host = url.host_str().unwrap_or("");
    let default_port = if is_https { 443 } else { 80 };
    let port = raw_port.unwrap_or(default_port);
    if let Some(rule) = local_host.filter(|_| parsed_host != "localhost") {
        let loopback = rule(raw_host, parsed_host).ok_or(AuthHttpError::InvalidUrl(
            "host not allowed for a local provider",
        ))?;
        let pin_localhost = (parsed_host == "localhost.").then_some(port);
        return Ok(ValidatedHttpEndpoint {
            url,
            loopback,
            pin_localhost,
            pinned_addrs: Vec::new(),
        });
    }
    let (loopback, pin_localhost) = classify_canonical_host(raw_host, parsed_host, port)?;
    if !is_https && !loopback {
        return Err(AuthHttpError::InvalidUrl("plain HTTP requires loopback"));
    }
    Ok(ValidatedHttpEndpoint {
        url,
        loopback,
        pin_localhost,
        pinned_addrs: Vec::new(),
    })
}

/// Validates a raw `host[:port]` authority and promotes it to an `https://` endpoint.
pub fn validate_https_host(raw: &str) -> Result<ValidatedHttpEndpoint, AuthHttpError> {
    if raw.is_empty()
        || raw.trim() != raw
        || has_control_or_backslash(raw)
        || raw.contains(['/', '?', '#', '@', '%'])
    {
        return Err(AuthHttpError::InvalidHost("malformed host"));
    }
    let candidate = format!("https://{raw}");
    validate_http_url(&candidate, false).map_err(|_| AuthHttpError::InvalidHost("invalid host"))
}

/// Validates a raw relative endpoint path before joining onto a base URL.
pub fn validate_relative_path(raw: &str) -> Result<String, AuthHttpError> {
    if raw.is_empty()
        || raw.trim() != raw
        || has_control_or_backslash(raw)
        || raw.contains(['?', '#', '@', '%'])
        || raw.contains("://")
        || raw.contains("//")
    {
        return Err(AuthHttpError::InvalidPath("disallowed path syntax"));
    }
    let normalized = raw.strip_prefix('/').unwrap_or(raw);
    if normalized.is_empty() {
        return Err(AuthHttpError::InvalidPath("empty path"));
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(AuthHttpError::InvalidPath("invalid path segment"));
        }
    }
    Ok(format!("/{normalized}"))
}

/// Joins a validated relative path and optional query parameters onto a validated base endpoint.
pub fn join_endpoint_path(
    base: &ValidatedHttpEndpoint,
    rel_path: &str,
    query: &[(&str, &str)],
) -> Result<ValidatedHttpEndpoint, AuthHttpError> {
    let suffix = validate_relative_path(rel_path)?;
    let mut url = base.url.clone();
    let prefix = url.path().trim_end_matches('/');
    let joined_path = format!("{prefix}{suffix}");
    url.set_path(&joined_path);
    url.set_query(None);
    if !query.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (k, v) in query {
            pairs.append_pair(k, v);
        }
    }
    Ok(ValidatedHttpEndpoint {
        url,
        loopback: base.loopback,
        pin_localhost: base.pin_localhost,
        pinned_addrs: base.pinned_addrs.clone(),
    })
}

/// Checks whether `host` equals `pattern` (or is a subdomain when `pattern` starts with `.`).
pub fn host_matches_allowlist(host: &str, allowed: &[&str]) -> bool {
    let host = host.to_ascii_lowercase();
    allowed.iter().any(|pattern| {
        if let Some(suffix) = pattern.strip_prefix('.') {
            host.len() > suffix.len() + 1 && host.ends_with(pattern)
        } else {
            host == *pattern
        }
    })
}

/// Validates a URL before printing or rendering it to the user's terminal.
pub fn validate_display_url(
    raw: &str,
    allowed_https_hosts: &[&str],
    allowed_origin: Option<&ValidatedHttpEndpoint>,
) -> Result<String, AuthHttpError> {
    let endpoint = validate_http_url(raw, true)?;
    if allowed_origin.is_some_and(|origin| endpoint.origin_key() == origin.origin_key()) {
        return Ok(endpoint.as_str().to_string());
    }
    if endpoint.is_https() && host_matches_allowlist(endpoint.host_str(), allowed_https_hosts) {
        return Ok(endpoint.as_str().to_string());
    }
    Err(AuthHttpError::InvalidUrl("untrusted display destination"))
}

/// Validates non-empty single-token terminal text (user codes, task IDs, QR tokens)
/// using strictly visible ASCII (`0x21..=0x7e`), rejecting controls, spaces, and bidi overrides.
pub fn validate_terminal_text(
    raw: &str,
    field: &'static str,
    max_len: usize,
) -> Result<(), AuthHttpError> {
    if raw.is_empty() || raw.len() > max_len || raw.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(AuthHttpError::InvalidText(field));
    }
    Ok(())
}
