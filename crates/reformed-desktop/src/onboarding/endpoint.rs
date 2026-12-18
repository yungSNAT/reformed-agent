//! Strict URL validation for custom OpenAI-compatible onboarding endpoints.
//!
//! Permits `https://` for valid remote or loopback hosts and `http://` only for
//! strict loopback hosts (`localhost`, canonical `127.0.0.0/8`, or `[::1]`).
//! Rejects embedded credentials, control characters, whitespace, backslashes,
//! ambiguous host encodings, query strings, fragments, and non-loopback
//! cleartext HTTP.

use url::Host;
use url::Url;

/// Validation error returned when a custom OpenAI-compatible base URL is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomEndpointError {
    /// Input is empty or whitespace-only.
    Empty,
    /// Input contains control characters, internal whitespace, or backslashes.
    UnsafeCharacters,
    /// Scheme is missing or not `http://` / `https://`.
    UnsupportedScheme,
    /// Authority embeds username/password credentials (`@`).
    CredentialsNotAllowed,
    /// Non-loopback endpoint uses cleartext `http://` instead of `https://`.
    CleartextRemoteHttp,
    /// Active cloud escalation policy requires a local loopback endpoint.
    LoopbackRequired,
    /// Host is malformed, ambiguous, percent-encoded, or carries query/fragment data.
    InvalidEndpoint,
}

impl CustomEndpointError {
    /// Returns a concise user-facing explanation suitable for inline modal feedback.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Empty => "Enter a custom OpenAI-compatible base URL.",
            Self::UnsafeCharacters => {
                "Endpoint URL must not contain whitespace, control characters, or backslashes."
            }
            Self::UnsupportedScheme => "Endpoint URL must start with https:// or http://.",
            Self::CredentialsNotAllowed => {
                "Endpoint URL must not embed credentials; enter API keys in the API key field."
            }
            Self::CleartextRemoteHttp => {
                "Non-loopback custom endpoints must use https:// (http:// is allowed only for local loopback)."
            }
            Self::LoopbackRequired => {
                "Active cloud escalation policy permits only local loopback endpoints."
            }
            Self::InvalidEndpoint => {
                "Enter a valid endpoint base URL without query strings or fragments (for example https://api.example.com/v1)."
            }
        }
    }
}

/// Validates and canonicalizes a custom OpenAI-compatible base URL.
///
/// When `require_loopback` is `true`, only strict loopback hosts are accepted.
/// Otherwise `https://` is permitted for any canonical host and `http://` is
/// permitted only for strict loopback hosts.
pub fn validate_custom_base_url(
    raw: &str,
    require_loopback: bool,
) -> Result<String, CustomEndpointError> {
    let trimmed = normalize_clean_input(raw)?;
    let (is_https, after_scheme) = split_http_scheme(trimmed)?;
    let raw_authority = extract_clean_authority(after_scheme)?;
    let (parsed, is_loopback) = parse_and_classify_url(trimmed, raw_authority)?;
    enforce_transport_policy(is_https, is_loopback, require_loopback)?;
    Ok(parsed.as_str().to_string())
}

fn normalize_clean_input(raw: &str) -> Result<&str, CustomEndpointError> {
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(CustomEndpointError::Empty);
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(CustomEndpointError::UnsafeCharacters);
    }
    Ok(trimmed)
}

fn split_http_scheme(trimmed: &str) -> Result<(bool, &str), CustomEndpointError> {
    if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
    {
        return Ok((true, &trimmed[8..]));
    }
    if trimmed
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
    {
        return Ok((false, &trimmed[7..]));
    }
    Err(CustomEndpointError::UnsupportedScheme)
}

fn extract_clean_authority(after_scheme: &str) -> Result<&str, CustomEndpointError> {
    let raw_authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if raw_authority.contains('@') {
        return Err(CustomEndpointError::CredentialsNotAllowed);
    }
    if raw_authority.is_empty() || raw_authority.ends_with(':') || raw_authority.contains('%') {
        return Err(CustomEndpointError::InvalidEndpoint);
    }
    Ok(raw_authority)
}

fn parse_and_classify_url(
    trimmed: &str,
    raw_authority: &str,
) -> Result<(Url, bool), CustomEndpointError> {
    let parsed = Url::parse(trimmed).map_err(|_| CustomEndpointError::InvalidEndpoint)?;
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CustomEndpointError::InvalidEndpoint);
    }
    let is_loopback = classify_host_loopback(raw_authority, &parsed)?;
    Ok((parsed, is_loopback))
}

fn classify_host_loopback(raw_authority: &str, parsed: &Url) -> Result<bool, CustomEndpointError> {
    let host = parsed.host().ok_or(CustomEndpointError::InvalidEndpoint)?;
    match host {
        Host::Domain(dom) => {
            let raw_host = raw_host_without_port(raw_authority);
            if dom == "." || !raw_host.eq_ignore_ascii_case(dom) {
                return Err(CustomEndpointError::InvalidEndpoint);
            }
            Ok(dom.eq_ignore_ascii_case("localhost"))
        }
        Host::Ipv4(ip) => {
            let raw_host = raw_host_without_port(raw_authority);
            if raw_host != ip.to_string() {
                return Err(CustomEndpointError::InvalidEndpoint);
            }
            Ok(ip.is_loopback())
        }
        Host::Ipv6(ip) => Ok(ip.is_loopback()),
    }
}

fn enforce_transport_policy(
    is_https: bool,
    is_loopback: bool,
    require_loopback: bool,
) -> Result<(), CustomEndpointError> {
    if require_loopback && !is_loopback {
        return Err(CustomEndpointError::LoopbackRequired);
    }
    if !is_https && !is_loopback {
        return Err(CustomEndpointError::CleartextRemoteHttp);
    }
    Ok(())
}

fn raw_host_without_port(authority: &str) -> &str {
    match authority.split_once(':') {
        Some((host, _)) => host,
        None => authority,
    }
}
