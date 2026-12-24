use super::*;

#[tokio::test]
async fn oauth_providers_block_redirects_remote_http_and_oversized_bodies() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[ENV_A_AUTH, ENV_A_TOK, ENV_G_TOK]);
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, "http://remote.example/t");
    err_has(login_anthropic_oauth(a_opts()).await, "loopback http");
    let nr = login_nous_device_code(n_opts("http://remote.example")).await;
    err_has(nr, "loopback http");
    let cr =
        login_codex_device_code_for_urls("http://remote.example", CODEX_OAUTH_TOKEN_URL, c_opts())
            .await;
    err_has(cr, "loopback http");
    assert!(
        fetch_gemini_user_email_from("http://remote.example/u", "t", 5.0)
            .await
            .is_none()
    );

    let (redir, sink) = redirect_pair(7).await;
    assert_providers_fail(&redir.uri(), "rejected HTTP redirect").await;
    redir.verify().await;
    sink.verify().await;

    let big = MockServer::start().await;
    let huge = "x".repeat(OAUTH_MAX_RESPONSE_BYTES + 1);
    let tpl = ResponseTemplate::new(200).set_body_string(huge);
    Mock::given(any()).respond_with(tpl).mount(&big).await;
    assert_providers_fail(&big.uri(), "exceeds").await;
}

#[tokio::test]
async fn oauth_invalid_endpoint_urls_preserve_provider_error_prefixes() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[ENV_A_AUTH, ENV_A_TOK, ENV_G_TOK]);
    let bad_exchange = "http://127.0.0.1:invalid/exchange";
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, bad_exchange);
    err_has(
        login_anthropic_oauth(a_opts()).await,
        "Anthropic OAuth token exchange failed: invalid OAuth endpoint URL",
    );
    err_has(
        login_nous_device_code(n_opts("http://127.0.0.1:invalid")).await,
        "Nous device code request failed: invalid OAuth endpoint URL",
    );
    err_has(
        login_codex_device_code_for_urls(
            "http://127.0.0.1:invalid",
            CODEX_OAUTH_TOKEN_URL,
            c_opts(),
        )
        .await,
        "failed to request codex device code: invalid OAuth endpoint URL",
    );
    err_has(
        login_codex_device_code_for_urls(DEFAULT_CODEX_ISSUER, bad_exchange, c_opts()).await,
        "codex token exchange failed: invalid OAuth endpoint URL",
    );
    let cfg = GeminiOAuthClientConfig {
        token_url: bad_exchange.into(),
        client_id: "c".into(),
        client_secret: "s".into(),
    };
    let options = GeminiOAuthLoginOptions {
        open_browser: false,
        ..Default::default()
    };
    let err = login_gemini_for_url("not-a-url", options).await;
    assert!(
        matches!(err, Err(AgentError::Config(detail)) if detail.starts_with("invalid Google OAuth authorize URL:"))
    );
    err_has(
        exchange_gemini_login_code(&cfg, "c", "v", "http://127.0.0.1/cb", 5.0).await,
        "Google OAuth token exchange failed: invalid OAuth endpoint URL",
    );
}

#[tokio::test]
async fn nous_portal_paths_precede_the_tenant_query_on_both_requests() {
    let _lock = crate::test_env_lock::lock_async().await;
    let portal = MockServer::start().await;
    let grant =
        r#"{"device_code":"d","user_code":"u","verification_uri":"https://a.test","interval":1}"#;
    post_mock(&portal, "/tenant/api/oauth/device/code", 200, grant).await;
    post_mock(
        &portal,
        "/tenant/api/oauth/token",
        400,
        r#"{"error":"access_denied"}"#,
    )
    .await;
    let base = format!("{}/tenant/?org=a%2Fb/", portal.uri());
    err_has(login_nous_device_code(n_opts(&base)).await, "access_denied");
    let requests = portal.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.url.query(), Some("org=a%2Fb/"));
    }
}

