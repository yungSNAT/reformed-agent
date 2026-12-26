// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

const AUTOPILOT_PROBE_STREAM_MAX_BYTES: usize = 256 * 1024;
const CONTEXTLATTICE_PREFLIGHT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const CONTEXTLATTICE_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const CONTEXTLATTICE_PREFLIGHT_MAX_JSON_BYTES: usize = 1024 * 1024;
const CONTEXTLATTICE_LOOPBACK_ADDRS: [std::net::SocketAddr; 2] = [
    std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0),
    std::net::SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST), 0),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ValidatedContextLatticeBase {
    pub(super) base_url: String,
    pub(super) is_loopback: bool,
}

fn autopilot_probe_report(
    command: &str,
    exit_code: i32,
    ok: bool,
    started: jiff::Timestamp,
    finished: jiff::Timestamp,
    stdout_tail: String,
    stderr_tail: String,
) -> serde_json::Value {
    serde_json::json!({
        "command": command,
        "exit_code": exit_code,
        "ok": ok,
        "started_at": hermes_core::time::rfc3339(started),
        "finished_at": hermes_core::time::rfc3339(finished),
        "duration_ms": finished.duration_since(started).as_millis().max(0),
        "stdout_tail": stdout_tail,
        "stderr_tail": stderr_tail,
    })
}

/// Calls `shell` on a thread of its own: unlike `spawn_blocking`, a lookup
/// still blocked when the probe times out does not hold up runtime shutdown.
async fn lookup_shell_on_own_thread(shell: fn() -> String) -> std::io::Result<String> {
    let (shell_tx, shell_rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("shell-lookup".to_string())
        .spawn(move || shell_tx.send(shell()))?;
    shell_rx
        .await
        .map_err(|_| std::io::Error::other("shell lookup panicked"))
}

/// Runs `command` under the `bash` that `shell` names. `shell` can stat slow
/// `PATH` entries, so it runs off the async worker and within `timeout`. The
/// command keeps the caller's environment: probe, SLO check and rollback
/// commands are the operator's own and may need credentials.
pub(super) async fn run_autopilot_probe_with_shell(
    command: &str,
    cwd: &Path,
    max_tail: usize,
    timeout: Duration,
    shell: fn() -> String,
) -> serde_json::Value {
    let max_stream_bytes = AUTOPILOT_PROBE_STREAM_MAX_BYTES;
    run_autopilot_probe_capped(command, cwd, max_tail, timeout, shell, max_stream_bytes).await
}

pub(super) async fn run_autopilot_probe_capped(
    command: &str,
    cwd: &Path,
    max_tail: usize,
    timeout: Duration,
    shell: fn() -> String,
    max_stream_bytes: usize,
) -> serde_json::Value {
    let started = jiff::Timestamp::now();
    let output = tokio::time::timeout(timeout, async {
        let shell = lookup_shell_on_own_thread(shell).await?;
        let mut child = tokio::process::Command::new(shell);
        child.arg("-lc").arg(command).current_dir(cwd);
        run_bounded_command(&mut child, max_stream_bytes, StreamCaptureMode::Tail).await
    })
    .await;
    let finished = jiff::Timestamp::now();
    let (exit_code, ok, stdout_tail, stderr_tail) = match output {
        Ok(Ok(output)) => (
            output.status.code().unwrap_or(-1),
            output.status.success(),
            tail_chars(&String::from_utf8_lossy(&output.stdout.bytes), max_tail),
            tail_chars(&String::from_utf8_lossy(&output.stderr.bytes), max_tail),
        ),
        Ok(Err(err)) => (-1, false, String::new(), format!("spawn failed: {err}")),
        Err(_) => (
            -1,
            false,
            String::new(),
            format!("timed out after {}ms", timeout.as_millis()),
        ),
    };
    autopilot_probe_report(
        command,
        exit_code,
        ok,
        started,
        finished,
        stdout_tail,
        stderr_tail,
    )
}

fn is_valid_port_str(port: &str) -> bool {
    !port.is_empty()
        && !port.starts_with('0')
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn split_bracketed_authority(rest: &str) -> Option<&str> {
    let (host, after) = rest.split_once(']')?;
    if host.is_empty() || host.contains(['[', ']']) {
        return None;
    }
    if !after.is_empty() && !after.strip_prefix(':').is_some_and(is_valid_port_str) {
        return None;
    }
    Some(host)
}

fn split_unbracketed_authority(authority: &str) -> Option<(&str, bool)> {
    if authority.contains(['[', ']']) {
        return None;
    }
    match authority.split_once(':') {
        Some((host, port)) if !host.is_empty() && is_valid_port_str(port) => Some((host, false)),
        Some(_) => None,
        None => Some((authority, false)),
    }
}

fn split_contextlattice_authority(authority: &str) -> Option<(&str, bool)> {
    if authority.is_empty() || authority.contains(['@', '%']) {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        return split_bracketed_authority(rest).map(|host| (host, true));
    }
    split_unbracketed_authority(authority)
}

fn is_canonical_ipv4_octet(part: &str) -> bool {
    !part.is_empty()
        && !(part.len() > 1 && part.starts_with('0'))
        && part.bytes().all(|b| b.is_ascii_digit())
        && part.parse::<u8>().is_ok()
}

fn is_canonical_ipv4_loopback(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4 && parts[0] == "127" && parts.iter().copied().all(is_canonical_ipv4_octet)
}

fn is_raw_canonical_loopback_host(raw_host: &str, is_v6: bool) -> bool {
    if is_v6 {
        raw_host == "::1"
    } else {
        raw_host.eq_ignore_ascii_case("localhost") || is_canonical_ipv4_loopback(raw_host)
    }
}

fn parsed_contextlattice_host_is_loopback(host: &str) -> bool {
    let bare = host.trim_end_matches('.');
    if bare.eq_ignore_ascii_case("localhost") || bare.ends_with(".localhost") {
        return true;
    }
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    match unbracketed.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

fn has_disallowed_contextlattice_url_chars(raw: &str, trimmed: &str) -> bool {
    trimmed.is_empty()
        || raw.chars().any(char::is_control)
        || trimmed.chars().any(|c| c.is_whitespace() || c == '\\')
}

fn parse_contextlattice_scheme(trimmed: &str) -> Result<&str, String> {
    let Some((scheme, after)) = trimmed.split_once("://") else {
        return Err("ContextLattice URL must use http:// or https://".into());
    };
    if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
        Ok(after)
    } else {
        Err(format!(
            "ContextLattice URL scheme '{scheme}' is disallowed; use http:// or https://"
        ))
    }
}

fn validate_contextlattice_authority(after_scheme: &str) -> Result<bool, String> {
    if after_scheme.contains(['?', '#']) {
        return Err("ContextLattice URL must not contain query or fragment components".into());
    }
    let authority = after_scheme.split('/').next().unwrap_or(after_scheme);
    let Some((raw_host, is_v6)) = split_contextlattice_authority(authority) else {
        return Err(
            "ContextLattice URL must specify a valid host without embedded credentials".into(),
        );
    };
    Ok(is_raw_canonical_loopback_host(raw_host, is_v6))
}

pub(super) fn validate_contextlattice_base_url(
    raw: &str,
) -> Result<ValidatedContextLatticeBase, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if has_disallowed_contextlattice_url_chars(raw, trimmed) {
        return Err("ContextLattice URL contains empty or disallowed characters".into());
    }
    let after_scheme = parse_contextlattice_scheme(trimmed)?;
    let raw_is_loopback = validate_contextlattice_authority(after_scheme)?;
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|err| format!("Invalid ContextLattice URL: {err}"))?;
    let parsed_host = parsed.host_str().unwrap_or("");
    if parsed_contextlattice_host_is_loopback(parsed_host) != raw_is_loopback {
        return Err("ContextLattice URL uses a non-canonical loopback host alias".into());
    }
    Ok(ValidatedContextLatticeBase {
        base_url: trimmed.to_string(),
        is_loopback: raw_is_loopback,
    })
}

