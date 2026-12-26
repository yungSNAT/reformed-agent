// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! ContextLattice panel of the integrations snapshot.

use std::time::Duration;

use serde_json::{json, Value};

use super::truncate_chars;

fn is_localhost_domain(host: &str) -> bool {
    let bare = host.strip_suffix('.').unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost")
        || bare.rsplit_once('.').is_some_and(|(prefix, suffix)| {
            suffix.eq_ignore_ascii_case("localhost")
                && !prefix.is_empty()
                && prefix.split('.').all(|label| !label.is_empty())
        })
}

pub(super) fn is_loopback_memory_url(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Ipv4(v4)) => v4.is_loopback(),
        Some(url::Host::Ipv6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Some(url::Host::Domain(host)) => is_localhost_domain(host),
        None => false,
    }
}

pub(super) fn memory_probe_client_builder(
    memory_url: &str,
    timeout_ms: u64,
) -> reqwest::ClientBuilder {
    let timeout = Duration::from_millis(timeout_ms);
    let mut builder = reqwest::Client::builder()
        .connect_timeout(timeout)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false);
    if is_loopback_memory_url(memory_url) {
        builder = builder.no_proxy();
    }
    builder
}

pub(super) async fn memory_panel(memory_url: &str, timeout_ms: u64, probe_memory: bool) -> Value {
    let builder = memory_probe_client_builder(memory_url, timeout_ms);
    memory_panel_with_builder(memory_url, probe_memory, builder).await
}

fn format_probe_error(prefix: &str, err: reqwest::Error) -> String {
    format!(
        "{prefix}{}",
        truncate_chars(&err.without_url().to_string(), 160)
    )
}

pub(super) async fn memory_panel_with_builder(
    memory_url: &str,
    probe_memory: bool,
    builder: reqwest::ClientBuilder,
) -> Value {
    let health_url = format!("{}/health", memory_url.trim_end_matches('/'));
    let display_url = hermes_core::redact_base_url(memory_url);
    let (probe, status, http_status, error) = if !probe_memory {
        ("SKIPPED", "skipped", None, None)
    } else {
        match builder.build() {
            Ok(client) => match client.get(&health_url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    ("PASS", "pass", Some(resp.status().as_u16()), None)
                }
                Ok(resp) => ("WARN", "warn", Some(resp.status().as_u16()), None),
                Err(err) => ("WARN", "warn", None, Some(format_probe_error("", err))),
            },
            Err(err) => (
                "WARN",
                "warn",
                None,
                Some(format_probe_error("client build failed: ", err)),
            ),
        }
    };
    let mut panel = json!({
        "contextlattice_url": display_url,
        "health_url": format!("{display_url}/health"),
        "probe": probe,
        "status": status,
    });
    if let Some(code) = http_status {
        panel["http_status"] = json!(code);
    }
    if let Some(msg) = error {
        panel["error"] = json!(msg);
    }
    panel
}
