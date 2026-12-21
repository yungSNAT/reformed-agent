//! Shared base URL validation for hardened HTTP clients (Lumio OAuth and Nous
//! billing).

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::Url;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedBaseUrl {
    normalized: String,
    is_loopback: bool,
    port: u16,
}

impl ValidatedBaseUrl {
    #[must_use]
    pub(crate) fn as_str(&self) -> &str {
        &self.normalized
    }

    #[must_use]
    pub(crate) fn is_loopback(&self) -> bool {
        self.is_loopback
    }

    #[must_use]
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    #[must_use]
    pub(crate) fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.normalized)
    }
}

#[must_use]
pub(crate) fn loopback_addrs(port: u16) -> [SocketAddr; 2] {
    [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ]
}

fn check_raw_chars<'a>(raw: &'a str, service: &str) -> Result<&'a str, String> {
    if raw.chars().any(char::is_control) {
        return Err(format!(
            "Invalid {service} base URL: control characters are not allowed"
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.chars().any(char::is_whitespace) {
        return Err(format!("Invalid {service} base URL"));
    }
    Ok(trimmed)
}

fn validate_raw_port(port_str: &str, service: &str) -> Result<u16, String> {
    if port_str.is_empty()
        || port_str.starts_with('0')
        || !port_str.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(format!("Invalid {service} base URL: invalid port"));
    }
    port_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid {service} base URL: invalid port"))
}

fn parse_bracketed_host<'a>(authority: &'a str, service: &str) -> Result<&'a str, String> {
    let close = authority
        .find(']')
        .ok_or_else(|| format!("Invalid {service} base URL"))?;
    let tail = &authority[close + 1..];
    if !tail.is_empty() {
        let port_str = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("Invalid {service} base URL"))?;
        let _ = validate_raw_port(port_str, service)?;
    }
    Ok(&authority[..=close])
}

fn parse_authority_host<'a>(authority: &'a str, service: &str) -> Result<&'a str, String> {
    if authority.is_empty() || authority.contains('%') {
        return Err(format!("Invalid {service} base URL"));
    }
    if authority.contains('@') {
        return Err(format!(
            "Invalid {service} base URL: embedded credentials are not allowed"
        ));
    }
    if authority.starts_with('[') {
        return parse_bracketed_host(authority, service);
    }
    if let Some((host, port_str)) = authority.split_once(':') {
        let _ = validate_raw_port(port_str, service)?;
        return Ok(host);
    }
    Ok(authority)
}

fn parse_raw_scheme_and_host<'a>(trimmed: &'a str, service: &str) -> Result<&'a str, String> {
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(format!(
            "Invalid {service} base URL: must use https:// or loopback http://"
        ));
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(format!("Invalid {service} base URL: unsupported scheme"));
    }
    if rest.starts_with('/') {
        return Err(format!("Invalid {service} base URL"));
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    parse_authority_host(&rest[..end], service)
}

fn is_canonical_loopback(raw_host: &str) -> bool {
    raw_host == "127.0.0.1" || raw_host == "[::1]" || raw_host.eq_ignore_ascii_case("localhost")
}

fn is_localhost_domain_variant(host: &str) -> bool {
    let bare = host.strip_suffix('.').unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare.rsplit_once('.').is_some_and(|(prefix, suffix)| {
            suffix.eq_ignore_ascii_case("localhost")
                && prefix.split('.').all(|label| !label.is_empty())
        })
}

fn is_parsed_loopback_host(host: &str) -> bool {
    if is_localhost_domain_variant(host) {
        return true;
    }
    if let Some(v6) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return v6.parse::<Ipv6Addr>().is_ok_and(|ip| {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        });
    }
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

fn check_scheme_and_loopback(url: &Url, raw_host: &str, service: &str) -> Result<bool, String> {
    let canonical_loopback = is_canonical_loopback(raw_host);
    let parsed_loopback = is_parsed_loopback_host(url.host_str().unwrap_or_default());
    if parsed_loopback && !canonical_loopback {
        return Err(format!(
            "Invalid {service} base URL: non-canonical loopback host"
        ));
    }
    if url.scheme() == "http" && !canonical_loopback {
        return Err(format!(
            "Invalid {service} base URL: HTTP is only allowed for loopback hosts"
        ));
    }
    Ok(canonical_loopback)
}

pub(crate) fn validate_base_url(raw: &str, service: &str) -> Result<ValidatedBaseUrl, String> {
    let trimmed = check_raw_chars(raw, service)?;
    let raw_host = parse_raw_scheme_and_host(trimmed, service)?;
    let url = Url::parse(trimmed).map_err(|_| format!("Invalid {service} base URL"))?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!(
            "Invalid {service} base URL: query and fragment are not allowed"
        ));
    }
    let is_loopback = check_scheme_and_loopback(&url, raw_host, service)?;
    let port = url.port_or_known_default().unwrap_or(443);
    let normalized = url.as_str().trim_end_matches('/').to_string();
    Ok(ValidatedBaseUrl {
        normalized,
        is_loopback,
        port,
    })
}
