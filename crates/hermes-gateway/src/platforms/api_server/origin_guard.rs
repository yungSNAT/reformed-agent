//! Host, Origin and Fetch Metadata guards for tokenless loopback API requests.
//!
//! When `api_server` runs without a bearer token on loopback, browser-originated
//! requests (cross-site `fetch`, `<form>` submissions and DNS rebinding) must be
//! refused before any route executes. Non-browser local clients that omit
//! `Origin` and `Sec-Fetch-Site` remain permitted when they send a loopback `Host`.

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::platforms::webhook_auth::ParsedHeaders;

use super::{http_rejection, HttpRejection, HttpStatus, HTTP_BAD_REQUEST};

const HTTP_FORBIDDEN: HttpStatus = HttpStatus {
    code: 403,
    reason: "Forbidden",
};

fn is_valid_port(port: &str) -> bool {
    !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

fn is_loopback_authority(authority: &str) -> bool {
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ip_str, rest)) = after_open.split_once(']') else {
            return false;
        };
        let port_ok = rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
        return port_ok && ip_str.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback());
    }
    match authority.split_once(':') {
        Some((host, port)) => is_valid_port(port) && is_loopback_host(host),
        None => is_loopback_host(authority),
    }
}

fn is_loopback_origin(origin: &str) -> bool {
    let Some((scheme, authority)) = origin.split_once("://") else {
        return false;
    };
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && is_loopback_authority(authority)
}

fn is_allowed_fetch_site(value: &str) -> bool {
    value.eq_ignore_ascii_case("same-origin")
        || value.eq_ignore_ascii_case("same-site")
        || value.eq_ignore_ascii_case("none")
}

fn check_host(headers: &ParsedHeaders) -> Result<(), HttpRejection> {
    // `ParsedHeaders::parse_strict` already rejects duplicate `Host` headers as 400.
    let Some(host) = headers.single("host") else {
        return Err(http_rejection(
            HTTP_BAD_REQUEST,
            "Missing Host header",
            "invalid_request_error",
        ));
    };
    if !is_loopback_authority(host) {
        return Err(http_rejection(
            HTTP_FORBIDDEN,
            "Forbidden Host header",
            "forbidden_error",
        ));
    }
    Ok(())
}

fn check_origin(headers: &ParsedHeaders) -> Result<(), HttpRejection> {
    let origin = headers.unique("origin").map_err(|_| {
        http_rejection(
            HTTP_BAD_REQUEST,
            "Duplicate Origin header",
            "invalid_request_error",
        )
    })?;
    if let Some(origin) = origin {
        if !is_loopback_origin(origin) {
            return Err(http_rejection(
                HTTP_FORBIDDEN,
                "Forbidden Origin header",
                "forbidden_error",
            ));
        }
    }
    Ok(())
}

fn check_fetch_site(headers: &ParsedHeaders) -> Result<(), HttpRejection> {
    if let Some(values) = headers.values("sec-fetch-site") {
        if values.iter().any(|v| !is_allowed_fetch_site(v)) {
            return Err(http_rejection(
                HTTP_FORBIDDEN,
                "Cross-site browser request forbidden",
                "forbidden_error",
            ));
        }
    }
    Ok(())
}

/// Validates `Host`, `Origin` and `Sec-Fetch-Site` on a tokenless loopback request.
pub(super) fn check_tokenless_headers(headers: &ParsedHeaders) -> Result<(), HttpRejection> {
    check_host(headers)?;
    check_origin(headers)?;
    check_fetch_site(headers)
}

#[cfg(test)]
#[path = "origin_guard_tests.rs"]
mod tests;
