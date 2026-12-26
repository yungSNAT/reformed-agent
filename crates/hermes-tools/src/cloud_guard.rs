// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule, `safety.cloud_escalation`, for the tools that call a model service
//! themselves. Each asks here when it sends, not when it is built, so that a changed rule counts.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use hermes_config::safety::{cloud_allowed, is_ollama_cloud_model};
use hermes_core::traits::tool_call_forbids_cloud;
use hermes_core::ToolError;
use reqwest::{redirect::Policy, Client, ClientBuilder};

use crate::tools::url_safety::authority_ambiguity;

/// The client for a call that `tool` makes to `address`, naming `models`: `usual` where the cloud is
/// allowed, else one that stays on this computer and gives up after `timeout`.
///
/// Ask before the tool spawns a task: the rule of the agent that calls the tool is not seen there.
///
/// # Errors
///
/// Fails when the cloud is forbidden and the call would leave this computer. Send nothing then.
///
/// # Panics
///
/// Like [`Client::new`], only if the TLS backend cannot start.
pub fn client_for(
    tool: &str,
    address: &str,
    models: &[&str],
    usual: &Client,
    timeout: Option<Duration>,
) -> Result<Client, ToolError> {
    let Some(mut builder) = local_only(tool, address, models)? else {
        return Ok(usual.clone());
    };
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    Ok(builder.build().expect("the HTTP client builds"))
}

/// A builder without a proxy or redirects, or `None` where the cloud is allowed.
fn local_only(
    tool: &str,
    address: &str,
    models: &[&str],
) -> Result<Option<ClientBuilder>, ToolError> {
    let unreadable = match cloud_allowed() {
        Ok(true) if !tool_call_forbids_cloud() => return Ok(None),
        Ok(_) => String::new(),
        Err(err) => format!(" The setting could not be read, which forbids them too: {err}"),
    };
    let reason = if !is_strict_loopback_url(address) {
        "its service is not on this computer"
    } else if models.iter().any(|model| is_ollama_cloud_model(model)) {
        "Ollama runs the chosen model in its cloud"
    } else {
        let localhost = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        return Ok(Some(
            Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .resolve("localhost", localhost),
        ));
    };
    Err(ToolError::ExecutionFailed(format!(
        "{tool} was refused, and nothing was sent: {reason}, and this profile does not allow cloud \
         providers (safety.cloud_escalation, or HERMES_CLOUD_ESCALATION in the environment). Where \
         this tool has a setting for its address, it can use a service on this \
         computer.{unreadable}"
    )))
}

/// `raw` as an HTTP address that every parser reads in the same way.
pub(crate) fn parse_checked_http_url(raw: &str) -> Option<reqwest::Url> {
    let trimmed = raw.trim();
    if raw.chars().any(char::is_control) || authority_ambiguity(trimmed, false).is_some() {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    matches!(parsed.scheme(), "http" | "https").then_some(parsed)
}

pub(crate) fn is_strict_loopback_url(raw: &str) -> bool {
    parse_checked_http_url(raw).is_some_and(|parsed| {
        parsed.host_str().is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
    })
}

#[cfg(test)]
#[path = "cloud_guard_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "cloud_guard_route_tests.rs"]
mod route_tests;
