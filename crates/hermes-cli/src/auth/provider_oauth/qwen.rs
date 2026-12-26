// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

const MAX_QWEN_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;
const QWEN_OAUTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const QWEN_OAUTH_DEFAULT_TIMEOUT_SECONDS: f64 = 30.0;

fn qwen_json_str<'a>(object: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn qwen_cli_auth_path() -> PathBuf {
    if let Ok(path) = std::env::var("HERMES_QWEN_CLI_AUTH_FILE") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    crate::account_home()
        .unwrap_or_else(|| PathBuf::from("~"))
        .join(".qwen")
        .join("oauth_creds.json")
}

fn value_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_str().and_then(|v| v.trim().parse::<i64>().ok()))
}

fn read_qwen_cli_tokens() -> Result<QwenCliTokens, AgentError> {
    let auth_path = qwen_cli_auth_path();
    if !auth_path.exists() {
        return Err(AgentError::AuthFailed(
            "Qwen CLI credentials not found. Run `qwen auth qwen-oauth` first.".into(),
        ));
    }
    let raw = std::fs::read_to_string(&auth_path)
        .map_err(|e| AgentError::Io(format!("read {}: {}", auth_path.display(), e)))?;
    let payload: Value = serde_json::from_str(&raw)
        .map_err(|e| AgentError::Config(format!("parse {}: {}", auth_path.display(), e)))?;
    register_credential_json("qwen_oauth_file", &payload);
    let object = payload.as_object().ok_or_else(|| {
        AgentError::Config(format!(
            "invalid Qwen CLI credentials in {}",
            auth_path.display()
        ))
    })?;
    let access_token = qwen_json_str(object, "access_token")
        .ok_or_else(|| {
            AgentError::AuthFailed(format!(
                "Qwen OAuth access_token missing in {}",
                auth_path.display()
            ))
        })?
        .to_string();
    let refresh_token = qwen_json_str(object, "refresh_token").map(str::to_string);
    let token_type = qwen_json_str(object, "token_type").unwrap_or("Bearer").to_string();
    let resource_url = qwen_json_str(object, "resource_url")
        .unwrap_or("portal.qwen.ai")
        .to_string();
    let expiry_date = object.get("expiry_date").and_then(value_as_i64);
    Ok(QwenCliTokens {
        access_token,
        refresh_token,
        token_type,
        resource_url,
        expiry_date,
    })
}

fn save_qwen_cli_tokens(tokens: &QwenCliTokens) -> Result<PathBuf, AgentError> {
    let auth_path = qwen_cli_auth_path();
    if let Ok(value) = serde_json::to_value(tokens) {
        register_credential_json("qwen_oauth_file", &value);
    }
    let mut raw = serde_json::to_string_pretty(tokens)
        .map_err(|e| AgentError::Config(format!("serialize Qwen tokens: {}", e)))?;
    raw.push('\n');
    write_owner_only_atomic(&auth_path, &raw)?;
    Ok(auth_path)
}

fn qwen_access_token_is_expiring(expiry_date_ms: Option<i64>, skew_seconds: i64) -> bool {
    let Some(expiry_ms) = expiry_date_ms else {
        return true;
    };
    let skew = skew_seconds.max(0);
    jiff::Timestamp::now().as_millisecond() + skew.saturating_mul(1000) >= expiry_ms
}

fn validate_qwen_token_url(raw: &str) -> Result<(reqwest::Url, bool), AgentError> {
    let (url, is_loopback) = crate::http_client::parse_endpoint_url(raw)
        .map_err(|reason| AgentError::Config(format!("invalid Qwen OAuth token URL: {reason}")))?;
    if url.scheme() == "http" && !is_loopback {
        return Err(AgentError::Config(
            "invalid Qwen OAuth token URL: non-loopback URL must use https".into(),
        ));
    }
    Ok((url, is_loopback))
}

fn build_qwen_oauth_client(
    timeout_seconds: f64,
    is_loopback: bool,
) -> Result<reqwest::Client, AgentError> {
    let timeout = if timeout_seconds.is_finite() {
        timeout_seconds.clamp(5.0, 120.0)
    } else {
        QWEN_OAUTH_DEFAULT_TIMEOUT_SECONDS
    };
    let request_timeout = Duration::from_secs_f64(timeout);
    let connect_timeout = QWEN_OAUTH_CONNECT_TIMEOUT.min(request_timeout);
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("reformed-agent/{}", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(request_timeout);
    if is_loopback {
        let v4 = std::net::SocketAddr::from(([127, 0, 0, 1], 0));
        let v6 = std::net::SocketAddr::from(([0u16, 0, 0, 0, 0, 0, 0, 1], 0));
        builder = builder.no_proxy().resolve_to_addrs("localhost", &[v4, v6]);
    }
    builder
        .build()
        .map_err(|e| AgentError::Io(format!("build qwen oauth client: {e}")))
}

async fn read_bounded_response_body(
    response: reqwest::Response,
    max_bytes: usize,
) -> Result<String, AgentError> {
    let (bytes, truncated) = crate::http_client::read_bounded_body(response, max_bytes)
        .await
        .map_err(|e| {
            AgentError::AuthFailed(format!("Qwen OAuth refresh read failed: {}", e.without_url()))
        })?;
    if truncated {
        return Err(AgentError::AuthFailed(format!(
            "Qwen OAuth refresh response exceeded maximum size of {max_bytes} bytes"
        )));
    }
    String::from_utf8(bytes).map_err(|e| {
        AgentError::AuthFailed(format!("Qwen OAuth refresh response is not valid UTF-8: {e}"))
    })
}

fn parse_refreshed_qwen_tokens(
    body: &str,
    tokens: &QwenCliTokens,
    refresh_token: String,
) -> Result<QwenCliTokens, AgentError> {
    let payload: Value = serde_json::from_str(body).map_err(|e| {
        AgentError::AuthFailed(format!("Qwen OAuth refresh JSON parse failed: {e}"))
    })?;
    let object = payload.as_object().ok_or_else(|| {
        AgentError::AuthFailed("Qwen OAuth refresh response is not a JSON object".into())
    })?;
    let access_token = qwen_json_str(object, "access_token")
        .ok_or_else(|| {
            AgentError::AuthFailed("Qwen OAuth refresh response missing access_token".into())
        })?
        .to_string();
    let refreshed_refresh_token = qwen_json_str(object, "refresh_token")
        .map(str::to_string)
        .unwrap_or(refresh_token);
    let token_type = qwen_json_str(object, "token_type")
        .unwrap_or(tokens.token_type.as_str())
        .to_string();
    let resource_url = qwen_json_str(object, "resource_url")
        .unwrap_or(tokens.resource_url.as_str())
        .to_string();
    let expires_in_seconds = object
        .get("expires_in")
        .and_then(value_as_i64)
        .unwrap_or(6 * 60 * 60)
        .max(1);
    let expiry_ms = jiff::Timestamp::now()
        .as_millisecond()
        .saturating_add(expires_in_seconds.saturating_mul(1000));
    Ok(QwenCliTokens {
        access_token,
        refresh_token: Some(refreshed_refresh_token),
        token_type,
        resource_url,
        expiry_date: Some(expiry_ms),
    })
}

fn qwen_non_empty_refresh_token(tokens: &QwenCliTokens) -> Result<String, AgentError> {
    tokens
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            AgentError::AuthFailed(
                "Qwen OAuth refresh token missing. Re-run `qwen auth qwen-oauth`.".into(),
            )
        })
}

