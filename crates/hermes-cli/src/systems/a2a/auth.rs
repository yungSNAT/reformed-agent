// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bind validation, constant-time Bearer auth and loopback `Host`/`Origin` guards.

use std::net::IpAddr;

use hermes_core::AgentError;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::http::{err_reply, unauthorized_reply, HttpReply};

const BEARER_MAC_KEY: &[u8] = b"hermes-a2a-bearer-v1";

/// Formats `host` and `port` as a socket bind string, bracketing bare IPv6 literals.
#[must_use]
pub fn format_bind_addr(host: &str, port: u16) -> String {
    let bare = host.trim().trim_matches(['[', ']']);
    if bare.contains(':') {
        format!("[{bare}]:{port}")
    } else {
        format!("{bare}:{port}")
    }
}

/// Returns `true` when `host` resolves syntactically to a loopback address.
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    let normalized = host
        .trim()
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    normalized == "localhost"
        || normalized
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Enforces fail-closed auth: refuses non-loopback binds without a Bearer token.
pub fn validate_a2a_bind(host: &str, auth_token: Option<&str>) -> Result<(), AgentError> {
    let has_token = auth_token.is_some_and(|token| !token.trim().is_empty());
    if !is_loopback_host(host) && !has_token {
        return Err(AgentError::Config(format!(
            "refusing non-loopback A2A bind on '{host}' without Bearer token (HERMES_A2A_TOKEN)"
        )));
    }
    Ok(())
}

fn constant_time_token_eq(provided: &str, expected: &str) -> bool {
    let mut expected_mac =
        Hmac::<Sha256>::new_from_slice(BEARER_MAC_KEY).expect("HMAC-SHA256 accepts any key length");
    let mut provided_mac =
        Hmac::<Sha256>::new_from_slice(BEARER_MAC_KEY).expect("HMAC-SHA256 accepts any key length");
    expected_mac.update(expected.as_bytes());
    provided_mac.update(provided.as_bytes());
    provided_mac
        .verify_slice(&expected_mac.finalize().into_bytes())
        .is_ok()
}

fn header_values<'a>(headers: &'a [(String, String)], header_name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(name, _)| name == header_name)
        .map(|(_, value)| value.as_str())
        .collect()
}

fn is_valid_loopback_origin(raw: &str) -> bool {
    crate::http_client::parse_endpoint_url(raw).is_ok_and(|(url, loopback)| {
        loopback
            && url.port() != Some(0)
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

fn authorize_bearer(headers: &[(String, String)], expected: &str) -> Result<(), HttpReply> {
    let auth_headers = header_values(headers, "authorization");
    let valid = auth_headers.len() == 1
        && auth_headers[0]
            .split_once(' ')
            .is_some_and(|(scheme, token)| {
                scheme.eq_ignore_ascii_case("bearer")
                    && !token.is_empty()
                    && constant_time_token_eq(token, expected)
            });
    valid.then_some(()).ok_or_else(unauthorized_reply)
}

fn authorize_loopback_headers(headers: &[(String, String)]) -> Result<(), HttpReply> {
    let hosts = header_values(headers, "host");
    let host_ok = hosts.len() == 1
        && !hosts[0].is_empty()
        && !hosts[0].contains('@')
        && !hosts[0].contains('/')
        && !hosts[0].ends_with(':')
        && is_valid_loopback_origin(&format!("http://{}", hosts[0]));
    if !host_ok {
        return Err(err_reply(403, "Forbidden", "forbidden_host"));
    }
    let origins = header_values(headers, "origin");
    let origin_ok = origins.is_empty()
        || (origins.len() == 1
            && !origins[0].eq_ignore_ascii_case("null")
            && !origins[0].contains('@')
            && !origins[0].ends_with(':')
            && !origins[0].ends_with('/')
            && is_valid_loopback_origin(origins[0]));
    origin_ok
        .then_some(())
        .ok_or_else(|| err_reply(403, "Forbidden", "forbidden_origin"))
}

pub(super) fn authorize_a2a_request(
    headers: &[(String, String)],
    auth_token: Option<&str>,
) -> Result<(), HttpReply> {
    match auth_token {
        Some(expected) => authorize_bearer(headers, expected),
        None => authorize_loopback_headers(headers),
    }
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
