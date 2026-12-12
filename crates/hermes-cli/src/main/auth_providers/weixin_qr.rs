const WEIXIN_MAX_BODY_BYTES: usize = 64 * 1024;
const WEIXIN_USER_AGENT: &str = concat!("hermes-agent/", env!("CARGO_PKG_VERSION"));
const WEIXIN_ALLOWED_HOSTS: &[&str] = &["weixin.qq.com", ".weixin.qq.com"];
const WEIXIN_DISPLAY_HOSTS: &[&str] = &["weixin.qq.com", ".weixin.qq.com", ".qq.com"];
const WEIXIN_WINDOWS_RESERVED_STEMS: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn weixin_default_http_policy() -> hermes_cli::auth_http::AuthHttpPolicy {
    hermes_cli::auth_http::AuthHttpPolicy::new(
        std::time::Duration::from_secs(10),
        std::time::Duration::from_secs(35),
        WEIXIN_MAX_BODY_BYTES,
        WEIXIN_USER_AGENT,
    )
}

fn validate_weixin_account_id(account_id: &str) -> Result<&str, AgentError> {
    let valid_chars = !account_id.is_empty()
        && account_id.len() <= 128
        && !account_id.starts_with('.')
        && !account_id.ends_with('.')
        && !account_id.contains("..")
        && account_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'));
    if !valid_chars {
        return Err(AgentError::Config("invalid Weixin account_id".to_string()));
    }
    let stem = account_id
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if WEIXIN_WINDOWS_RESERVED_STEMS.contains(&stem.as_str()) {
        return Err(AgentError::Config("invalid Weixin account_id".to_string()));
    }
    Ok(account_id)
}

fn weixin_account_file_path(account_id: &str) -> Result<PathBuf, AgentError> {
    let safe_id = validate_weixin_account_id(account_id)?;
    Ok(hermes_home()
        .join("weixin")
        .join("accounts")
        .join(format!("{safe_id}.json")))
}

fn load_persisted_weixin_token(account_id: &str) -> Option<String> {
    let p = weixin_account_file_path(account_id).ok()?;
    let s = std::fs::read_to_string(p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&s).ok()?;
    v.get("token")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(String::from)
}

fn save_persisted_weixin_account(
    account_id: &str,
    token: &str,
    base_url: Option<&str>,
    user_id: Option<&str>,
) -> Result<(), AgentError> {
    let safe_id = validate_weixin_account_id(account_id)?;
    let dir = hermes_home().join("weixin").join("accounts");
    hermes_config::create_dir_owner_only(&dir)
        .map_err(|e| AgentError::Io(format!("create weixin account dir: {e}")))?;
    let p = dir.join(format!("{safe_id}.json"));
    let payload = serde_json::json!({
        "token": token,
        "base_url": base_url.unwrap_or(""),
        "user_id": user_id.unwrap_or(""),
        "saved_at": hermes_core::time::now_rfc3339(),
    });
    hermes_config::atomic_write_owner_only(&p, payload.to_string().as_bytes())
        .map_err(|e| AgentError::Io(format!("write weixin account file: {e}")))?;
    Ok(())
}

fn weixin_login_base_url_from_disk(disk: &hermes_config::GatewayConfig) -> String {
    platform_extra_first_non_empty(disk, "weixin", &["base_url"])
        .or_else(|| raw_non_empty_env("WEIXIN_BASE_URL"))
        .unwrap_or_else(|| "https://ilinkai.weixin.qq.com".to_string())
}

fn weixin_login_endpoints_from_disk(disk: &hermes_config::GatewayConfig) -> (String, String) {
    let start_ep = platform_extra_first_non_empty(
        disk,
        "weixin",
        &["qr_get_bot_qrcode_endpoint", "qr_start_endpoint"],
    )
    .unwrap_or_else(|| "ilink/bot/get_bot_qrcode".to_string());
    let poll_ep = platform_extra_first_non_empty(
        disk,
        "weixin",
        &["qr_get_qrcode_status_endpoint", "qr_poll_endpoint"],
    )
    .unwrap_or_else(|| "ilink/bot/get_qrcode_status".to_string());
    (start_ep, poll_ep)
}