#[tokio::test]
async fn oauth_anthropic_exchange_and_nous_poll_redirect() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[ENV_A_AUTH, ENV_A_TOK]);
    let mock = MockServer::start().await;
    let ok = r#"{"access_token":"tok","refresh_token":"r","expires_in":60}"#;
    post_mock(&mock, "/ok", 200, ok).await;
    post_mock(&mock, "/err", 400, r#"{"error":"invalid_grant"}"#).await;
    std::env::set_var(ENV_A_AUTH, "https://claude.ai/a");
    std::env::set_var(ENV_A_TOK, format!("{}/ok", mock.uri()));
    let st = login_anthropic_oauth_with_prompt(a_opts(), |_| Ok("c#s".into()))
        .await
        .expect("ok");
    assert_eq!(st.access_token, "tok");
    let (eu, c) = prepare_oauth_http_client(&format!("{}/err", mock.uri()), 5.0).expect("c");
    let r = exchange_anthropic_oauth_token(&c, eu, &serde_json::json!({})).await;
    err_has(r, "invalid_grant");

    let (pr, ps) = redirect_pair(1).await;
    let dev =
        r#"{"device_code":"d","user_code":"u","verification_uri":"https://a.test","interval":1}"#;
    let tpl = ResponseTemplate::new(200).set_body_string(dev);
    Mock::given(method("POST"))
        .and(path("/api/oauth/device/code"))
        .respond_with(tpl)
        .with_priority(1)
        .mount(&pr)
        .await;
    let r = login_nous_device_code(n_opts(&pr.uri())).await;
    err_has(r, "rejected HTTP redirect");
    pr.verify().await;
    ps.verify().await;
}

fn sample_grants() -> (NousDeviceGrant, CodexDeviceGrant) {
    (
        NousDeviceGrant {
            device_code: "d".into(),
            user_code: "u".into(),
            verification_uri: "https://a.test".into(),
            expires_in: 60,
            poll_interval: 1,
        },
        CodexDeviceGrant {
            user_code: "U".into(),
            device_auth_id: "D".into(),
            poll_interval: 1,
        },
    )
}

fn assert_url_redacted<T>(res: Result<T, AgentError>, prefix: &str, closed: &str) {
    let Err(err) = res else {
        panic!("expected transport error");
    };
    let msg = err.to_string();
    assert!(msg.contains(prefix), "want {prefix:?}: {msg}");
    assert!(
        !msg.contains("topsecret") && !msg.contains(closed),
        "URL leaked: {msg}"
    );
}

#[tokio::test]
async fn oauth_transport_errors_redact_urls_for_anthropic_nous_and_gemini() {
    let l = bind_loopback().await;
    let closed = format!("http://{}", l.local_addr().expect("addr"));
    drop(l);
    let tok = format!("{closed}/t?secret=topsecret");
    let (cu, c) = prepare_oauth_http_client(&tok, 5.0).expect("c");
    let (ng, _) = sample_grants();
    let cfg = GeminiOAuthClientConfig {
        token_url: tok,
        client_id: "cid".into(),
        client_secret: String::new(),
    };
    assert_url_redacted(
        exchange_anthropic_oauth_token(&c, cu.clone(), &serde_json::json!({})).await,
        "Anthropic OAuth",
        &closed,
    );
    assert_url_redacted(
        request_nous_device_grant(&c, cu.clone(), "c", "s").await,
        "device code request failed:",
        &closed,
    );
    assert_url_redacted(
        poll_nous_device_token(&c, &cu, "c", &ng).await,
        "poll",
        &closed,
    );
    assert_url_redacted(
        exchange_gemini_login_code(&cfg, "c", "v", "http://127.0.0.1/cb", 5.0).await,
        "Google OAuth token exchange failed:",
        &closed,
    );
}

