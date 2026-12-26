// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

const QQBOT_MAX_BODY_BYTES: usize = 64 * 1024;
const QQBOT_USER_AGENT: &str = "ReformedAgent/qqbot-onboard";
const QQBOT_MAX_REFRESHES: usize = 3;

fn qqbot_default_http_policy() -> hermes_cli::auth_http::AuthHttpPolicy {
    hermes_cli::auth_http::AuthHttpPolicy::new(
        std::time::Duration::from_secs(10),
        std::time::Duration::from_secs(10),
        QQBOT_MAX_BODY_BYTES,
        QQBOT_USER_AGENT,
    )
}

fn qqbot_portal_host_from_disk(disk: &hermes_config::GatewayConfig) -> String {
    platform_extra_first_non_empty(disk, "qqbot", &["portal_host", "qq_portal_host"])
        .or_else(|| raw_non_empty_env("QQ_PORTAL_HOST"))
        .unwrap_or_else(|| "q.qq.com".to_string())
}

fn qqbot_onboard_endpoints_from_disk(disk: &hermes_config::GatewayConfig) -> (String, String) {
    let create_path = raw_non_empty_env("QQ_ONBOARD_CREATE_PATH")
        .or_else(|| {
            platform_extra_first_non_empty(
                disk,
                "qqbot",
                &["onboard_create_path", "qr_create_path"],
            )
        })
        .unwrap_or_else(|| "/lite/create_bind_task".to_string());
    let poll_path = raw_non_empty_env("QQ_ONBOARD_POLL_PATH")
        .or_else(|| {
            platform_extra_first_non_empty(disk, "qqbot", &["onboard_poll_path", "qr_poll_path"])
        })
        .unwrap_or_else(|| "/lite/poll_bind_result".to_string());

    (create_path, poll_path)
}

fn qqbot_generate_bind_key_base64() -> String {
    let mut key = [0u8; 32];
    rand::fill(&mut key[..]);
    BASE64_STANDARD.encode(key)
}

fn qqbot_extract_string(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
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

fn qqbot_extract_i64(v: &serde_json::Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(raw) = v.get(*key) {
            if let Some(parsed) = raw.as_i64() {
                return Some(parsed);
            }
            if let Some(parsed) = raw.as_str().and_then(|s| s.trim().parse::<i64>().ok()) {
                return Some(parsed);
            }
        }
    }
    None
}

fn qqbot_decrypt_secret(encrypted_base64: &str, key_base64: &str) -> Result<String, AgentError> {
    let key_bytes = BASE64_STANDARD.decode(key_base64.trim()).map_err(|e| {
        AgentError::Config(format!("qqbot qr decrypt: invalid bind key base64: {e}"))
    })?;
    if key_bytes.len() != 32 {
        return Err(AgentError::Config(format!(
            "qqbot qr decrypt: expected 32-byte key, got {}",
            key_bytes.len()
        )));
    }
    let encrypted_bytes = BASE64_STANDARD
        .decode(encrypted_base64.trim())
        .map_err(|e| {
            AgentError::Config(format!("qqbot qr decrypt: invalid encrypted secret: {e}"))
        })?;
    if encrypted_bytes.len() < 29 {
        return Err(AgentError::Config(
            "qqbot qr decrypt: encrypted payload too short".to_string(),
        ));
    }
    let nonce = aes_gcm::Nonce::from_slice(&encrypted_bytes[..12]);
    let cipher = <Aes256Gcm as aes_gcm::aead::KeyInit>::new_from_slice(&key_bytes)
        .expect("validated 32-byte AES-256 key");
    let plaintext = cipher
        .decrypt(nonce, &encrypted_bytes[12..])
        .map_err(|_| AgentError::Config("qqbot qr decrypt: decrypt failed".to_string()))?;
    String::from_utf8(plaintext)
        .map_err(|_| AgentError::Config("qqbot qr decrypt: invalid utf-8".to_string()))
}

fn qqbot_connect_url(task_id: &str) -> Result<String, AgentError> {
    hermes_cli::auth_http::validate_terminal_text(task_id, "task_id", 256)
        .map_err(|e| AgentError::Config(format!("qqbot invalid task_id: {e}")))?;
    Ok(format!(
        "https://q.qq.com/qqbot/openclaw/connect.html?task_id={}&_wv=2&source=hermes",
        urlencoding::encode(task_id)
    ))
}

fn qqbot_api_headers() -> reqwest::header::HeaderMap {
    use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, USER_AGENT};
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
    headers.insert(USER_AGENT, HeaderValue::from_static(QQBOT_USER_AGENT));
    headers
}