fn weixin_extract_string(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = v.get(*key).and_then(|x| x.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn weixin_endpoint_allowed(
    candidate: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    initial_base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    #[cfg(test)] test_redirect_origin: Option<&hermes_cli::auth_http::ValidatedHttpEndpoint>,
) -> bool {
    if initial_base.is_https() && !candidate.is_https() {
        return false;
    }
    if candidate.is_https()
        && hermes_cli::auth_http::host_matches_allowlist(candidate.host_str(), WEIXIN_ALLOWED_HOSTS)
    {
        return true;
    }
    if candidate.origin_key() == initial_base.origin_key() {
        return true;
    }
    #[cfg(test)]
    if test_redirect_origin.is_some_and(|allowed| {
        candidate.origin_key() == allowed.origin_key()
            && candidate.is_https() == initial_base.is_https()
    }) {
        return true;
    }
    false
}

fn validate_weixin_redirect_host(
    raw: &str,
    initial_base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    #[cfg(test)] test_redirect_origin: Option<&hermes_cli::auth_http::ValidatedHttpEndpoint>,
) -> Result<hermes_cli::auth_http::ValidatedHttpEndpoint, AgentError> {
    if raw.is_empty()
        || raw.trim() != raw
        || raw.contains(['/', '?', '#', '@', '%', '\\'])
    {
        return Err(AgentError::Config(
            "weixin qr redirect_host rejected".to_string(),
        ));
    }
    let scheme = if initial_base.is_https() {
        "https"
    } else {
        "http"
    };
    let candidate = hermes_cli::auth_http::validate_http_url(&format!("{scheme}://{raw}"), false)
        .or_else(|_| hermes_cli::auth_http::validate_https_host(raw))
        .map_err(|_| AgentError::Config("weixin qr redirect_host rejected".to_string()))?;
    #[cfg(test)]
    let allowed = weixin_endpoint_allowed(&candidate, initial_base, test_redirect_origin);
    #[cfg(not(test))]
    let allowed = weixin_endpoint_allowed(&candidate, initial_base);
    if !allowed {
        return Err(AgentError::Config(
            "weixin qr redirect_host outside allowlist".to_string(),
        ));
    }
    Ok(candidate)
}

fn validate_weixin_confirmed_baseurl(
    raw: &str,
    initial_base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
) -> Result<String, AgentError> {
    let candidate = hermes_cli::auth_http::validate_http_url(raw, false)
        .map_err(|_| AgentError::Config("weixin qr confirmed baseurl invalid".to_string()))?;
    #[cfg(test)]
    let allowed = weixin_endpoint_allowed(&candidate, initial_base, None);
    #[cfg(not(test))]
    let allowed = weixin_endpoint_allowed(&candidate, initial_base);
    if !allowed {
        return Err(AgentError::Config(
            "weixin qr confirmed baseurl outside allowlist".to_string(),
        ));
    }
    Ok(candidate.as_str().trim_end_matches('/').to_string())
}

fn weixin_request_deadline(
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    flow_deadline: tokio::time::Instant,
) -> tokio::time::Instant {
    hermes_cli::auth_http::compute_deadline(policy.total_timeout)
        .map_or(flow_deadline, |cap| cap.min(flow_deadline))
}

fn weixin_join_ep(
    base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    rel_path: &str,
    query: &[(&str, &str)],
) -> Result<hermes_cli::auth_http::ValidatedHttpEndpoint, AgentError> {
    hermes_cli::auth_http::join_endpoint_path(base, rel_path, query)
        .map_err(|e| AgentError::Config(format!("weixin qr endpoint invalid: {e}")))
}

async fn fetch_weixin_qr(
    base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    start_ep: &str,
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    flow_deadline: tokio::time::Instant,
) -> Result<serde_json::Value, AgentError> {
    let endpoint = weixin_join_ep(base, start_ep, &[("bot_type", "3")])?;
    let req_deadline = weixin_request_deadline(policy, flow_deadline);
    hermes_cli::auth_http::send_bounded_json(&endpoint, policy, req_deadline, |client, url| {
        client.get(url)
    })
    .await
    .map_err(|err| match err {
        hermes_cli::auth_http::AuthHttpError::InvalidJson => {
            AgentError::Io(format!("weixin qr get_bot_qrcode parse failed: {err}"))
        }
        hermes_cli::auth_http::AuthHttpError::Transport
        | hermes_cli::auth_http::AuthHttpError::ClientBuild => {
            AgentError::Io(format!("weixin qr get_bot_qrcode request failed: {err}"))
        }
        other => AgentError::Config(format!("weixin qr get_bot_qrcode failed: {other}")),
    })
}

fn is_strict_weixin_opaque_qrcode(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 256
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn parse_and_display_weixin_qr(
    qr_json: &serde_json::Value,
    initial_base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    missing_msg: &'static str,
) -> Result<String, AgentError> {
    let qrcode_value = qr_json
        .get("qrcode")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AgentError::Config(missing_msg.to_string()))?
        .to_string();
    hermes_cli::auth_http::validate_terminal_text(&qrcode_value, "qrcode", 512)
        .map_err(|e| AgentError::Config(format!("weixin qr invalid qrcode: {e}")))?;
    let raw_img = qr_json
        .get("qrcode_img_content")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty());
    let scan_data = if let Some(raw_url) = raw_img {
        let safe_url = hermes_cli::auth_http::validate_display_url(
            raw_url,
            WEIXIN_DISPLAY_HOSTS,
            Some(initial_base),
        )
        .map_err(|e| AgentError::Config(format!("weixin qr untrusted display URL: {e}")))?;
        println!("{safe_url}");
        safe_url
    } else if is_strict_weixin_opaque_qrcode(&qrcode_value) {
        qrcode_value.clone()
    } else {
        return Err(AgentError::Config(
            "weixin qr untrusted fallback qrcode payload".to_string(),
        ));
    };
    render_qr_to_terminal(&scan_data);
    Ok(qrcode_value)
}

fn parse_weixin_confirmed_payload(
    poll_json: &serde_json::Value,
    initial_base: &hermes_cli::auth_http::ValidatedHttpEndpoint,
) -> Result<(String, String, String, String), AgentError> {
    let account_id =
        weixin_extract_string(poll_json, &["ilink_bot_id", "account_id"]).unwrap_or_default();
    let token = weixin_extract_string(poll_json, &["bot_token", "token"]).unwrap_or_default();
    if account_id.is_empty() || token.is_empty() {
        return Err(AgentError::Config(
            "weixin qr confirmed but payload missing ilink_bot_id/bot_token".to_string(),
        ));
    }
    validate_weixin_account_id(&account_id)?;
    hermes_cli::auth_http::validate_terminal_text(&token, "bot_token", 4096)
        .map_err(|e| AgentError::Config(format!("weixin qr invalid bot_token: {e}")))?;
    let resolved_base_url = match poll_json
        .get("baseurl")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
    {
        Some(raw) => validate_weixin_confirmed_baseurl(raw, initial_base)?,
        None => initial_base.as_str().trim_end_matches('/').to_string(),
    };
    let user_id =
        weixin_extract_string(poll_json, &["ilink_user_id", "user_id"]).unwrap_or_default();
    Ok((account_id, token, resolved_base_url, user_id))
}

async fn weixin_qr_login_flow(
    base_url: &str,
    start_ep: &str,
    poll_ep: &str,
    account_id_hint: Option<&str>,
) -> Result<(String, String, String, String), AgentError> {
    weixin_qr_login_flow_with_timing(
        base_url,
        start_ep,
        poll_ep,
        account_id_hint,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(480),
    )
    .await
}

async fn weixin_qr_login_flow_with_timing(
    base_url: &str,
    start_ep: &str,
    poll_ep: &str,
    _account_id_hint: Option<&str>,
    poll_interval: std::time::Duration,
    timeout: std::time::Duration,
) -> Result<(String, String, String, String), AgentError> {
    weixin_qr_login_flow_with_policy(
        base_url,
        start_ep,
        poll_ep,
        poll_interval,
        timeout,
        &weixin_default_http_policy(),
        #[cfg(test)]
        None,
    )
    .await
}

struct WeixinPollState<'a> {
    initial_base: &'a hermes_cli::auth_http::ValidatedHttpEndpoint,
    current_base: hermes_cli::auth_http::ValidatedHttpEndpoint,
    #[cfg(test)]
    test_redirect_origin: Option<&'a hermes_cli::auth_http::ValidatedHttpEndpoint>,
    start_ep: &'a str,
    qrcode_value: String,
    refresh_count: u8,
    policy: &'a hermes_cli::auth_http::AuthHttpPolicy,
    deadline: tokio::time::Instant,
}