#[tokio::test]
async fn oauth_transport_errors_redact_urls_for_codex_and_timeout() {
    let l = bind_loopback().await;
    let closed = format!("http://{}", l.local_addr().expect("addr"));
    drop(l);
    let closed_secret = format!("{closed}/topsecret");
    let tok = format!("{closed}/t?secret=topsecret");
    let (_, c) = prepare_oauth_http_client(&tok, 5.0).expect("c");
    let (_, cg) = sample_grants();
    assert_url_redacted(
        request_codex_device_usercode(&c, &closed_secret).await,
        "failed to request codex",
        &closed,
    );
    assert_url_redacted(
        poll_codex_device_authorization(
            &c,
            &closed_secret,
            &cg,
            Instant::now() + Duration::from_secs(60),
        )
        .await,
        "codex device poll failed:",
        &closed,
    );
    assert_url_redacted(
        exchange_codex_oauth_token(&c, &tok, &c_app()).await,
        "codex token exchange failed:",
        &closed,
    );
    err_has(
        poll_codex_device_authorization(&c, &closed, &cg, Instant::now()).await,
        "timed out",
    );
}

#[tokio::test]
async fn oauth_omits_empty_nous_scope_and_respects_optional_gemini_secret() {
    let server = MockServer::start().await;
    let dev = r#"{"device_code":"d","user_code":"u","verification_uri":"https://a.test"}"#;
    post_mock(&server, "/dev", 200, dev).await;
    let (u, c) = prepare_oauth_http_client(&format!("{}/dev", server.uri()), 5.0).expect("c");
    request_nous_device_grant(&c, u.clone(), "cid", "")
        .await
        .expect("empty scope ok");
    request_nous_device_grant(&c, u, "cid", "openid")
        .await
        .expect("non-empty scope ok");
    let reqs = server.received_requests().await.expect("reqs");
    assert!(!String::from_utf8_lossy(&reqs[0].body).contains("scope="));
    assert!(String::from_utf8_lossy(&reqs[1].body).contains("scope=openid"));

    let mut form = Vec::new();
    append_optional_client_secret(&mut form, "");
    assert!(form.is_empty());
    append_optional_client_secret(&mut form, "sec");
    assert_eq!(form, vec![("client_secret", "sec")]);
}

#[tokio::test]
async fn codex_token_exchange_defaults_after_normalizing_base_url() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&["HERMES_CODEX_BASE_URL"]);
    let mock = MockServer::start().await;
    post_mock(&mock, "/token", 200, r#"{"access_token":"demo"}"#).await;
    let url = format!("{}/token", mock.uri());
    let (_, client) = prepare_oauth_http_client(&url, 5.0).unwrap();
    for (raw, expected) in [
        (" / ", DEFAULT_CODEX_BASE_URL),
        ("///", DEFAULT_CODEX_BASE_URL),
        (" https://example.test/api/// ", "https://example.test/api"),
    ] {
        std::env::set_var("HERMES_CODEX_BASE_URL", raw);
        let state = exchange_codex_oauth_token(&client, &url, &c_app())
            .await
            .unwrap();
        assert_eq!(state.base_url, expected);
    }
}

#[tokio::test]
async fn oauth_nous_and_codex_reject_malformed_json() {
    let mock = MockServer::start().await;
    let (_, c) = prepare_oauth_http_client(&mock.uri(), 5.0).expect("c");
    for (p, body, want) in [
        ("/nd-b", "{", "invalid device code"),
        ("/nd-d", r#"{"user_code":"u"}"#, "missing device_code"),
        ("/nd-u", r#"{"device_code":"d"}"#, "missing user_code"),
    ] {
        post_mock(&mock, p, 200, body).await;
        let u = validate_oauth_endpoint_url(&format!("{}{p}", mock.uri())).expect("u");
        err_has(request_nous_device_grant(&c, u, "cid", "s").await, want);
    }
    for (p, body, want) in [
        ("/ct-b", "{", "invalid codex"),
        ("/ct-a", r#"{"refresh_token":"r"}"#, "missing access_token"),
    ] {
        post_mock(&mock, p, 200, body).await;
        let tok = format!("{}{p}", mock.uri());
        err_has(exchange_codex_oauth_token(&c, &tok, &c_app()).await, want);
    }
}