fn qqbot_join_https_url(
    host: &str,
    path: &str,
) -> Result<hermes_cli::auth_http::ValidatedHttpEndpoint, AgentError> {
    let base = hermes_cli::auth_http::validate_https_host(host)
        .map_err(|e| AgentError::Config(format!("qqbot invalid portal host: {e}")))?;
    hermes_cli::auth_http::join_endpoint_path(&base, path, &[])
        .map_err(|e| AgentError::Config(format!("qqbot invalid endpoint path: {e}")))
}

fn qqbot_request_deadline(
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    flow_deadline: tokio::time::Instant,
) -> tokio::time::Instant {
    hermes_cli::auth_http::compute_deadline(policy.total_timeout)
        .map_or(flow_deadline, |cap| cap.min(flow_deadline))
}

fn qqbot_map_create_error(err: hermes_cli::auth_http::AuthHttpError) -> AgentError {
    match err {
        hermes_cli::auth_http::AuthHttpError::TimedOut => {
            AgentError::Timeout("qqbot create_bind_task timed out".to_string())
        }
        hermes_cli::auth_http::AuthHttpError::Transport
        | hermes_cli::auth_http::AuthHttpError::ClientBuild => {
            AgentError::Io(format!("qqbot create_bind_task request failed: {err}"))
        }
        other => AgentError::Config(format!("qqbot create_bind_task failed: {other}")),
    }
}

async fn qqbot_create_bind_task(
    endpoint: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    key_base64: &str,
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    flow_deadline: tokio::time::Instant,
) -> Result<String, AgentError> {
    let req_deadline = qqbot_request_deadline(policy, flow_deadline);
    let payload: serde_json::Value = hermes_cli::auth_http::send_bounded_json(
        endpoint,
        policy,
        req_deadline,
        |client, url| {
            client
                .post(url)
                .headers(qqbot_api_headers())
                .json(&serde_json::json!({ "key": key_base64 }))
        },
    )
    .await
    .map_err(qqbot_map_create_error)?;

    let retcode = qqbot_extract_i64(&payload, &["retcode"]).unwrap_or(-1);
    if retcode != 0 {
        return Err(AgentError::Config(format!(
            "qqbot create_bind_task retcode={retcode}"
        )));
    }
    let task_id = payload
        .get("data")
        .and_then(|v| qqbot_extract_string(v, &["task_id"]))
        .ok_or_else(|| {
            AgentError::Config("qqbot create_bind_task missing data.task_id".to_string())
        })?;
    hermes_cli::auth_http::validate_terminal_text(&task_id, "task_id", 256)
        .map_err(|e| AgentError::Config(format!("qqbot create_bind_task invalid task_id: {e}")))?;
    Ok(task_id)
}

enum QqbotPollError {
    Transient,
    TimedOut,
    Permanent(AgentError),
}

fn qqbot_classify_poll_http_error(
    err: hermes_cli::auth_http::AuthHttpError,
    flow_deadline: tokio::time::Instant,
) -> QqbotPollError {
    if hermes_cli::auth_http::remaining_budget(flow_deadline).is_err() {
        return QqbotPollError::TimedOut;
    }
    if err.is_transient() {
        return QqbotPollError::Transient;
    }
    QqbotPollError::Permanent(AgentError::Config(format!(
        "qqbot poll_bind_result failed: {err}"
    )))
}

async fn qqbot_poll_bind_result(
    endpoint: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    task_id: &str,
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    flow_deadline: tokio::time::Instant,
) -> Result<(i64, String, String, String), QqbotPollError> {
    let req_deadline = qqbot_request_deadline(policy, flow_deadline);
    let payload: serde_json::Value = hermes_cli::auth_http::send_bounded_json(
        endpoint,
        policy,
        req_deadline,
        |client, url| {
            client
                .post(url)
                .headers(qqbot_api_headers())
                .json(&serde_json::json!({ "task_id": task_id }))
        },
    )
    .await
    .map_err(|err| qqbot_classify_poll_http_error(err, flow_deadline))?;

    let retcode = qqbot_extract_i64(&payload, &["retcode"]).unwrap_or(-1);
    if retcode != 0 {
        return Err(QqbotPollError::Permanent(AgentError::Config(format!(
            "qqbot poll_bind_result retcode={retcode}"
        ))));
    }
    let data = payload
        .get("data")
        .filter(|v| v.is_object())
        .ok_or_else(|| {
            QqbotPollError::Permanent(AgentError::Config(
                "qqbot poll_bind_result missing data object".to_string(),
            ))
        })?;
    let status = qqbot_extract_i64(data, &["status"]).ok_or_else(|| {
        QqbotPollError::Permanent(AgentError::Config(
            "qqbot poll_bind_result missing or malformed status".to_string(),
        ))
    })?;
    let app_id = qqbot_extract_string(data, &["bot_appid", "app_id"]).unwrap_or_default();
    let encrypted_secret =
        qqbot_extract_string(data, &["bot_encrypt_secret", "encrypt_secret"]).unwrap_or_default();
    let user_openid = qqbot_extract_string(data, &["user_openid"]).unwrap_or_default();
    Ok((status, app_id, encrypted_secret, user_openid))
}