async fn refresh_weixin_qr_state(state: &mut WeixinPollState<'_>) -> Result<(), AgentError> {
    state.refresh_count = state.refresh_count.saturating_add(1);
    if state.refresh_count > 3 {
        return Err(AgentError::Config(
            "weixin qr expired too many times".to_string(),
        ));
    }
    println!("二维码已过期，正在刷新... ({}/3)", state.refresh_count);
    state.current_base = state.initial_base.clone();
    let next_qr =
        fetch_weixin_qr(state.initial_base, state.start_ep, state.policy, state.deadline).await?;
    state.qrcode_value = parse_and_display_weixin_qr(
        &next_qr,
        state.initial_base,
        "weixin qr refresh missing qrcode",
    )?;
    Ok(())
}

async fn apply_weixin_poll_status(
    poll_json: &serde_json::Value,
    state: &mut WeixinPollState<'_>,
) -> Result<Option<(String, String, String, String)>, AgentError> {
    let status = weixin_extract_string(poll_json, &["status"])
        .ok_or_else(|| AgentError::Config("weixin qr poll missing status".to_string()))?
        .to_ascii_lowercase();
    match status.as_str() {
        "wait" => Ok(None),
        "scaned" => {
            println!("已扫码，请在微信里确认...");
            Ok(None)
        }
        "scaned_but_redirect" => {
            let raw_host = poll_json
                .get("redirect_host")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            #[cfg(test)]
            let next_base = validate_weixin_redirect_host(
                raw_host,
                state.initial_base,
                state.test_redirect_origin,
            )?;
            #[cfg(not(test))]
            let next_base = validate_weixin_redirect_host(raw_host, state.initial_base)?;
            state.current_base = next_base;
            Ok(None)
        }
        "expired" => {
            refresh_weixin_qr_state(state).await?;
            Ok(None)
        }
        "confirmed" => parse_weixin_confirmed_payload(poll_json, state.initial_base).map(Some),
        _ => Err(AgentError::Config(
            "weixin qr poll unexpected status".to_string(),
        )),
    }
}

