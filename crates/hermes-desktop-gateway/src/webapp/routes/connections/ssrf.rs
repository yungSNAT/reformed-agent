// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! URL normalisation, SSRF address filtering, and listener self-dial guards for gateway relays.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use axum::http::{header, HeaderMap};

use super::{refused, StoreError, CONNECT_TIMEOUT};
use crate::webapp::settings::parse_nonzero_port;

fn has_valid_scheme(raw: &str) -> bool {
    raw.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    })
}

fn validate_parsed_url(url: &url::Url) -> Result<(), StoreError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(refused(format!(
            "Remote gateway URL must be http:// or https://, got {}:",
            url.scheme()
        )));
    }
    // An `http` or `https` URL always has a host: the parser refuses one without.
    if !url.username().is_empty() || url.password().is_some() {
        return Err(refused(
            "Remote gateway URL must not hold a user name or password; save the session token instead.",
        ));
    }
    if let Some(ip) = literal_ip(url) {
        judge_address(ip, true)
            .map_err(|reason| refused(format!("Remote gateway URL is refused: {reason}.")))?;
    }
    Ok(())
}

/// Upstream's `normalizeRemoteBaseUrl`, refusing a user name or password in the URL.
pub(crate) fn normalize_url(raw: &str) -> Result<url::Url, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(refused("Remote gateway URL is required."));
    }
    let with_scheme = if has_valid_scheme(trimmed) {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    };
    let mut url = url::Url::parse(&with_scheme)
        .map_err(|_| refused("Remote gateway URL is not valid: Invalid URL"))?;
    validate_parsed_url(&url)?;
    url.set_query(None);
    url.set_fragment(None);
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Ok(url)
}

pub(super) fn literal_ip(url: &url::Url) -> Option<IpAddr> {
    match url.host()? {
        url::Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
        url::Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
        url::Host::Domain(_) => None,
    }
}

/// The base URL as stored: no trailing slash, as upstream writes it.
pub(super) fn stored_url(url: &url::Url) -> String {
    url.as_str().trim_end_matches('/').to_owned()
}

fn require_private_consent(allow_private: bool) -> Result<(), &'static str> {
    if allow_private {
        Ok(())
    } else {
        Err("a private network address; allow private networks for this gateway first")
    }
}

fn is_non_gateway_ipv4(v4: Ipv4Addr) -> bool {
    matches!(
        v4.octets(),
        [0, ..] | [192, 0, 0 | 2, _] | [198, 51, 100, _] | [203, 0, 113, _] | [224..=255, ..]
    )
}

fn is_cgnat_ipv4(v4: Ipv4Addr) -> bool {
    let [first, second, ..] = v4.octets();
    first == 100 && second & 0xc0 == 64
}

fn judge_ipv4(v4: Ipv4Addr, allow_private: bool) -> Result<(), &'static str> {
    if is_non_gateway_ipv4(v4) {
        return Err("not a gateway address");
    }
    if v4.is_link_local() {
        return Err("a link-local address (cloud metadata lives there)");
    }
    if v4 == Ipv4Addr::new(168, 63, 129, 16) {
        return Err("a cloud platform address");
    }
    // 198.18.0.0/15 is where proxy tools in fake-IP DNS mode answer every name from.
    if v4.is_private() || is_cgnat_ipv4(v4) || matches!(v4.octets(), [198, 18 | 19, ..]) {
        return require_private_consent(allow_private);
    }
    Ok(())
}

fn is_deprecated_ipv6(v6: Ipv6Addr, s: [u16; 8]) -> bool {
    (s[..6] == [0; 6] && !v6.is_loopback() && !v6.is_unspecified()) || s[0] & 0xffc0 == 0xfec0
}

fn is_non_gateway_ipv6(v6: Ipv6Addr, s: [u16; 8]) -> bool {
    v6.is_unspecified()
        || v6.is_multicast()
        || matches!(
            s,
            [0, 0, 0, 0, 0xffff, 0, _, _]
                | [0x2002, ..]
                | [0x2001, 0x0000 | 0x0db8, ..]
                | [0x2001, 0x0002, 0x0000, ..]
                | [0x3fff, 0x0000..=0x0fff, ..]
        )
}

