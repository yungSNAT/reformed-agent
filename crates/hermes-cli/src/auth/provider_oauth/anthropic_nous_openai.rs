pub async fn login_anthropic_oauth(
    options: AnthropicOAuthLoginOptions,
) -> Result<AnthropicOAuthState, AgentError> {
    login_anthropic_oauth_with_prompt(options, prompt_line_blocking).await
}

fn build_anthropic_authorize_url(
    authorize_url: &str,
    client_id: &str,
    code_challenge: &str,
    code_verifier: &str,
) -> Result<String, AgentError> {
    let mut auth_url = reqwest::Url::parse(authorize_url)
        .map_err(|e| AgentError::Config(format!("invalid Anthropic authorize URL: {e}")))?;
    {
        let mut pairs = auth_url.query_pairs_mut();
        pairs.append_pair("code", "true");
        pairs.append_pair("client_id", client_id);
        pairs.append_pair("response_type", "code");
        pairs.append_pair("redirect_uri", ANTHROPIC_OAUTH_REDIRECT_URI);
        pairs.append_pair("scope", ANTHROPIC_OAUTH_SCOPE);
        pairs.append_pair("code_challenge", code_challenge);
        pairs.append_pair("code_challenge_method", "S256");
        pairs.append_pair("state", code_verifier);
    }
    Ok(auth_url.to_string())
}

fn parse_anthropic_auth_code(raw_input: &str) -> Result<(String, String), AgentError> {
    if raw_input.trim().is_empty() {
        return Err(AgentError::AuthFailed(
            "No authorization code entered for Anthropic OAuth".into(),
        ));
    }
    let mut split = raw_input.splitn(2, '#');
    let code = split.next().unwrap_or("").trim().to_string();
    let state = split.next().unwrap_or("").trim().to_string();
    if code.is_empty() {
        return Err(AgentError::AuthFailed(
            "Anthropic OAuth authorization code is empty".into(),
        ));
    }
    Ok((code, state))
}

fn parse_anthropic_token_state(body: &str) -> Result<AnthropicOAuthState, AgentError> {
    let payload: Value = serde_json::from_str(body)
        .map_err(|e| AgentError::AuthFailed(format!("invalid Anthropic OAuth response: {e}")))?;
    let object = payload.as_object().ok_or_else(|| {
        AgentError::AuthFailed("Anthropic OAuth response is not a JSON object".into())
    })?;
    let access_token = json_trimmed_str(object, "access_token").ok_or_else(|| {
        AgentError::AuthFailed("Anthropic OAuth response missing access_token".into())
    })?;
    let refresh_token = json_trimmed_str(object, "refresh_token");
    let expires_at_ms = object
        .get("expires_in")
        .and_then(value_as_i64)
        .filter(|v| *v > 0)
        .map(|secs| jiff::Timestamp::now().as_millisecond() + secs * 1000);
    Ok(AnthropicOAuthState {
        access_token,
        refresh_token,
        expires_at_ms,
    })
}