async fn send_weixin_poll(
    state: &WeixinPollState<'_>,
    poll_ep: &str,
) -> Result<Option<serde_json::Value>, AgentError> {
    let poll_endpoint =
        weixin_join_ep(&state.current_base, poll_ep, &[("qrcode", &state.qrcode_value)])?;
    let req_deadline = weixin_request_deadline(state.policy, state.deadline);
    match hermes_cli::auth_http::send_bounded_json(
        &poll_endpoint,
        state.policy,
        req_deadline,
        |client, url| client.get(url),
    )
    .await
    {
        Ok(v) => Ok(Some(v)),
        Err(err) => {
            if hermes_cli::auth_http::remaining_budget(state.deadline).is_err() {
                return Err(AgentError::Config("weixin qr login timed out".to_string()));
            }
            if err.is_transient() {
                return Ok(None);
            }
            Err(AgentError::Config(format!("weixin qr poll failed: {err}")))
        }
    }
}

async fn weixin_qr_login_flow_with_policy(
    base_url: &str,
    start_ep: &str,
    poll_ep: &str,
    poll_interval: std::time::Duration,
    timeout: std::time::Duration,
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    #[cfg(test)] test_redirect_origin: Option<&hermes_cli::auth_http::ValidatedHttpEndpoint>,
) -> Result<(String, String, String, String), AgentError> {
    let deadline = hermes_cli::auth_http::compute_deadline(timeout)
        .map_err(|_| AgentError::Config("weixin qr login timed out".to_string()))?;
    let initial_base = hermes_cli::auth_http::validate_http_url(base_url, false)
        .map_err(|e| AgentError::Config(format!("weixin qr invalid base_url: {e}")))?;
    let _ = weixin_join_ep(&initial_base, poll_ep, &[])?;

    let qr_json = fetch_weixin_qr(&initial_base, start_ep, policy, deadline).await?;
    let qrcode_value =
        parse_and_display_weixin_qr(&qr_json, &initial_base, "weixin qr response missing qrcode")?;
    println!("\n请使用微信扫描二维码，并在手机端确认登录。");

    let mut state = WeixinPollState {
        initial_base: &initial_base,
        current_base: initial_base.clone(),
        #[cfg(test)]
        test_redirect_origin,
        start_ep,
        qrcode_value,
        refresh_count: 0,
        policy,
        deadline,
    };
    loop {
        hermes_cli::auth_http::sleep_bounded(poll_interval, deadline)
            .await
            .map_err(|_| AgentError::Config("weixin qr login timed out".to_string()))?;
        let Some(poll_json) = send_weixin_poll(&state, poll_ep).await? else {
            continue;
        };
        if let Some(confirmed) = apply_weixin_poll_status(&poll_json, &mut state).await? {
            return Ok(confirmed);
        }
    }
}