fn judge_ipv6(v6: Ipv6Addr, allow_private: bool) -> Result<(), &'static str> {
    const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    if v6.to_ipv4_mapped().is_some() {
        return Err("an IPv4-mapped address; use the IPv4 address");
    }
    let s = v6.segments();
    // NAT64 (64:ff9b::/96) reaches the IPv4 address it wraps: judge that one.
    if s[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        let [a, b] = s[6].to_be_bytes();
        let [c, d] = s[7].to_be_bytes();
        return judge_ipv4([a, b, c, d].into(), allow_private);
    }
    if is_deprecated_ipv6(v6, s) {
        return Err("a deprecated address form");
    }
    if is_non_gateway_ipv6(v6, s) {
        return Err("not a gateway address");
    }
    if v6 == METADATA_V6 {
        return Err("a cloud metadata address");
    }
    if s[0] & 0xffc0 == 0xfe80 {
        return Err("a link-local address");
    }
    // Unique-local, and local-use NAT64 (64:ff9b:1::/48), whose IPv4 position depends on the
    // network's prefix length: both private.
    if s[0] & 0xfe00 == 0xfc00 || s[..3] == [0x0064, 0xff9b, 0x0001] {
        return require_private_consent(allow_private);
    }
    Ok(())
}

/// Whether a relay may dial `ip`. Loopback is allowed (another gateway on this machine); private
/// and unique-local addresses only with the entry's consent.
pub(crate) fn judge_address(ip: IpAddr, allow_private: bool) -> Result<(), &'static str> {
    match ip {
        IpAddr::V4(v4) => judge_ipv4(v4, allow_private),
        IpAddr::V6(v6) => judge_ipv6(v6, allow_private),
    }
}

/// Every address `host` names, each judged; refused when any one is refused (no mixed answers),
/// when it names this listener, or when nothing resolves.
pub(crate) async fn checked_addresses(
    url: &url::Url,
    allow_private: bool,
    own: Option<SocketAddr>,
) -> Result<Vec<SocketAddr>, &'static str> {
    let port = url.port_or_known_default().ok_or("no port")?;
    let addrs: Vec<SocketAddr> = match literal_ip(url) {
        Some(ip) => vec![SocketAddr::new(ip, port)],
        None => {
            let name = url.host_str().ok_or("no host")?;
            let lookup = tokio::net::lookup_host((name, port));
            // A name that fails to resolve, or not in time, is refused alike.
            tokio::time::timeout(CONNECT_TIMEOUT, lookup)
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or("the name does not resolve")?
                .collect()
        }
    };
    judged(addrs, allow_private, own)
}

/// `addrs` when every one may be dialled: refused when the list is empty, or any address is zoned,
/// refused by [`judge_address`] or this listener itself.
pub(crate) fn judged(
    addrs: Vec<SocketAddr>,
    allow_private: bool,
    own: Option<SocketAddr>,
) -> Result<Vec<SocketAddr>, &'static str> {
    if addrs.is_empty() {
        return Err("the name does not resolve");
    }
    for addr in &addrs {
        if let SocketAddr::V6(v6) = addr {
            if v6.scope_id() != 0 {
                return Err("a zoned IPv6 address");
            }
        }
        judge_address(addr.ip(), allow_private)?;
        if own.is_some_and(|own| addr.port() == own.port() && addr.ip().is_loopback()) {
            return Err("this gateway itself");
        }
    }
    Ok(addrs)
}

fn parse_optional_port(tail: &str) -> Option<u16> {
    if tail.is_empty() {
        return Some(80);
    }
    tail.strip_prefix(':').and_then(parse_nonzero_port)
}

fn parse_host_port(raw: &str) -> Option<u16> {
    let host = raw.trim();
    if host.is_empty() {
        return None;
    }
    if let Some(rest) = host.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        addr.parse::<Ipv6Addr>().ok()?;
        return parse_optional_port(tail);
    }
    match host.split_once(':') {
        Some((name, port)) if !name.is_empty() => parse_nonzero_port(port),
        Some(_) => None,
        None => Some(80),
    }
}

/// This listener's own address as the browser named it (the guard already checked it is
/// loopback): the relay never dials it.
pub(super) fn own_address(headers: &HeaderMap) -> Option<SocketAddr> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    let port = parse_host_port(host)?;
    Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port))
}
