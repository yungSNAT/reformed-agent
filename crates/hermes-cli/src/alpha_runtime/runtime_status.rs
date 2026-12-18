pub fn set_contextlattice_policy_mode(mode: &str) -> Result<ContextLatticePolicy, AgentError> {
    let mut policy = load_contextlattice_policy()?;
    match mode.trim().to_ascii_lowercase().as_str() {
        "max" | "strict" => {
            policy.preflight_required = true;
            policy.auto_context_pack_on_mission_start = true;
            policy.degradation_aware_planning = true;
            policy.readback_verification_required = true;
            policy.include_grounding_required = true;
            policy.include_retrieval_debug_for_execution = true;
            policy.broaden_scope_on_zero_hits = true;
            policy.scoped_recency_pass_before_finalize = true;
            policy.contradiction_check_across_layers = true;
            policy.numeric_fact_verbatim_copy = true;
            policy.objective_analytics_writeback_required = true;
            policy.required_project_scoping = true;
            policy.checkpoint_payload_requires_project_file_topic = true;
            policy.preferred_retrieval_mode = "deep".to_string();
            policy.deep_retry_budget_secs = vec![120, 180, 240];
            policy.regular_retry_budget_secs = vec![120, 180];
        }
        "balanced" => {
            policy.preflight_required = true;
            policy.auto_context_pack_on_mission_start = true;
            policy.degradation_aware_planning = true;
            policy.readback_verification_required = true;
            policy.include_grounding_required = true;
            policy.include_retrieval_debug_for_execution = true;
            policy.broaden_scope_on_zero_hits = true;
            policy.scoped_recency_pass_before_finalize = true;
            policy.contradiction_check_across_layers = true;
            policy.numeric_fact_verbatim_copy = true;
            policy.objective_analytics_writeback_required = true;
            policy.required_project_scoping = true;
            policy.checkpoint_payload_requires_project_file_topic = true;
            policy.preferred_retrieval_mode = "balanced".to_string();
            policy.deep_retry_budget_secs = vec![90, 120, 180];
            policy.regular_retry_budget_secs = vec![90, 120];
        }
        "speed" | "fast" => {
            policy.preflight_required = true;
            policy.auto_context_pack_on_mission_start = true;
            policy.degradation_aware_planning = true;
            policy.readback_verification_required = true;
            policy.include_grounding_required = true;
            policy.include_retrieval_debug_for_execution = false;
            policy.broaden_scope_on_zero_hits = true;
            policy.scoped_recency_pass_before_finalize = true;
            policy.contradiction_check_across_layers = true;
            policy.numeric_fact_verbatim_copy = true;
            policy.objective_analytics_writeback_required = true;
            policy.required_project_scoping = true;
            policy.checkpoint_payload_requires_project_file_topic = true;
            policy.preferred_retrieval_mode = "fast".to_string();
            policy.deep_retry_budget_secs = vec![60, 90, 120];
            policy.regular_retry_budget_secs = vec![60, 90];
        }
        _ => {
            return Err(AgentError::Config(
                "unknown contextlattice policy mode; expected one of: max|strict|balanced|fast|speed"
                    .to_string(),
            ));
        }
    }
    set_contextlattice_policy(policy)
}

pub fn enqueue_loop_event(
    loop_id: &str,
    event_type: &str,
    payload: &str,
) -> Result<LoopQueueEvent, AgentError> {
    ensure_alpha_runtime_bootstrap(false)?;
    let source = format!(
        "{}|{}|{}|{}",
        loop_id.trim(),
        event_type.trim(),
        payload.trim(),
        now_rfc3339()
    );
    let digest = Sha256::digest(source.as_bytes());
    let id = format!("evt-{}", &hex::encode(digest)[..12]);
    let fingerprint = hex::encode(Sha256::digest(
        format!(
            "{}|{}|{}",
            loop_id.trim(),
            event_type.trim(),
            payload.trim()
        )
        .as_bytes(),
    ));
    let event = LoopQueueEvent {
        id,
        created_at: now_rfc3339(),
        loop_id: loop_id.trim().to_string(),
        event_type: event_type.trim().to_string(),
        status: "queued".to_string(),
        payload: payload.trim().to_string(),
        fingerprint,
    };
    let line = serde_json::to_string(&event)
        .map_err(|e| AgentError::Config(format!("serialize queue event failed: {}", e)))?;
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(loop_queue_path())
        .map_err(|e| AgentError::Io(format!("open queue file failed: {}", e)))?;
    writeln!(file, "{}", line)
        .map_err(|e| AgentError::Io(format!("append queue failed: {}", e)))?;
    Ok(event)
}