async fn exchange_anthropic_oauth_token(
    client: &reqwest::Client,
    token_endpoint: reqwest::Url,
    exchange_payload: &Value,
) -> Result<AnthropicOAuthState, AgentError> {
    let response = client
        .post(token_endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(exchange_payload)
        .send()
        .await
        .map_err(|e| {
            AgentError::AuthFailed(format!(
                "Anthropic OAuth token exchange failed: {}",
                e.without_url()
            ))
        })?;
    let body = read_oauth_checked_body(
        response,
        "Anthropic OAuth",
        "Anthropic OAuth token exchange failed",
    )
    .await?;
    parse_anthropic_token_state(&body)
}

async fn login_anthropic_oauth_with_prompt<F>(
    options: AnthropicOAuthLoginOptions,
    prompt: F,
) -> Result<AnthropicOAuthState, AgentError>
where
    F: FnOnce(&str) -> Result<String, AgentError>,
{
    let timeout = default_http_timeout_seconds(options.timeout_seconds, 20.0);
    let authorize_url = env_or_default(
        "HERMES_ANTHROPIC_OAUTH_AUTHORIZE_URL",
        ANTHROPIC_OAUTH_AUTHORIZE_URL,
    );
    let token_url = env_or_default(
        "HERMES_ANTHROPIC_OAUTH_TOKEN_URL",
        ANTHROPIC_OAUTH_TOKEN_URL,
    );
    let client_id = env_or_default(
        "HERMES_ANTHROPIC_OAUTH_CLIENT_ID",
        ANTHROPIC_OAUTH_CLIENT_ID,
    );
    let (code_verifier, code_challenge) = build_oauth_pkce_pair();
    let auth_url =
        build_anthropic_authorize_url(&authorize_url, &client_id, &code_challenge, &code_verifier)?;
    let (token_endpoint, client) = prepare_endpoint_http_client_for(
        &token_url,
        timeout,
        "Anthropic OAuth token exchange failed",
    )?;

    println!("\nAuthorize Hermes with Claude Pro/Max.\nOpen this URL:\n  {auth_url}");
    maybe_open_browser(&auth_url, options.open_browser);
    println!("\nAfter authorizing, Claude will show a code. Paste it below.");
    let raw_input = prompt("Authorization code: ")?;
    let (code, state) = parse_anthropic_auth_code(&raw_input)?;
    let exchange_payload = serde_json::json!({
        "grant_type": "authorization_code",
        "client_id": client_id,
        "code": code,
        "state": state,
        "redirect_uri": ANTHROPIC_OAUTH_REDIRECT_URI,
        "code_verifier": code_verifier,
    });
    exchange_anthropic_oauth_token(&client, token_endpoint, &exchange_payload).await
}

pub async fn get_anthropic_oauth_status() -> AnthropicOAuthStatus {
    let auth_state = match read_provider_auth_state("anthropic") {
        Ok(value) => value,
        Err(err) => {
            return AnthropicOAuthStatus {
                logged_in: false,
                source: None,
                api_key: None,
                expires_at_ms: None,
                error: Some(err.to_string()),
            };
        }
    };
    let Some(value) = auth_state else {
        return AnthropicOAuthStatus {
            logged_in: false,
            source: None,
            api_key: None,
            expires_at_ms: None,
            error: Some("not logged in".to_string()),
        };
    };
    let object = match value.as_object() {
        Some(v) => v,
        None => {
            return AnthropicOAuthStatus {
                logged_in: false,
                source: None,
                api_key: None,
                expires_at_ms: None,
                error: Some("invalid stored anthropic oauth state".to_string()),
            };
        }
    };
    let api_key = object
        .get("access_token")
        .or_else(|| object.get("api_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let source = object
        .get("source")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(Some("hermes_pkce".to_string()));
    let expires_at_ms = object
        .get("expires_at_ms")
        .or_else(|| object.get("expires"))
        .and_then(value_as_i64);
    let is_expired = expires_at_ms
        .map(|exp| {
            gemini_access_token_is_expiring(
                Some(exp),
                ANTHROPIC_OAUTH_ACCESS_TOKEN_REFRESH_SKEW_SECONDS,
            )
        })
        .unwrap_or(false);
    AnthropicOAuthStatus {
        logged_in: api_key.is_some() && !is_expired,
        source,
        api_key,
        expires_at_ms,
        error: None,
    }
}

fn env_or_default(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn extract_error_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let err = value.get("error").and_then(|v| v.as_str()).unwrap_or("");
    let desc = value
        .get("error_description")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if err.is_empty() && desc.is_empty() {
        None
    } else if err.is_empty() {
        Some(desc.to_string())
    } else if desc.is_empty() {
        Some(err.to_string())
    } else {
        Some(format!("{err}: {desc}"))
    }
}

use crate::try_open_url;

struct ResolvedNousDeviceOptions {
    portal_base_url: String,
    requested_inference_base_url: String,
    client_id: String,
    scope: String,
    timeout_secs: f64,
    open_browser: bool,
}

struct NousDeviceGrant {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    poll_interval: u64,
}

fn resolve_nous_device_options(options: NousDeviceCodeOptions) -> ResolvedNousDeviceOptions {
    let portal_base_url = trimmed_non_empty(options.portal_base_url.as_deref())
        .map(|url| trim_nous_portal_path(&url))
        .unwrap_or_else(default_nous_portal_url);
    let requested_inference_base_url = trimmed_non_empty(options.inference_base_url.as_deref())
        .unwrap_or_else(|| env_or_default("NOUS_INFERENCE_BASE_URL", DEFAULT_NOUS_INFERENCE_URL))
        .trim_end_matches('/')
        .to_string();
    let client_id = trimmed_non_empty(options.client_id.as_deref())
        .unwrap_or_else(|| DEFAULT_NOUS_CLIENT_ID.to_string());
    let scope = trimmed_non_empty(options.scope.as_deref())
        .unwrap_or_else(|| DEFAULT_NOUS_SCOPE.to_string());
    ResolvedNousDeviceOptions {
        portal_base_url,
        requested_inference_base_url,
        client_id,
        scope,
        timeout_secs: default_http_timeout_seconds(options.timeout_seconds, 15.0),
        open_browser: options.open_browser,
    }
}

async fn request_nous_device_grant(
    client: &reqwest::Client,
    device_url: reqwest::Url,
    client_id: &str,
    scope: &str,
) -> Result<NousDeviceGrant, AgentError> {
    let mut form = vec![("client_id", client_id)];
    if !scope.is_empty() {
        form.push(("scope", scope));
    }
    let device_resp = client
        .post(device_url)
        .form(&form)
        .send()
        .await
        .map_err(|e| {
            AgentError::AuthFailed(format!("device code request failed: {}", e.without_url()))
        })?;
    let device_body = read_oauth_checked_body(
        device_resp,
        "device code",
        "Nous device code request failed",
    )
    .await?;
    let device_data: NousDeviceCodeResponse = serde_json::from_str(&device_body)
        .map_err(|e| AgentError::AuthFailed(format!("invalid device code response: {e}")))?;
    let device_code = trimmed_non_empty(device_data.device_code.as_deref())
        .ok_or_else(|| AgentError::AuthFailed("device code response missing device_code".into()))?;
    let user_code = trimmed_non_empty(device_data.user_code.as_deref())
        .ok_or_else(|| AgentError::AuthFailed("device code response missing user_code".into()))?;
    let verification_uri = trimmed_non_empty(device_data.verification_uri_complete.as_deref())
        .or_else(|| trimmed_non_empty(device_data.verification_uri.as_deref()))
        .ok_or_else(|| {
            AgentError::AuthFailed("device code response missing verification_uri".into())
        })?;
    let expires_in = device_data.expires_in.unwrap_or(900).max(60) as u64;
    let poll_interval = (device_data.interval.unwrap_or(5).max(1) as u64)
        .min(NOUS_DEVICE_AUTH_POLL_INTERVAL_CAP_SECONDS);
    Ok(NousDeviceGrant {
        device_code,
        user_code,
        verification_uri,
        expires_in,
        poll_interval,
    })
}

fn handle_nous_poll_error(
    status: reqwest::StatusCode,
    body: &str,
    poll_interval: &mut u64,
) -> Result<(), AgentError> {
    let parsed: Option<NousTokenResponse> = serde_json::from_str(body).ok();
    match parsed.as_ref().and_then(|p| p.error.as_deref()) {
        Some("authorization_pending") => Ok(()),
        Some("slow_down") => {
            *poll_interval = (*poll_interval + 1).min(30);
            Ok(())
        }
        _ => {
            let detail = parsed
                .and_then(|p| p.error_description.or(p.error))
                .or_else(|| extract_error_message(body))
                .unwrap_or_else(|| format!("status {status}: {body}"));
            Err(AgentError::AuthFailed(format!(
                "Nous token exchange failed: {detail}"
            )))
        }
    }
}

fn parse_nous_poll_token(body: &str) -> Result<(NousTokenResponse, String), AgentError> {
    let payload: NousTokenResponse = serde_json::from_str(body)
        .map_err(|e| AgentError::AuthFailed(format!("invalid token response: {e}")))?;
    let access_token = trimmed_non_empty(payload.access_token.as_deref())
        .ok_or_else(|| AgentError::AuthFailed("token response missing access_token".into()))?;
    Ok((payload, access_token))
}

async fn poll_nous_device_token(
    client: &reqwest::Client,
    token_url: &reqwest::Url,
    client_id: &str,
    grant: &NousDeviceGrant,
) -> Result<(NousTokenResponse, String), AgentError> {
    let mut poll_interval = grant.poll_interval;
    let deadline = Instant::now() + Duration::from_secs(grant.expires_in);
    let form = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("client_id", client_id),
        ("device_code", grant.device_code.as_str()),
    ];
    loop {
        check_device_auth_deadline(deadline)?;
        tokio::time::sleep(Duration::from_secs(poll_interval)).await;
        let token_resp = client
            .post(token_url.clone())
            .form(&form)
            .send()
            .await
            .map_err(|e| {
                AgentError::AuthFailed(format!("token poll request failed: {}", e.without_url()))
            })?;
        let status = token_resp.status();
        let body = read_oauth_response_text(token_resp, "token poll").await?;
        if status.is_success() {
            return parse_nous_poll_token(&body);
        }
        handle_nous_poll_error(status, &body, &mut poll_interval)?;
    }
}

fn build_nous_auth_state(
    cfg: ResolvedNousDeviceOptions,
    token_payload: NousTokenResponse,
    access_token: String,
) -> Result<NousAuthState, AgentError> {
    let access_expires_in = token_payload.expires_in.filter(|v| *v > 0);
    let now = Timestamp::now();
    let access_expires_at = access_expires_in
        .map(|secs| nous_access_expires_at(now, secs))
        .transpose()?;
    // The token response is network provenance: a URL outside the allowlist would receive the
    // inference bearer, so it falls back to the requested URL as an absent one does.
    let resolved_inference_url = token_payload
        .inference_base_url
        .as_deref()
        .and_then(trusted_nous_inference_url)
        .unwrap_or(cfg.requested_inference_base_url);
    let mut state = NousAuthState {
        portal_base_url: cfg.portal_base_url,
        inference_base_url: resolved_inference_url,
        client_id: cfg.client_id,
        scope: token_payload.scope.or(Some(cfg.scope)),
        token_type: token_payload
            .token_type
            .unwrap_or_else(|| "Bearer".to_string()),
        access_token,
        refresh_token: token_payload.refresh_token,
        obtained_at: format!("{now:.0}"),
        obtained_at_trusted: true,
        expires_at: access_expires_at,
        expires_in: access_expires_in,
        agent_key: None,
        agent_key_id: None,
        agent_key_expires_at: None,
        agent_key_expires_in: None,
        agent_key_reused: None,
        agent_key_obtained_at: None,
    };
    assert_nous_invoke_jwt_usable(&state, None, NOUS_ACCESS_TOKEN_REFRESH_SKEW_SECONDS)?;
    set_nous_agent_key_from_invoke_jwt(&mut state);
    Ok(state)
}

fn nous_portal_endpoint_url(mut portal: reqwest::Url, endpoint: &str) -> reqwest::Url {
    let path = format!(
        "{}/api/oauth/{endpoint}",
        portal.path().trim_end_matches('/')
    );
    portal.set_path(&path);
    portal
}

pub async fn login_nous_device_code(
    options: NousDeviceCodeOptions,
) -> Result<NousAuthState, AgentError> {
    let cfg = resolve_nous_device_options(options);
    let (portal, client) = prepare_endpoint_http_client_for(
        &cfg.portal_base_url,
        cfg.timeout_secs,
        "Nous device code request failed",
    )?;
    let token_url = nous_portal_endpoint_url(portal.clone(), "token");
    let device_url = nous_portal_endpoint_url(portal, "device/code");

    println!("Starting Hermes login via Nous Portal...");
    println!("Portal: {}", device_url.origin().ascii_serialization());
    let grant = request_nous_device_grant(&client, device_url, &cfg.client_id, &cfg.scope).await?;
    println!();
    println!("To continue:");
    println!("  1. Open: {}", grant.verification_uri);
    println!("  2. If prompted, enter code: {}", grant.user_code);
    println!("  3. Click Connect/Refresh in Nous Portal before the code expires.");
    maybe_open_browser(&grant.verification_uri, cfg.open_browser);
    println!(
        "Waiting for approval (polling every {}s)...",
        grant.poll_interval
    );

    let (token_payload, access_token) =
        poll_nous_device_token(&client, &token_url, &cfg.client_id, &grant).await?;
    build_nous_auth_state(cfg, token_payload, access_token)
}

struct CodexDeviceGrant {
    user_code: String,
    device_auth_id: String,
    poll_interval: u64,
}

struct CodexDeviceApproval {
    authorization_code: String,
    code_verifier: String,
}

pub async fn login_openai_codex_device_code(
    options: CodexDeviceCodeOptions,
) -> Result<CodexAuthState, AgentError> {
    login_codex_device_code_for_urls(DEFAULT_CODEX_ISSUER, CODEX_OAUTH_TOKEN_URL, options).await
}

async fn login_codex_device_code_for_urls(
    issuer: &str,
    token_url: &str,
    options: CodexDeviceCodeOptions,
) -> Result<CodexAuthState, AgentError> {
    let timeout_secs = default_http_timeout_seconds(options.timeout_seconds, 15.0);
    let (issuer_url, issuer_client) = prepare_endpoint_http_client_for(
        issuer,
        timeout_secs,
        "failed to request codex device code",
    )?;
    let (token_endpoint, token_client) =
        prepare_endpoint_http_client_for(token_url, timeout_secs, "codex token exchange failed")?;
    let issuer_base = issuer_url.as_str().trim_end_matches('/');
    login_codex_device_code_with_clients(
        &issuer_client,
        &token_client,
        issuer_base,
        token_endpoint.as_str(),
        options.open_browser,
    )
    .await
}

async fn request_codex_device_usercode(
    client: &reqwest::Client,
    issuer: &str,
) -> Result<CodexDeviceGrant, AgentError> {
    let usercode_resp = client
        .post(format!("{issuer}/api/accounts/deviceauth/usercode"))
        .json(&serde_json::json!({ "client_id": CODEX_OAUTH_CLIENT_ID }))
        .send()
        .await
        .map_err(|e| {
            AgentError::AuthFailed(format!(
                "failed to request codex device code: {}",
                e.without_url()
            ))
        })?;
    let usercode_body = read_oauth_checked_body(
        usercode_resp,
        "codex device code",
        "codex device code request failed",
    )
    .await?;
    let payload: CodexDeviceUserCodeResponse = serde_json::from_str(&usercode_body)
        .map_err(|e| AgentError::AuthFailed(format!("invalid codex device code response: {e}")))?;
    let user_code = trimmed_non_empty(payload.user_code.as_deref()).ok_or_else(|| {
        AgentError::AuthFailed("codex device code response missing user_code".into())
    })?;
    let device_auth_id = trimmed_non_empty(payload.device_auth_id.as_deref()).ok_or_else(|| {
        AgentError::AuthFailed("codex device code response missing device_auth_id".into())
    })?;
    Ok(CodexDeviceGrant {
        user_code,
        device_auth_id,
        poll_interval: payload.interval.unwrap_or(5).max(1) as u64,
    })
}

fn parse_codex_poll_approval(body: &str) -> Result<CodexDeviceApproval, AgentError> {
    let payload: CodexDevicePollResponse = serde_json::from_str(body)
        .map_err(|e| AgentError::AuthFailed(format!("invalid codex poll response: {e}")))?;
    let authorization_code =
        trimmed_non_empty(payload.authorization_code.as_deref()).ok_or_else(|| {
            AgentError::AuthFailed("codex poll response missing authorization_code".into())
        })?;
    let code_verifier = trimmed_non_empty(payload.code_verifier.as_deref()).ok_or_else(|| {
        AgentError::AuthFailed("codex poll response missing code_verifier".into())
    })?;
    Ok(CodexDeviceApproval {
        authorization_code,
        code_verifier,
    })
}

async fn poll_codex_device_authorization(
    client: &reqwest::Client,
    issuer: &str,
    grant: &CodexDeviceGrant,
    deadline: Instant,
) -> Result<CodexDeviceApproval, AgentError> {
    let poll_url = format!("{issuer}/api/accounts/deviceauth/token");
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(grant.poll_interval)).await;
        let poll_resp = client
            .post(&poll_url)
            .json(&serde_json::json!({
                "device_auth_id": grant.device_auth_id,
                "user_code": grant.user_code,
            }))
            .send()
            .await
            .map_err(|e| {
                AgentError::AuthFailed(format!("codex device poll failed: {}", e.without_url()))
            })?;
        match poll_resp.status().as_u16() {
            200 => {
                let body = read_oauth_response_text(poll_resp, "codex poll").await?;
                return parse_codex_poll_approval(&body);
            }
            403 | 404 => continue,
            status => {
                return Err(AgentError::AuthFailed(format!(
                    "codex device poll failed with status {status}"
                )));
            }
        }
    }
    Err(AgentError::AuthFailed(
        "codex device login timed out".into(),
    ))
}

