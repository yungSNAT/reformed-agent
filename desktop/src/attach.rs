// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Discovery of the profile's shared persistent gateway and its one-use tickets, ported from
//! the legacy desktop's `engine/attach.rs`.
//!
//! Every control reply is untrusted: reads are size-bounded, malformed JSON is an error, and
//! only a loopback origin from a gateway serving this very profile is ever returned.

use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use crate::rpc::GatewayToken;

mod health;
mod platform;

pub(crate) use platform::claimed;
pub use platform::resolve;

/// Prefix of a refusal that retrying cannot fix; the attach loop stops on it.
pub const PERMANENT: &str = "permanent: ";
/// Start of the [`PERMANENT`] refusal of a gateway of another version. That gateway still holds
/// the profile, so the app shows this reason instead of trying to start a private gateway.
pub const OTHER_VERSION: &str = "permanent: The shared gateway is version ";
/// Deadline for one control request to the local gateway.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const NON_LOOPBACK: &str = "The shared gateway is not on this computer, so the app did not connect";

/// Parses a loopback `http://127.0.0.1:PORT` or `http://[::1]:PORT` origin from the local
/// gateway control channel, refusing any other host and malformed URLs.
pub fn parse_loopback_origin(origin: &str) -> Result<SocketAddr, String> {
    let url = url::Url::parse(origin)
        .map_err(|_| "The shared gateway gave an address that this app cannot use".to_owned())?;
    if !matches!(url.scheme(), "http" | "ws") {
        return Err(
            "The shared gateway gave an address that this app cannot use (not http or ws)"
                .to_owned(),
        );
    }
    let port = url
        .port()
        .or_else(|| explicit_default_port(origin))
        .ok_or("The shared gateway gave an address that this app cannot use (no port)")?;
    let ip = loopback_ip(url.host()).ok_or(NON_LOOPBACK)?;
    Ok(SocketAddr::new(ip, port))
}

/// URL parsing removes an explicit default port. Only the authority can supply it.
fn explicit_default_port(origin: &str) -> Option<u16> {
    let rest = origin.split_once(':')?.1.strip_prefix("//")?;
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let (_, port) = authority.rsplit_once(':')?;
    port.parse().ok().filter(|port| *port == 80)
}

fn loopback_ip(host: Option<url::Host<&str>>) -> Option<IpAddr> {
    let ip = match host? {
        url::Host::Ipv4(v4) => IpAddr::V4(v4),
        url::Host::Ipv6(v6) => IpAddr::V6(v6),
        url::Host::Domain(name) if name.eq_ignore_ascii_case("localhost") => {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        }
        url::Host::Domain(_) => return None,
    };
    ip.is_loopback().then_some(ip)
}

/// Extracts the loopback address, instance and profile from a local `identify` reply.
pub fn parse_status_reply(reply: &Value) -> Result<(SocketAddr, String, String), String> {
    refusal(reply, "The shared gateway refused to give its status")?;
    let result = &reply["result"];
    if result["state"] != "ready" {
        let state = result["state"].as_str().unwrap_or("unknown");
        return Err(format!(
            "The shared gateway is not ready (it reports: {state})"
        ));
    }
    let origin = result["api_origin"]
        .as_str()
        .ok_or("The answer from the shared gateway is incomplete (no api_origin)")?;
    let instance_id = non_empty(result, "instance_id")?;
    let profile_id = non_empty(result, "hermes_home")?;
    Ok((parse_loopback_origin(origin)?, instance_id, profile_id))
}

/// Extracts a validated one-use ticket from a `session-ticket` reply.
pub fn parse_ticket_reply(reply: &Value) -> Result<GatewayToken, String> {
    refusal(reply, "The shared gateway refused the connection")?;
    let ticket = reply["result"]["ticket"]
        .as_str()
        .ok_or("The answer from the shared gateway is incomplete (no ticket)")?;
    GatewayToken::ticket(ticket.to_owned())
        .map_err(|err| err.to_string().trim_end_matches('.').to_owned())
}

fn refusal(reply: &Value, fallback: &str) -> Result<(), String> {
    if reply["ok"] == true {
        return Ok(());
    }
    Err(reply["error"].as_str().unwrap_or(fallback).to_owned())
}

fn non_empty(result: &Value, key: &str) -> Result<String, String> {
    match result[key].as_str() {
        Some(value) if !value.is_empty() => Ok(value.to_owned()),
        _ => Err(format!(
            "The answer from the shared gateway is incomplete (no {key})"
        )),
    }
}

/// Identifies the gateway behind `query`, requires it to serve `canonical_home` over protocol
/// 1 and to pass `check_version`, then asks it for a one-use ticket bound to that profile and
/// instance. No ticket is asked of a gateway that fails either check.
pub fn resolve_local(
    canonical_home: &Path,
    query: impl Fn(&Value) -> Result<Value, String>,
    check_version: impl Fn(SocketAddr) -> Result<(), String>,
) -> Result<(SocketAddr, GatewayToken), String> {
    let (addr, instance_id, profile_id) = identify(canonical_home, &query)?;
    check_version(addr)?;
    let ticket = request_ticket(&query, &profile_id, &instance_id)?;
    Ok((addr, ticket))
}

fn identify(
    canonical_home: &Path,
    query: &dyn Fn(&Value) -> Result<Value, String>,
) -> Result<(SocketAddr, String, String), String> {
    let status = query(&json!({"protocol": 1, "id": 1, "verb": "identify", "params": {}}))?;
    let identity = parse_status_reply(&status)?;
    if status["protocol"] != 1
        || status["id"] != 1
        || status["result"]["runtime_protocol"] != 1
        || Path::new(&identity.2) != canonical_home
    {
        return Err(format!(
            "{PERMANENT}The shared gateway is for another profile or does not work with this version of the app"
        ));
    }
    Ok(identity)
}

fn request_ticket(
    query: &dyn Fn(&Value) -> Result<Value, String>,
    profile_id: &str,
    instance_id: &str,
) -> Result<GatewayToken, String> {
    let reply = query(&json!({
        "protocol": 1,
        "verb": "session-ticket",
        "id": 2,
        "params": {
            "profile_id": profile_id,
            "instance_id": instance_id,
            "purpose": "interactive",
            "scope": "profile"
        }
    }))?;
    let ticket = parse_ticket_reply(&reply)?;
    let result = &reply["result"];
    if reply["protocol"] != 1
        || reply["id"] != 2
        || result["runtime_protocol"] != 1
        || result["profile_id"] != profile_id
        || result["instance_id"] != instance_id
    {
        return Err("The answer from the shared gateway did not match this profile".to_owned());
    }
    Ok(ticket)
}

#[cfg(test)]
#[path = "attach_tests.rs"]
mod tests;