async fn qqbot_qr_login_flow(
    portal_host: &str,
    create_path: &str,
    poll_path: &str,
    timeout_seconds: u64,
) -> Result<(String, String, String), AgentError> {
    let create_ep = qqbot_join_https_url(portal_host, create_path)?;
    let poll_ep = qqbot_join_https_url(portal_host, poll_path)?;
    qqbot_qr_login_with_endpoints(
        &create_ep,
        &poll_ep,
        timeout_seconds,
        std::time::Duration::from_secs(2),
        &qqbot_default_http_policy(),
    )
    .await
}

fn qqbot_timeout_error(timeout_seconds: u64) -> AgentError {
    AgentError::Timeout(format!("qqbot qr login timed out after {timeout_seconds}s"))
}

async fn qqbot_poll_until_settled(
    poll_ep: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    task_id: &str,
    bind_key: &str,
    timeout_seconds: u64,
    poll_interval: std::time::Duration,
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
    deadline: tokio::time::Instant,
) -> Result<Option<(String, String, String)>, AgentError> {
    loop {
        if hermes_cli::auth_http::remaining_budget(deadline).is_err() {
            return Err(qqbot_timeout_error(timeout_seconds));
        }
        match qqbot_poll_bind_result(poll_ep, task_id, policy, deadline).await {
            Ok((2, app_id, encrypted_secret, user_openid)) => {
                if app_id.trim().is_empty() || encrypted_secret.trim().is_empty() {
                    return Err(AgentError::Config(
                        "qqbot qr confirmed but payload missing app_id/encrypted_secret"
                            .to_string(),
                    ));
                }
                let client_secret = qqbot_decrypt_secret(&encrypted_secret, bind_key)?;
                return Ok(Some((app_id, client_secret, user_openid)));
            }
            Ok((3, _, _, _)) => return Ok(None),
            Ok((0 | 1, _, _, _)) | Err(QqbotPollError::Transient) => {}
            Ok((other, _, _, _)) => {
                return Err(AgentError::Config(format!(
                    "qqbot poll_bind_result unexpected status={other}"
                )));
            }
            Err(QqbotPollError::TimedOut) => return Err(qqbot_timeout_error(timeout_seconds)),
            Err(QqbotPollError::Permanent(err)) => return Err(err),
        }
        if hermes_cli::auth_http::sleep_bounded(poll_interval, deadline)
            .await
            .is_err()
        {
            return Err(qqbot_timeout_error(timeout_seconds));
        }
    }
}

fn qqbot_print_qr_prompt(connect_url: &str) {
    println!();
    println!("QQBot QR setup URL:");
    println!("  {connect_url}");
    println!("Scan the URL with QQ on your phone.");
    render_qr_to_terminal(connect_url);
    println!();
}

async fn qqbot_qr_login_with_endpoints(
    create_ep: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    poll_ep: &hermes_cli::auth_http::ValidatedHttpEndpoint,
    timeout_seconds: u64,
    poll_interval: std::time::Duration,
    policy: &hermes_cli::auth_http::AuthHttpPolicy,
) -> Result<(String, String, String), AgentError> {
    let deadline =
        hermes_cli::auth_http::compute_deadline(std::time::Duration::from_secs(timeout_seconds))
            .map_err(|_| qqbot_timeout_error(timeout_seconds))?;
    let mut refresh_idx = 0usize;
    loop {
        if hermes_cli::auth_http::remaining_budget(deadline).is_err() {
            return Err(qqbot_timeout_error(timeout_seconds));
        }
        let bind_key = qqbot_generate_bind_key_base64();
        let task_id = qqbot_create_bind_task(create_ep, &bind_key, policy, deadline).await?;
        let connect_url = qqbot_connect_url(&task_id)?;
        qqbot_print_qr_prompt(&connect_url);

        if let Some(identity) = qqbot_poll_until_settled(
            poll_ep,
            &task_id,
            &bind_key,
            timeout_seconds,
            poll_interval,
            policy,
            deadline,
        )
        .await?
        {
            return Ok(identity);
        }
        if refresh_idx >= QQBOT_MAX_REFRESHES {
            return Err(AgentError::Timeout(format!(
                "qqbot qr expired too many times (max {QQBOT_MAX_REFRESHES})"
            )));
        }
        println!(
            "QQBot QR code expired, refreshing... ({}/{QQBOT_MAX_REFRESHES})",
            refresh_idx + 1
        );
        refresh_idx += 1;
    }
}
