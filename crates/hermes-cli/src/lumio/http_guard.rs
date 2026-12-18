//! Shared base URL validation, secret redaction, and hardened blocking HTTP
//! helpers for Lumio OAuth and Nous billing clients.

use std::io::Read;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::blocking::{Client, ClientBuilder, Response};
use reqwest::redirect::Policy;
use reqwest::Url;

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const LUMIO_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const LUMIO_USERINFO_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const LUMIO_MAX_RESPONSE_BYTES: usize = 256 * 1024;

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

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let needle_bytes = needle.as_bytes();
    haystack
        .as_bytes()
        .windows(needle_bytes.len())
        .position(|window| window.eq_ignore_ascii_case(needle_bytes))
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = find_ascii_case_insensitive(rest, "bearer ") {
        let token_start = pos + "bearer ".len();
        out.push_str(&rest[..token_start]);
        let after = &rest[token_start..];
        let token_end = after
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';'))
            .unwrap_or(after.len());
        if token_end > 0 {
            out.push_str("[REDACTED]");
        }
        rest = &after[token_end..];
    }
    out.push_str(rest);
    out
}

#[must_use]
pub(crate) fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = redact_bearer_tokens(text);
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

#[must_use]
pub(crate) fn redact_reqwest_error(err: reqwest::Error, secrets: &[&str]) -> String {
    let detail = if err.is_timeout() {
        "request timed out".to_string()
    } else {
        err.without_url().to_string()
    };
    redact_secrets(&detail, secrets)
}

pub(crate) fn finalize_blocking_client(builder: ClientBuilder) -> Result<Client, String> {
    builder
        .build()
        .map_err(|_| "Failed to initialize HTTP client".to_string())
}

pub(crate) fn build_blocking_client(
    validated: &ValidatedBaseUrl,
    timeout: Duration,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .referer(false);
    if validated.is_loopback() {
        let addrs = loopback_addrs(validated.port());
        builder = builder.no_proxy().resolve_to_addrs("localhost", &addrs);
    }
    finalize_blocking_client(builder)
}

pub(crate) fn ensure_blocking_success(resp: Response) -> Result<Response, String> {
    let status = resp.status();
    if status.is_redirection() {
        return Err(format!("Redirect rejected (HTTP {})", status.as_u16()));
    }
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(resp)
}

pub(crate) fn read_bounded_reader<R: Read>(
    reader: R,
    content_length: Option<u64>,
    max_bytes: usize,
    secrets: &[&str],
) -> Result<Vec<u8>, String> {
    let limit = max_bytes as u64;
    if content_length.is_some_and(|len| len > limit) {
        return Err(format!("Response exceeded size limit of {max_bytes} bytes"));
    }
    let mut buf = Vec::new();
    let mut limited = reader.take(limit.saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|err| redact_secrets(&format!("Failed to read response: {err}"), secrets))?;
    if buf.len() > max_bytes {
        return Err(format!("Response exceeded size limit of {max_bytes} bytes"));
    }
    Ok(buf)
}

pub(crate) fn read_blocking_bounded_body(
    resp: Response,
    max_bytes: usize,
    secrets: &[&str],
) -> Result<Vec<u8>, String> {
    let content_length = resp.content_length();
    read_bounded_reader(resp, content_length, max_bytes, secrets)
}