async fn exchange_codex_oauth_token(
    client: &reqwest::Client,
    token_url: &str,
    approval: &CodexDeviceApproval,
) -> Result<CodexAuthState, AgentError> {
    let token_resp = client
        .post(token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", approval.authorization_code.as_str()),
            (
                "redirect_uri",
                "https://auth.openai.com/deviceauth/callback",
            ),
            ("client_id", CODEX_OAUTH_CLIENT_ID),
            ("code_verifier", approval.code_verifier.as_str()),
        ])
        .send()
        .await
        .map_err(|e| {
            AgentError::AuthFailed(format!("codex token exchange failed: {}", e.without_url()))
        })?;
    let token_body =
        read_oauth_checked_body(token_resp, "codex token", "codex token exchange failed").await?;
    let token_payload: CodexTokenResponse = serde_json::from_str(&token_body)
        .map_err(|e| AgentError::AuthFailed(format!("invalid codex token response: {e}")))?;
    let access_token =
        trimmed_non_empty(token_payload.access_token.as_deref()).ok_or_else(|| {
            AgentError::AuthFailed("codex token response missing access_token".into())
        })?;
    let refresh_token = trimmed_non_empty(token_payload.refresh_token.as_deref());
    let base_url = codex_base_url("HERMES_CODEX_BASE_URL");
    Ok(CodexAuthState {
        tokens: CodexTokens {
            access_token,
            refresh_token,
            expires_in: token_payload.expires_in,
        },
        base_url,
        last_refresh: format!("{:.0}", jiff::Timestamp::now()),
        auth_mode: Some("chatgpt".to_string()),
        source: Some("device_code".to_string()),
    })
}

