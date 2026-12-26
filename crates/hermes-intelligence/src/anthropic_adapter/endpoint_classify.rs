// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Strict RFC 3986 / WHATWG URL host and path-segment endpoint classification.
//!
//! Replaces substring `.contains(...)` checks so spoofed paths, lookalike
//! subdomains, trailing-dot FQDNs, embedded userinfo, backslashes, control
//! characters, and cleartext HTTP URLs fail closed.

const AZURE_ANTHROPIC_HOST_SUFFIXES: &[&str] = &[
    "services.ai.azure.com",
    "services.ai.azure.us",
    "services.ai.azure.cn",
    "openai.azure.com",
    "openai.azure.us",
    "openai.azure.cn",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEndpoint {
    host: String,
    path: String,
}

fn sanitize_raw_url(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let has_forbidden = trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'\\');
    if trimmed.is_empty() || has_forbidden {
        return None;
    }
    Some(trimmed)
}

fn has_valid_authority(trimmed: &str) -> bool {
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return false;
    };
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..end];
    !authority.is_empty() && !authority.contains('@')
}

fn parse_https_endpoint(raw: &str) -> Option<ParsedEndpoint> {
    let trimmed = sanitize_raw_url(raw)?;
    if !has_valid_authority(trimmed) {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !host.split('.').all(|label| !label.is_empty()) {
        return None;
    }
    Some(ParsedEndpoint {
        host,
        path: parsed.path().to_ascii_lowercase(),
    })
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

fn host_is_strict_subdomain(host: &str, domain: &str) -> bool {
    host != domain && host_matches_domain(host, domain)
}

fn path_has_segment(path: &str, segment: &str) -> bool {
    path.split('/').any(|part| part == segment)
}

fn path_starts_with_segment(path: &str, segment: &str) -> bool {
    path.split('/').nth(1) == Some(segment)
}

fn is_azure_anthropic_host(host: &str) -> bool {
    AZURE_ANTHROPIC_HOST_SUFFIXES
        .iter()
        .any(|suffix| host_is_strict_subdomain(host, suffix))
}

fn is_azure_host(host: &str) -> bool {
    host_matches_domain(host, "azure.com") || is_azure_anthropic_host(host)
}

fn is_regional_aiplatform_host(host: &str) -> bool {
    let Some(region) = host.strip_suffix("-aiplatform.googleapis.com") else {
        return false;
    };
    !region.is_empty()
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Return true when `base_url` is a valid HTTPS URL whose hostname matches
/// `domain` exactly or as a dot-delimited subdomain.
pub(crate) fn base_url_matches_domain(base_url: Option<&str>, domain: &str) -> bool {
    let Some(ep) = base_url.and_then(parse_https_endpoint) else {
        return false;
    };
    host_matches_domain(&ep.host, domain)
}

/// Return true for official Google Gemini AI Studio or Vertex AI endpoints.
pub(crate) fn is_google_gemini_endpoint(base_url: Option<&str>) -> bool {
    let Some(ep) = base_url.and_then(parse_https_endpoint) else {
        return false;
    };
    host_matches_domain(&ep.host, "generativelanguage.googleapis.com")
        || host_matches_domain(&ep.host, "aiplatform.googleapis.com")
        || is_regional_aiplatform_host(&ep.host)
}

/// Check if a base URL points to a third-party Anthropic-compatible endpoint.
pub fn is_third_party_endpoint(base_url: Option<&str>) -> bool {
    let Some(url) = base_url else {
        return false;
    };
    if url.trim().trim_end_matches('/').is_empty() {
        return false;
    }
    !base_url_matches_domain(Some(url), "anthropic.com")
}

/// Return true for MiniMax's Anthropic-compatible endpoints.
pub fn is_minimax_anthropic_endpoint(base_url: Option<&str>) -> bool {
    let Some(ep) = base_url.and_then(parse_https_endpoint) else {
        return false;
    };
    matches!(
        ep.host.as_str(),
        "api.minimax.io" | "api-us.minimax.io" | "api.minimaxi.com"
    ) && path_starts_with_segment(&ep.path, "anthropic")
}

/// Return true for Azure-hosted Anthropic Messages endpoints.
pub fn is_azure_anthropic_endpoint(base_url: Option<&str>) -> bool {
    let Some(ep) = base_url.and_then(parse_https_endpoint) else {
        return false;
    };
    is_azure_anthropic_host(&ep.host) && path_has_segment(&ep.path, "anthropic")
}

/// Return true for endpoints that still gate 1M context behind a beta header.
pub fn base_url_needs_context_1m_beta(base_url: Option<&str>) -> bool {
    let Some(ep) = base_url.and_then(parse_https_endpoint) else {
        return false;
    };
    is_azure_host(&ep.host)
}

/// Check if a base URL requires Bearer auth (for example MiniMax or Azure Foundry).
pub fn requires_bearer_auth(base_url: Option<&str>) -> bool {
    is_minimax_anthropic_endpoint(base_url) || base_url_needs_context_1m_beta(base_url)
}
