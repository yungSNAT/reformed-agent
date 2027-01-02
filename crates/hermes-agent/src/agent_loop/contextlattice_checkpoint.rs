// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::local_policy::is_strict_loopback_url;

use super::{
    contextlattice_orchestrator_url_runtime, contextlattice_timeout_runtime,
    CompactionGovernanceMode,
};

/// Fast TCP connect timeout for loopback endpoints so a closed local port
/// does not stall Windows across the ~1,002 ms TCP SYN retry window.
const LOOPBACK_CONNECT_TIMEOUT: Duration = Duration::from_millis(150);
/// Upper bound for TCP connect on non-loopback endpoints.
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Cooldown after a connect failure before probing the same endpoint again.
const UNREACHABLE_BACKOFF_TTL: Duration = Duration::from_secs(30);
const MAX_BACKOFF_ENDPOINTS: usize = 32;

static UNREACHABLE_ENDPOINTS: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

fn env_var_non_empty(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|raw| !raw.trim().is_empty())
}

fn contextlattice_configured_runtime() -> bool {
    std::env::var("HERMES_ENABLE_CONTEXTLATTICE")
        .ok()
        .is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        || env_var_non_empty("CONTEXTLATTICE_ORCHESTRATOR_URL")
        || env_var_non_empty("MEMMCP_ORCHESTRATOR_URL")
}

pub(super) fn compaction_governance_mode() -> CompactionGovernanceMode {
    if let Some(explicit) = std::env::var("HERMES_CONTEXTLATTICE_COMPACTION_GOVERNANCE")
        .ok()
        .as_deref()
        .and_then(CompactionGovernanceMode::parse)
    {
        return explicit;
    }
    if contextlattice_configured_runtime() {
        CompactionGovernanceMode::Advisory
    } else {
        CompactionGovernanceMode::Off
    }
}

pub(super) fn connect_timeout_for(base_url: &str, total_timeout: Duration) -> Duration {
    let cap = if is_strict_loopback_url(base_url) {
        LOOPBACK_CONNECT_TIMEOUT
    } else {
        REMOTE_CONNECT_TIMEOUT
    };
    total_timeout.min(cap)
}

pub(super) fn is_endpoint_in_backoff(base_url: &str, now: Instant) -> bool {
    let mut map = UNREACHABLE_ENDPOINTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match map.get(base_url).copied() {
        Some(failed_at) if now.saturating_duration_since(failed_at) < UNREACHABLE_BACKOFF_TTL => {
            true
        }
        Some(_) => {
            map.remove(base_url);
            false
        }
        None => false,
    }
}

pub(super) fn record_endpoint_unreachable(base_url: &str, now: Instant) {
    let mut map = UNREACHABLE_ENDPOINTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if map.len() >= MAX_BACKOFF_ENDPOINTS && !map.contains_key(base_url) {
        map.clear();
    }
    map.insert(base_url.to_string(), now);
}

fn clear_endpoint_backoff(base_url: &str) {
    UNREACHABLE_ENDPOINTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(base_url);
}

fn send_checkpoint_request(
    base_url: &str,
    topic_path: &str,
    file_name: &str,
    content: &str,
    total_timeout: Duration,
) -> Result<reqwest::blocking::Response, reqwest::Error> {
    let connect_timeout = connect_timeout_for(base_url, total_timeout);
    let url = format!("{base_url}/memory/write");
    let payload = json!({
        "projectName": hermes_config::contextlattice_checkpoint_project(),
        "fileName": file_name,
        "topicPath": topic_path,
        "content": content,
    });
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(total_timeout)
        .build()?;
    let mut request = client.post(&url).json(&payload);
    if let Ok(api_key) = std::env::var("CONTEXTLATTICE_API_KEY") {
        if !api_key.trim().is_empty() {
            request = request.bearer_auth(api_key);
        }
    }
    request.send()
}

pub(super) fn write_checkpoint(
    topic_path: &str,
    file_name: &str,
    content: &str,
) -> Result<(), String> {
    let base_url = contextlattice_orchestrator_url_runtime();
    let started = Instant::now();
    if is_endpoint_in_backoff(&base_url, started) {
        return Err("ContextLattice endpoint unreachable (backoff active)".to_string());
    }
    let total_timeout = contextlattice_timeout_runtime();
    let response =
        match send_checkpoint_request(&base_url, topic_path, file_name, content, total_timeout) {
            Ok(resp) => {
                clear_endpoint_backoff(&base_url);
                resp
            }
            Err(err) => {
                if err.is_connect() || (err.is_timeout() && started.elapsed() < total_timeout) {
                    record_endpoint_unreachable(&base_url, Instant::now());
                }
                return Err(err.without_url().to_string());
            }
        };
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = response.text().unwrap_or_default();
    let preview: String = body.chars().take(240).collect();
    Err(format!("HTTP {status}: {}", preview.trim()))
}

#[cfg(test)]
pub(super) const BACKOFF_TTL_FOR_TEST: Duration = UNREACHABLE_BACKOFF_TTL;

#[cfg(test)]
pub(super) const MAX_BACKOFF_FOR_TEST: usize = MAX_BACKOFF_ENDPOINTS;

#[cfg(test)]
pub(super) fn clear_all_backoff_for_test() {
    UNREACHABLE_ENDPOINTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clear();
}