pub(super) fn build_contextlattice_http_client(
    is_loopback: bool,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(CONTEXTLATTICE_PREFLIGHT_CONNECT_TIMEOUT)
        .timeout(CONTEXTLATTICE_PREFLIGHT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false);
    if is_loopback {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &CONTEXTLATTICE_LOOPBACK_ADDRS);
    }
    builder.build()
}

fn check_contextlattice_response(
    result: Result<reqwest::Response, reqwest::Error>,
) -> Result<reqwest::Response, String> {
    let resp = result.map_err(|err| err.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP status {}", resp.status()));
    }
    Ok(resp)
}

async fn fetch_contextlattice_health(
    client: &reqwest::Client,
    base: &str,
) -> (bool, serde_json::Value, Vec<String>) {
    let health_result =
        check_contextlattice_response(client.get(format!("{base}/health")).send().await);
    match health_result {
        Ok(resp) => match read_bounded_http_json_raw::<serde_json::Value>(
            resp,
            CONTEXTLATTICE_PREFLIGHT_MAX_JSON_BYTES,
        )
        .await
        {
            Ok(value) => {
                let ok = value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                (ok, value, Vec::new())
            }
            Err(err) => (
                false,
                serde_json::json!({}),
                vec![format!("health_json_parse_failed: {err}")],
            ),
        },
        Err(err) => (
            false,
            serde_json::json!({}),
            vec![format!("health_request_failed: {err}")],
        ),
    }
}

