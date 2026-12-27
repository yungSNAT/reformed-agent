// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Which browser pages may call `hermes-http`: the origin allowlist, the CORS policy and the checks
//! that protect a server running without sign-in.

use axum::http::header::{self, AsHeaderName, HeaderName};
use axum::http::{HeaderMap, HeaderValue, Method};
use tower_http::cors::CorsLayer;
use url::{Host, Url};

/// Canonicalise a single exact `http://` or `https://` origin (`scheme://host[:port]`).
/// Rejects wildcards, userinfo, paths, queries, fragments and malformed URLs.
fn parse_allowed_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(|h| h.contains('*'))
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// Parse comma-separated exact CORS/WebSocket origins, ignoring `*` and invalid items.
pub(crate) fn parse_allowed_origins_env_value(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        match parse_allowed_origin(entry) {
            Some(origin) if !out.contains(&origin) => out.push(origin),
            Some(_) => {}
            None => tracing::warn!(
                "HERMES_HTTP_ALLOWED_ORIGINS entry is not an exact http(s) origin; ignored"
            ),
        }
    }
    out
}

/// Let only the allowlisted origins read responses from a page on another origin.
pub(crate) fn build_cors_layer(allowed_origins: &[String]) -> CorsLayer {
    let origins: Vec<HeaderValue> = allowed_origins
        .iter()
        .filter_map(|origin| parse_allowed_origin(origin))
        .filter_map(|origin| HeaderValue::from_str(&origin).ok())
        .collect();
    CorsLayer::new()
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            HeaderName::from_static(crate::SESSION_KEY_HEADER),
        ])
        .allow_origin(origins)
}

fn single_header_str(headers: &HeaderMap, name: impl AsHeaderName) -> Result<Option<&str>, ()> {
    let mut iter = headers.get_all(name).iter();
    let Some(first) = iter.next() else {
        return Ok(None);
    };
    if iter.next().is_some() {
        return Err(());
    }
    first.to_str().map(|s| Some(s.trim())).map_err(|_| ())
}

fn is_listed(origin: &str, allowed_origins: &[String]) -> bool {
    allowed_origins
        .iter()
        .any(|allowed| parse_allowed_origin(allowed).as_deref() == Some(origin))
}

/// The origins of a page served from this `Host` over HTTP and HTTPS.
fn host_origins(host: &str) -> Option<[String; 2]> {
    if host
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '@' | '/' | '\\'))
    {
        return None;
    }
    Some([
        parse_allowed_origin(&format!("http://{host}"))?,
        parse_allowed_origin(&format!("https://{host}"))?,
    ])
}

/// Allow same-origin or explicitly allowlisted origins.
/// Rejects duplicate `Origin`/`Sec-Fetch-Site` headers. Non-browser clients
/// without `Origin` or `Sec-Fetch-Site` remain allowed.
pub(crate) fn origin_allowed(headers: &HeaderMap, allowed_origins: &[String]) -> bool {
    let Ok(sec_fetch_site) = single_header_str(headers, "sec-fetch-site") else {
        return false;
    };
    let cross_site = sec_fetch_site.is_some_and(|s| s.eq_ignore_ascii_case("cross-site"));
    let Ok(raw_origin) = single_header_str(headers, header::ORIGIN) else {
        return false;
    };
    let Some(raw_origin) = raw_origin else {
        return !cross_site;
    };
    let Some(origin) = parse_allowed_origin(raw_origin) else {
        return false;
    };
    if !allowed_origins.is_empty() {
        return is_listed(&origin, allowed_origins);
    }
    if cross_site {
        return false;
    }
    let Ok(Some(host)) = single_header_str(headers, header::HOST) else {
        return false;
    };
    host_origins(host).is_some_and(|own| own.contains(&origin))
}

/// Whether a server without sign-in may answer this request.
///
/// Any site can point its own name at this machine, which makes its pages same-origin here. So
/// `Host` must be an IP address, `localhost` or the host of an allowlisted origin. Clients other
/// than browsers may leave it out.
pub(crate) fn open_request_allowed(headers: &HeaderMap, allowed_origins: &[String]) -> bool {
    let Ok(host) = single_header_str(headers, header::HOST) else {
        return false;
    };
    host.is_none_or(|host| host_is_trusted(host, allowed_origins))
        && origin_allowed(headers, allowed_origins)
}

fn host_is_trusted(host: &str, allowed_origins: &[String]) -> bool {
    let Some(own) = host_origins(host) else {
        return false;
    };
    let [http, _] = &own;
    let is_site_name = Url::parse(http)
        .is_ok_and(|url| matches!(url.host(), Some(Host::Domain(name)) if name != "localhost"));
    !is_site_name || own.iter().any(|origin| is_listed(origin, allowed_origins))
}

#[cfg(test)]
#[path = "browser_origin_tests.rs"]
mod tests;
