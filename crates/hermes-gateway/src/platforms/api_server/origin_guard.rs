// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Host and Origin check for requests to a server that has no auth token.
//!
//! A web page can make the user's browser send requests to a loopback server,
//! directly or through a name that resolves to loopback. Clients that are not
//! browsers normally send no `Origin`, and pass when `Host`, if present, names
//! this machine.

use std::net::IpAddr;

use url::{Host, Url};

use super::peer_owner::ip_is_network_accessible;
use super::request_header_value;

fn is_loopback_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    url.host().is_some_and(|host| match host {
        Host::Domain(name) => name == "localhost",
        Host::Ipv4(ip) => !ip_is_network_accessible(IpAddr::V4(ip)),
        Host::Ipv6(ip) => !ip_is_network_accessible(IpAddr::V6(ip)),
    })
}

/// Returns the name of the header that makes a tokenless request unacceptable.
pub(super) fn refused_header(headers: &str) -> Option<&'static str> {
    if request_header_value(headers, "Host")
        .is_some_and(|host| !is_loopback_url(&format!("http://{host}")))
    {
        return Some("Host");
    }
    request_header_value(headers, "Origin")
        .is_some_and(|origin| !is_loopback_url(origin))
        .then_some("Origin")
}

/// Explains a refusal without repeating the value that the client sent.
pub(super) fn refusal_message(header: &str) -> String {
    format!(
        "Refused because of the {header} header. Without an auth token this server accepts only requests addressed to localhost or a loopback IP address, and none from other web origins. Set platforms.api_server.auth_token in config.yaml to let in a client that can send it as a Bearer token. Web pages on other origins still cannot connect, because this server does not answer CORS preflight requests."
    )
}