fn load_queue_events() -> Result<Vec<LoopQueueEvent>, AgentError> {
    ensure_alpha_runtime_bootstrap(false)?;
    let path = loop_queue_path();
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| AgentError::Io(format!("read {} failed: {}", path.display(), e)))?;
    let mut events = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<LoopQueueEvent>(line) {
            events.push(ev);
        }
    }
    Ok(events)
}

fn write_queue_events(events: &[LoopQueueEvent]) -> Result<(), AgentError> {
    let serialized = events
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| AgentError::Config(format!("serialize queue events failed: {}", e)))?
        .join("\n");
    let body = if serialized.is_empty() {
        String::new()
    } else {
        format!("{}\n", serialized)
    };
    std::fs::write(loop_queue_path(), body)
        .map_err(|e| AgentError::Io(format!("write queue failed: {}", e)))
}

pub fn recover_orphan_loop_events(max_age_secs: i64) -> Result<usize, AgentError> {
    let mut events = load_queue_events()?;
    let now = Timestamp::now();
    let mut updated = 0usize;
    for ev in &mut events {
        if ev.status != "running" {
            continue;
        }
        if let Some(ts) = hermes_core::time::parse_rfc3339(&ev.created_at) {
            if now.duration_since(ts).as_secs() > max_age_secs {
                ev.status = "orphaned".to_string();
                updated = updated.saturating_add(1);
            }
        }
    }
    if updated > 0 {
        write_queue_events(&events)?;
    }
    Ok(updated)
}

pub fn replay_loop_queue(limit: usize) -> Result<usize, AgentError> {
    let mut events = load_queue_events()?;
    let mut seen = HashSet::new();
    let mut replayed = 0usize;
    for ev in &mut events {
        if replayed >= limit {
            break;
        }
        if ev.status != "queued" && ev.status != "orphaned" {
            continue;
        }
        if !seen.insert(ev.fingerprint.clone()) {
            ev.status = "deduped".to_string();
            continue;
        }
        ev.status = "replayed".to_string();
        replayed = replayed.saturating_add(1);
    }
    write_queue_events(&events)?;
    Ok(replayed)
}

pub fn refresh_loop_runtime_state(
    loops: &[LoopDefinition],
    background_counts: (usize, usize, usize, usize),
) -> Result<LoopRuntimeState, AgentError> {
    let (queued, running, completed, failed) = background_counts;
    let events = load_queue_events().unwrap_or_default();
    let queue_pending = events.iter().filter(|ev| ev.status == "queued").count();
    let queue_replayable = events
        .iter()
        .filter(|ev| ev.status == "queued" || ev.status == "orphaned")
        .count();
    let orphaned_events = events.iter().filter(|ev| ev.status == "orphaned").count();

    let mut loop_entries = Vec::with_capacity(loops.len());
    for lp in loops {
        let total = completed.saturating_add(failed).max(1);
        let health_score = ((completed as f64) / (total as f64)).clamp(0.0, 1.0);
        let status = if failed > completed {
            "degraded"
        } else if running > 0 {
            "running"
        } else if queued > 0 {
            "queued"
        } else {
            "healthy"
        };
        loop_entries.push(LoopRuntimeEntry {
            id: lp.id.clone(),
            last_status: status.to_string(),
            last_started_at: None,
            last_finished_at: None,
            success_count: completed as u64,
            failure_count: failed as u64,
            health_score,
        });
    }

    let state = LoopRuntimeState {
        updated_at: now_rfc3339(),
        loops: loop_entries,
        queue_pending,
        queue_replayable,
        orphaned_events,
    };
    write_json_file(&loop_runtime_path(), &state)?;
    Ok(state)
}

fn has_disallowed_url_chars(raw: &str) -> bool {
    let bad = |c: char| c.is_control() || c.is_whitespace() || c == '\\';
    raw.is_empty() || raw.contains(['?', '#']) || raw.chars().any(bad)
}

fn extract_raw_url_host(raw: &str) -> Option<&str> {
    let auth = raw.split_once("://")?.1.split('/').next()?;
    if auth.is_empty() || auth.contains(['@', '%']) || auth.ends_with(':') {
        return None;
    }
    if auth.starts_with('[') {
        return auth.find(']').map(|end| &auth[..=end]);
    }
    auth.split(':').next()
}