async fn fetch_contextlattice_search(
    client: &reqwest::Client,
    base: &str,
    warnings: &mut Vec<String>,
) -> serde_json::Value {
    let search_payload = serde_json::json!({
        "agent_id": std::env::var("CONTEXTLATTICE_AGENT_ID").unwrap_or_else(|_| "codex_gpt5".to_string()),
        "query": "reformed-agent contextlattice intelligence preflight",
        "limit": 2,
        "retrieval_mode": "fast",
    });
    let search_result = check_contextlattice_response(
        client
            .post(format!("{base}/memory/search"))
            .json(&search_payload)
            .send()
            .await,
    );
    match search_result {
        Ok(resp) => {
            match read_bounded_http_bytes_raw(resp, CONTEXTLATTICE_PREFLIGHT_MAX_JSON_BYTES).await {
                Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|err| {
                    warnings.push(format!("search_json_parse_failed: {err}"));
                    serde_json::json!({})
                }),
                // An answer that was not read in full may have said it was degraded.
                Err(err) => {
                    warnings.push(format!("search_json_parse_failed: {err}"));
                    serde_json::json!({ "degraded": true })
                }
            }
        }
        Err(err) => {
            warnings.push(format!("search_request_failed: {err}"));
            serde_json::json!({})
        }
    }
}

fn build_contextlattice_preflight_payload(
    health_json: serde_json::Value,
    search_json: &serde_json::Value,
    warnings: Vec<String>,
) -> (serde_json::Value, bool) {
    let degraded = search_json
        .get("degraded")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let retrieval = search_json
        .get("retrieval_debug")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let pending_total = health_json
        .pointer("/telemetry/queueDepth")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let payload = serde_json::json!({
        "health": health_json,
        "warnings": warnings,
        "context_pack": {
            "retrieval": retrieval,
            "result_state": search_json.get("result_state").cloned().unwrap_or(serde_json::Value::Null),
            "degraded": degraded,
        },
        "status": {
            "queue": {
                "pendingTotal": pending_total,
            }
        }
    });
    (payload, degraded)
}

async fn run_contextlattice_preflight_with_validated_base<E: std::fmt::Display>(
    base: &str,
    client_result: Result<reqwest::Client, E>,
    started: jiff::Timestamp,
) -> serde_json::Value {
    let shown = hermes_core::redact_base_url(base);
    let command = format!("GET {shown}/health + POST {shown}/memory/search");
    let client = match client_result {
        Ok(client) => client,
        Err(err) => {
            return autopilot_probe_report(
                &command,
                -1,
                false,
                started,
                jiff::Timestamp::now(),
                String::new(),
                format!("ContextLattice HTTP client build failed: {err}"),
            );
        }
    };
    let (health_ok, health_json, mut warnings) = fetch_contextlattice_health(&client, base).await;
    let search_json = fetch_contextlattice_search(&client, base, &mut warnings).await;
    let (payload, degraded) =
        build_contextlattice_preflight_payload(health_json, &search_json, warnings);
    let stdout_tail = serde_json::to_string_pretty(&payload).unwrap_or_default();
    let ok = health_ok && !degraded;
    autopilot_probe_report(
        &command,
        if ok { 0 } else { 1 },
        ok,
        started,
        jiff::Timestamp::now(),
        tail_chars(&stdout_tail, 240_000),
        String::new(),
    )
}

async fn run_contextlattice_preflight_with_builder<E, F>(
    raw_base: &str,
    build_client: F,
) -> serde_json::Value
where
    E: std::fmt::Display,
    F: FnOnce(bool) -> Result<reqwest::Client, E>,
{
    let started = jiff::Timestamp::now();
    let validated = match validate_contextlattice_base_url(raw_base) {
        Ok(validated) => validated,
        Err(reason) => {
            return autopilot_probe_report(
                "ContextLattice preflight (rejected URL)",
                -1,
                false,
                started,
                jiff::Timestamp::now(),
                String::new(),
                reason,
            );
        }
    };
    run_contextlattice_preflight_with_validated_base(
        &validated.base_url,
        build_client(validated.is_loopback),
        started,
    )
    .await
}

pub(super) async fn run_contextlattice_preflight_for_url(raw_base: &str) -> serde_json::Value {
    run_contextlattice_preflight_with_builder(raw_base, build_contextlattice_http_client).await
}

pub(super) async fn run_contextlattice_preflight_section() -> serde_json::Value {
    run_contextlattice_preflight_for_url(&contextlattice_orchestrator_url()).await
}

#[cfg(test)]
pub(super) async fn run_contextlattice_preflight_with_client<E: std::fmt::Display>(
    client_result: Result<reqwest::Client, E>,
) -> serde_json::Value {
    run_contextlattice_preflight_with_builder(&contextlattice_orchestrator_url(), |_| client_result)
        .await
}