async fn refresh_qwen_cli_tokens(
    tokens: &QwenCliTokens,
    timeout_seconds: f64,
) -> Result<QwenCliTokens, AgentError> {
    let refresh_token = qwen_non_empty_refresh_token(tokens)?;
    let raw_token_url = env_or_default("HERMES_QWEN_OAUTH_TOKEN_URL", QWEN_OAUTH_TOKEN_URL);
    let (token_url, is_loopback) = validate_qwen_token_url(&raw_token_url)?;
    let client_id = env_or_default("HERMES_QWEN_OAUTH_CLIENT_ID", QWEN_OAUTH_CLIENT_ID);
    let client = build_qwen_oauth_client(timeout_seconds, is_loopback)?;
    let response = client
        .post(token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("client_id", client_id.as_str()),
        ])
        .send()
        .await
        .map_err(|e| {
            AgentError::AuthFailed(format!("Qwen OAuth refresh failed: {}", e.without_url()))
        })?;
    let status = response.status();
    if status.is_redirection() {
        return Err(AgentError::AuthFailed(format!(
            "Qwen OAuth refresh refused redirect ({status}). Re-run `qwen auth qwen-oauth`."
        )));
    }
    let body = read_bounded_response_body(response, MAX_QWEN_TOKEN_RESPONSE_BYTES).await?;
    if !status.is_success() {
        let detail = extract_error_message(&body).unwrap_or(body);
        return Err(AgentError::AuthFailed(format!(
            "Qwen OAuth refresh failed ({status}). Re-run `qwen auth qwen-oauth`. {detail}"
        )));
    }
    let refreshed = parse_refreshed_qwen_tokens(&body, tokens, refresh_token)?;
    let _ = save_qwen_cli_tokens(&refreshed)?;
    Ok(refreshed)
}

pub async fn resolve_qwen_runtime_credentials(
    force_refresh: bool,
    refresh_if_expiring: bool,
    refresh_skew_seconds: i64,
) -> Result<QwenRuntimeCredentials, AgentError> {
    let mut tokens = read_qwen_cli_tokens()?;
    let should_refresh = force_refresh
        || (refresh_if_expiring
            && qwen_access_token_is_expiring(tokens.expiry_date, refresh_skew_seconds));
    if should_refresh {
        tokens = refresh_qwen_cli_tokens(&tokens, QWEN_OAUTH_DEFAULT_TIMEOUT_SECONDS).await?;
    }
    let base_url = std::env::var("HERMES_QWEN_BASE_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_QWEN_BASE_URL.to_string());
    Ok(QwenRuntimeCredentials {
        provider: "qwen-oauth".to_string(),
        base_url,
        api_key: tokens.access_token.clone(),
        source: "qwen-cli".to_string(),
        expires_at_ms: tokens.expiry_date,
        auth_file: qwen_cli_auth_path(),
        refresh_token: tokens.refresh_token.clone(),
        token_type: tokens.token_type.clone(),
        tokens,
    })
}

pub async fn get_qwen_auth_status() -> QwenAuthStatus {
    let auth_file = qwen_cli_auth_path();
    match resolve_qwen_runtime_credentials(false, false, QWEN_ACCESS_TOKEN_REFRESH_SKEW_SECONDS)
        .await
    {
        Ok(creds) => QwenAuthStatus {
            logged_in: true,
            auth_file,
            source: Some(creds.source),
            api_key: Some(creds.api_key),
            expires_at_ms: creds.expires_at_ms,
            error: None,
        },
        Err(err) => QwenAuthStatus {
            logged_in: false,
            auth_file,
            source: None,
            api_key: None,
            expires_at_ms: None,
            error: Some(err.to_string()),
        },
    }
}

#[cfg(test)]
#[path = "qwen_tests.rs"]
mod qwen_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "qwen_coverage_gen.rs"]
mod coverage_gen_auth_provider_oauth_qwen;