fn is_canonical_host_match(raw_host: &str, url: &reqwest::Url) -> Option<bool> {
    let host = url.host_str().unwrap_or("");
    let bare = host.trim_end_matches('.');
    let (canon, any) = match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => (ip.is_loopback(), ip.is_loopback()),
        Ok(std::net::IpAddr::V6(ip)) => (
            host == "[::1]",
            ip.is_loopback() || ip.to_ipv4().is_some_and(|v4| v4.is_loopback()),
        ),
        Err(_) => (
            host == "localhost",
            bare == "localhost" || bare.ends_with(".localhost"),
        ),
    };
    (raw_host.eq_ignore_ascii_case(host) && url.port() != Some(0) && canon == any).then_some(canon)
}

pub(crate) fn validate_endpoint_url(raw: &str) -> Result<(reqwest::Url, bool), &'static str> {
    if has_disallowed_url_chars(raw) {
        return Err("invalid endpoint URL");
    }
    let raw_host = extract_raw_url_host(raw).ok_or("invalid endpoint URL")?;
    let url = reqwest::Url::parse(raw).map_err(|_| "invalid endpoint URL")?;
    let loopback = is_canonical_host_match(raw_host, &url).ok_or("non-canonical endpoint URL")?;
    if url.scheme() == "https" || (url.scheme() == "http" && loopback) {
        return Ok((url, loopback));
    }
    Err("endpoint URL requires HTTPS or canonical loopback HTTP")
}

pub(crate) fn build_http_client(
    redirect: reqwest::redirect::Policy,
    loopback: bool,
    timeouts: (u64, u64),
) -> Result<reqwest::Client, reqwest::Error> {
    let mut b = reqwest::Client::builder()
        .redirect(redirect)
        .connect_timeout(std::time::Duration::from_secs(timeouts.0))
        .timeout(std::time::Duration::from_secs(timeouts.1));
    if loopback {
        let v4 = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let v6 = std::net::SocketAddr::from(([0u16, 0, 0, 0, 0, 0, 0, 1], 0));
        b = b.no_proxy().resolve_to_addrs("localhost", &[v4, v6]);
    }
    b.build()
}

pub(crate) fn map_client_err(err: reqwest::Error) -> AgentError {
    AgentError::Io(format!("HTTP client init failed: {err}"))
}

pub(crate) async fn read_bounded_body(
    mut resp: reqwest::Response,
    max: usize,
) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        let take = chunk.len().min(max.saturating_sub(buf.len()));
        buf.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            return Ok((buf, true));
        }
    }
    Ok((buf, false))
}

async fn read_health_status(base: &str, resp: reqwest::Response) -> String {
    let s = resp.status();
    match (s.is_redirection(), s.is_success()) {
        (true, _) => format!("contextlattice: unhealthy (status {s} redirect blocked)"),
        (_, false) => format!("contextlattice: unhealthy (status {s})"),
        _ => match read_bounded_body(resp, 16 * 1024).await {
            Ok((_, true)) => "contextlattice: unhealthy (response exceeds size limit)".into(),
            Ok((_, false)) => format!("contextlattice: healthy ({base})"),
            Err(e) => format!("contextlattice: unreachable ({})", e.without_url()),
        },
    }
}

async fn probe_contextlattice_health(
    base_url: &str,
    client_result: Result<reqwest::Client, reqwest::Error>,
) -> String {
    let client = match client_result {
        Ok(c) => c,
        Err(err) => return format!("contextlattice: client_error ({err})"),
    };
    let Ok((mut url, _)) = validate_endpoint_url(base_url) else {
        return "contextlattice: unreachable (invalid endpoint URL)".into();
    };
    url.set_path(&format!("{}/health", url.path().trim_end_matches('/')));
    match client.get(url).send().await {
        Ok(resp) => read_health_status(base_url, resp).await,
        Err(err) => format!("contextlattice: unreachable ({})", err.without_url()),
    }
}

fn resolve_contextlattice_base_url() -> String {
    let raw = std::env::var("CONTEXTLATTICE_ORCHESTRATOR_URL")
        .or_else(|_| std::env::var("MEMMCP_ORCHESTRATOR_URL"))
        .unwrap_or_else(|_| "http://127.0.0.1:8075".into());
    raw.trim_end_matches('/').to_string()
}