async fn login_codex_device_code_with_clients(
    issuer_client: &reqwest::Client,
    token_client: &reqwest::Client,
    issuer: &str,
    token_url: &str,
    open_browser: bool,
) -> Result<CodexAuthState, AgentError> {
    let grant = request_codex_device_usercode(issuer_client, issuer).await?;
    let verify_url = format!("{issuer}/codex/device");
    println!("To continue, follow these steps:\n");
    println!("  1. Open this URL in your browser:");
    println!("     {verify_url}");
    println!("\n  2. Enter this code:");
    println!("     {}", grant.user_code);
    println!("\nWaiting for sign-in... (press Ctrl+C to cancel)");
    maybe_open_browser(&verify_url, open_browser);

    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    let approval = poll_codex_device_authorization(issuer_client, issuer, &grant, deadline).await?;
    exchange_codex_oauth_token(token_client, token_url, &approval).await
}

#[cfg(test)]
async fn login_codex_device_code_with_client(
    client: &reqwest::Client,
    issuer: &str,
    token_url: &str,
    open_browser: bool,
) -> Result<CodexAuthState, AgentError> {
    login_codex_device_code_with_clients(client, client, issuer, token_url, open_browser).await
}

fn check_device_auth_deadline(deadline: Instant) -> Result<(), AgentError> {
    if Instant::now() >= deadline {
        return Err(AgentError::AuthFailed(
            "timed out waiting for Nous device authorization".into(),
        ));
    }
    Ok(())
}

fn codex_base_url(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_CODEX_BASE_URL.to_string())
}

fn finalize_openai_device_state(mut state: CodexAuthState) -> CodexAuthState {
    state.base_url = codex_base_url("HERMES_OPENAI_OAUTH_BASE_URL");
    state.auth_mode = Some("chatgpt".to_string());
    state.source = Some("device_code".to_string());
    state
}

pub async fn login_openai_device_code(
    options: CodexDeviceCodeOptions,
) -> Result<CodexAuthState, AgentError> {
    login_openai_codex_device_code(options)
        .await
        .map(finalize_openai_device_state)
}

/// Human-readable line after a successful non-OAuth LLM login (API key stored in token store).
pub async fn login(provider: &str) -> Result<String, AgentError> {
    Ok(format!(
        "LLM API key stored for provider '{}'.",
        provider.trim()
    ))
}

pub async fn logout(provider: &str) -> Result<String, AgentError> {
    Ok(format!(
        "Removed stored credential for provider '{}'.",
        provider.trim()
    ))
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "anthropic_nous_openai_coverage_gen.rs"]
mod coverage_gen_auth_provider_oauth_anthropic_nous_openai;