pub async fn contextlattice_status() -> ContextLatticeStatus {
    let u = resolve_contextlattice_base_url();
    let health_line = match validate_endpoint_url(&u) {
        Ok((_, lo)) => {
            let c = build_http_client(reqwest::redirect::Policy::none(), lo, (2, 2));
            probe_contextlattice_health(&u, c).await
        }
        Err(reason) => format!("contextlattice: unreachable ({reason})"),
    };
    let s = u.split_once('@').map_or(u.as_str(), |_| "<invalid-url>");
    let preflight_line =
        format!("contextlattice preflight: Rust-native memory write endpoint {s}/memory/write");
    ContextLatticeStatus {
        health_line,
        preflight_line,
    }
}

pub async fn provider_router_snapshot(limit: usize) -> Vec<ProviderRouteCandidate> {
    let mut rows = Vec::new();
    let client = default_client();
    client.fetch(false).await;
    let providers = curated_provider_slugs();

    for provider in providers {
        let models = provider_model_ids(provider).await;
        for model_id in models.into_iter().take(3) {
            let provider_model = format!("{}:{}", provider, model_id);
            let info = get_model_info(&provider_model).or_else(|| get_model_info(&model_id));
            let supports_tools = info.as_ref().map(|i| i.supports_tools).unwrap_or(true);
            let supports_reasoning = info.as_ref().map(|i| i.supports_reasoning).unwrap_or(false);
            let context_window = get_model_context_length(&provider_model);
            let mut score = 0.0f64;
            if supports_tools {
                score += 1.0;
            }
            if supports_reasoning {
                score += 1.0;
            }
            if context_window >= 128_000 {
                score += 1.0;
            }
            if provider.eq_ignore_ascii_case("nous") {
                score += 0.25;
            }
            rows.push(ProviderRouteCandidate {
                provider: provider.to_string(),
                model: model_id,
                score,
                supports_tools,
                supports_reasoning,
                context_window,
            });
        }
    }

    rows.sort_by(|a, b| b.score.total_cmp(&a.score));
    rows.truncate(limit.max(1));
    rows
}

pub fn recommend_reasoning_level_from_text(text: &str) -> &'static str {
    let lowered = text.to_ascii_lowercase();
    if [
        "security",
        "production",
        "money",
        "trading",
        "risk",
        "parity",
        "release",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
    {
        "xhigh"
    } else if ["debug", "implement", "architecture", "investigate"]
        .iter()
        .any(|needle| lowered.contains(needle))
    {
        "high"
    } else if ["summarize", "quick", "short", "list"]
        .iter()
        .any(|needle| lowered.contains(needle))
    {
        "low"
    } else {
        "medium"
    }
}

pub fn oauth_session_sentinel() -> Vec<OAuthTokenStatus> {
    let mut out = Vec::new();
    let path = hermes_config::hermes_home()
        .join("auth")
        .join("tokens.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return out;
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return out;
    };

    let mut push_status = |provider: String, expires_at: String| {
        let status = hermes_core::time::parse_rfc3339(&expires_at)
            .map(|ts| {
                let secs = ts.duration_since(Timestamp::now()).as_secs();
                if secs < 0 {
                    "expired"
                } else if secs < 3600 {
                    "expires<1h"
                } else if secs < 86_400 {
                    "expires<24h"
                } else {
                    "ok"
                }
            })
            .unwrap_or("unknown");
        out.push(OAuthTokenStatus {
            provider,
            expires_at,
            status: status.to_string(),
        });
    };

    if let Some(obj) = value.as_object() {
        if let Some(creds) = obj.get("credentials").and_then(|v| v.as_array()) {
            for cred in creds {
                let provider = cred
                    .get("provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("unknown")
                    .to_string();
                let expires = cred
                    .get("expires_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !expires.is_empty() {
                    push_status(provider, expires);
                }
            }
        } else {
            for (provider, entry) in obj {
                let expires = entry
                    .get("expires_at")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !expires.is_empty() {
                    push_status(provider.to_string(), expires);
                }
            }
        }
    }

    out.sort_by(|a, b| a.provider.cmp(&b.provider));
    out
}

include!("runtime_status_mission_board.rs");

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "runtime_status_coverage_gen.rs"]
mod coverage_gen_alpha_runtime_runtime_status;

#[path = "../commands/command_cli_chat_skills/publish_impl.rs"]
pub(crate) mod command_cli_chat_skills_publish;

#[cfg(test)]
#[path = "runtime_status_sec_tests.rs"]
mod runtime_status_sec_tests;
