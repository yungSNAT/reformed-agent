#[tokio::test]
async fn requested_primary_and_quorum_voter_are_never_filtered_by_fallback_policy() {
    let mut cfg = AgentConfig {
        model: "nvidia/nemotron:free".into(),
        provider: Some("openrouter".into()),
        ..AgentConfig::default()
    };
    cfg.retry.max_retries = 0;
    let provider = Arc::new(ScriptedProvider::new(vec![ok_reply(
        "voter-answered",
        "nvidia/nemotron:free",
    )]));
    let strict = FallbackPolicy::default()
        .with_free_tier(FreeTierPolicy::DenyAll)
        .with_unknown_capabilities(UnknownCapabilityPolicy::AlwaysReject)
        .with_allow_tool_stripping(false);
    let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), provider.clone())
        .with_fallback_policy(strict);
    assert_eq!(
        *agent
            .clone_with_tool_registry(Arc::new(ToolRegistry::new()))
            .fallback_policy(),
        strict
    );

    let mut ctx = ContextManager::new(1000);
    ctx.add_message(Message::user(format!(
        "{ACP_MULTIMODAL_PREFIX}[{{\"type\":\"image_url\",\"image_url\":{{\"url\":\"data:image/png;base64,AA==\"}}}}]"
    )));
    let resp = agent
        .call_llm_with_retry_inner(&ctx, &[sample_tool_schema()], None, None)
        .await
        .expect("requested voter must never be filtered");
    assert_eq!(resp.message.content.as_deref(), Some("voter-answered"));
    assert_eq!(provider.models(), vec!["nvidia/nemotron:free"]);
}

#[test]
fn degrade_resolvers_enforce_explicit_vs_automatic_free_tier_policy() {
    let _lock = super::tests::env_test_lock();
    let _env = super::tests::EnvVarGuard::set(
        "HERMES_TOOL_PAYLOAD_FALLBACK_MODEL",
        "nvidia/nemotron:free",
    );
    let mut cfg = AgentConfig {
        model: "nous:openai/gpt-5.5".into(),
        provider: Some("nous".into()),
        cost_guard_degrade_model: Some("openrouter:qwen3-235b-a22b:free".into()),
        ..AgentConfig::default()
    };
    cfg.retry.fallback_model = None;
    let make = |free_tier| {
        AgentLoop::new(
            cfg.clone(),
            Arc::new(ToolRegistry::new()),
            Arc::new(ScriptedProvider::new(Vec::new())),
        )
        .with_fallback_policy(FallbackPolicy::default().with_free_tier(free_tier))
    };

    let explicit_only = make(FreeTierPolicy::ExplicitOnly);
    assert_eq!(
        explicit_only.resolve_cost_degrade_model().as_deref(),
        Some("openrouter:qwen3-235b-a22b:free")
    );
    assert_eq!(
        explicit_only.resolve_reliability_degrade_model("nous:openai/gpt-5.5", None),
        None
    );

    let deny_all = make(FreeTierPolicy::DenyAll);
    assert_eq!(deny_all.resolve_cost_degrade_model(), None);
    assert_eq!(
        deny_all.resolve_reliability_degrade_model("nous:openai/gpt-5.5", None),
        None
    );

    let allow_all = make(FreeTierPolicy::AllowAll);
    assert_eq!(
        allow_all
            .resolve_reliability_degrade_model("nous:openai/gpt-5.5", None)
            .as_deref(),
        Some("nous:nvidia/nemotron:free")
    );
}

#[test]
fn reliability_degrade_preserves_explicit_provider_prefix_from_env_override() {
    let _lock = super::tests::env_test_lock();
    let _prefixed = super::tests::EnvVarGuard::set(
        "HERMES_TOOL_PAYLOAD_FALLBACK_MODEL",
        "openrouter:qwen3-235b-a22b",
    );
    let cfg = AgentConfig {
        model: "nous:openai/gpt-5.5".into(),
        provider: Some("nous".into()),
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    );
    assert_eq!(
        agent
            .resolve_reliability_degrade_model("nous:openai/gpt-5.5", None)
            .as_deref(),
        Some("openrouter:qwen3-235b-a22b")
    );
}

#[test]
fn tool_payload_fatal_error_forbids_unconditional_stripping_and_checks_vision() {
    let _lock = super::tests::env_test_lock();
    let _unset = super::tests::EnvVarGuard::remove("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    run_async(async {
        let tools = [sample_tool_schema()];
        let mut cfg = AgentConfig {
            model: "nous:openai/gpt-5.5".into(),
            provider: Some("nous".into()),
            ..AgentConfig::default()
        };
        cfg.retry.max_retries = 0;
        let prov = Arc::new(ScriptedProvider::new(vec![Err(AgentError::LlmApi(
            "400 Invalid tools payload".into(),
        ))]));
        let agent = AgentLoop::new(cfg.clone(), Arc::new(ToolRegistry::new()), prov.clone());
        assert!(agent
            .call_llm_with_retry_inner(&image_ctx(), &tools, None, None)
            .await
            .is_err());
        assert_eq!(prov.models(), vec!["openai/gpt-5.5"]);
        assert_eq!(prov.tool_counts(), vec![1]);

        cfg.retry.fallback_models = vec!["nous:nousresearch/hermes-4-70b".into()];
        let prov_fail = Arc::new(ScriptedProvider::new(vec![
            Err(AgentError::LlmApi("400 Invalid tools payload".into())),
            Err(AgentError::LlmApi("503 fallback down".into())),
        ]));
        let agent_fail = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), prov_fail.clone());
        let err = agent_fail
            .call_llm_with_retry_inner(&text_ctx(), &tools, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("failover attempts failed"));
        assert_eq!(prov_fail.tool_counts(), vec![1, 1]);
    });
}

#[test]
fn tool_payload_fatal_error_dispatches_vision_tools_fallback_to_own_runtime() {
    let _lock = super::tests::env_test_lock();
    let _unset = super::tests::EnvVarGuard::remove("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    run_async(async {
        let backup_srv = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("authorization", "Bearer backup-oa-key"))
            .respond_with(|req: &Request| {
                let body: Value = req.body_json().unwrap();
                assert_eq!(body["model"], "gpt-5.4-mini");
                assert_eq!(body["tools"].as_array().map(Vec::len), Some(1));
                ResponseTemplate::new(200)
                    .set_body_json(openai_ok_body("vision-tools-ok", "gpt-5.4-mini"))
            })
            .expect(1)
            .mount(&backup_srv)
            .await;
        let mut cfg = AgentConfig {
            model: "nous:openai/gpt-5.5".into(),
            provider: Some("nous".into()),
            ..AgentConfig::default()
        };
        cfg.retry.max_retries = 0;
        cfg.retry.fallback_models = vec!["openai:gpt-5.4-mini".into()];
        cfg.runtime_providers.insert(
            "openai".into(),
            RuntimeProviderConfig {
                api_key: Some("backup-oa-key".into()),
                base_url: Some(format!("{}/v1", backup_srv.uri())),
                request_timeout_seconds: Some(5.0),
                ..RuntimeProviderConfig::default()
            },
        );
        let err = vec![Err(AgentError::LlmApi("400 Invalid tools payload".into()))];
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(ScriptedProvider::new(err)));
        let resp = agent
            .call_llm_with_retry_inner(&image_ctx(), &[sample_tool_schema()], None, None)
            .await
            .unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("vision-tools-ok"));
        backup_srv.verify().await;
    });
}

fn seed_anthropic_oauth_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let auth_dir = home.path().join("auth");
    std::fs::create_dir_all(&auth_dir).unwrap();
    std::fs::write(
        auth_dir.join("tokens.json"),
        json!({
            "anthropic": {
                "provider": "anthropic",
                "access_token": "stale-access-tok",
                "refresh_token": "old-refresh-tok",
                "token_type": "Bearer",
                "expires_at": "2099-01-01T00:00:00Z"
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(auth_dir.join("tokens.json.lock"), "").unwrap();
    home
}

fn clear_anthropic_env() -> [super::tests::EnvVarGuard; 4] {
    [
        super::tests::EnvVarGuard::remove("ANTHROPIC_API_KEY"),
        super::tests::EnvVarGuard::remove("ANTHROPIC_TOKEN"),
        super::tests::EnvVarGuard::remove("CLAUDE_CODE_OAUTH_TOKEN"),
        super::tests::EnvVarGuard::remove("ANTHROPIC_BASE_URL"),
    ]
}

async fn mount_oauth_refresh_server() -> MockServer {
    let oauth_srv = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(path("/v1/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "fresh-access-tok",
            "refresh_token": "new-refresh-tok",
            "token_type": "Bearer",
            "expires_in": 3600
        })))
        .expect(1)
        .mount(&oauth_srv)
        .await;
    oauth_srv
}

async fn mount_anthropic_oauth_fallback_fixture() -> (tempfile::TempDir, MockServer, MockServer) {
    let home = seed_anthropic_oauth_home();
    let oauth_srv = mount_oauth_refresh_server().await;
    let anth_srv = MockServer::builder().start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |req: &Request| {
            let auth_hdr = req
                .headers
                .get("x-api-key")
                .or_else(|| req.headers.get("authorization"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                assert!(auth_hdr.contains("stale-access-tok"), "expected initial token");
                ResponseTemplate::new(401)
                    .set_body_json(json!({"error": {"message": "401 unauthorized"}}))
            } else {
                assert!(auth_hdr.contains("fresh-access-tok"), "expected refreshed token");
                ResponseTemplate::new(200).set_body_json(json!({
                    "id": "msg_1", "type": "message", "role": "assistant",
                    "model": "claude-sonnet-4-6",
                    "content": [{"type": "text", "text": "oauth-fallback-ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 1000, "output_tokens": 500}
                }))
            }
        })
        .expect(2)
        .mount(&anth_srv)
        .await;
    (home, oauth_srv, anth_srv)
}

#[test]
fn cross_provider_fallback_replays_after_oauth_401_and_charges_budget() {
    let _lock = super::tests::env_test_lock();
    let _anth_env = clear_anthropic_env();
    run_async(async {
        let (home, oauth_srv, anth_srv) = mount_anthropic_oauth_fallback_fixture().await;
        let store = crate::SessionPersistence::new(home.path());
        store.ensure_db().unwrap();
        let mut cfg = AgentConfig {
            model: "openai:gpt-5.4".into(),
            provider: Some("openai".into()),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            session_id: Some("fallback-oauth-sess".into()),
            max_cost_usd: Some(5.0),
            isolated: true,
            code_index_enabled: false,
            ..AgentConfig::default()
        };
        cfg.retry.max_retries = 0;
        cfg.retry.fallback_models = vec!["anthropic:claude-sonnet-4-6".into()];
        cfg.runtime_providers.insert(
            "anthropic".into(),
            RuntimeProviderConfig {
                base_url: Some(anth_srv.uri()),
                oauth_token_url: Some(format!("{}/v1/oauth/token", oauth_srv.uri())),
                oauth_client_id: Some("test-client".into()),
                request_timeout_seconds: Some(5.0),
                ..RuntimeProviderConfig::default()
            },
        );
        let primary = Arc::new(ScriptedProvider::new(vec![Err(AgentError::RateLimited {
            retry_after_secs: None,
        })]));
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), primary)
            .with_session_budget_root(home.path().to_path_buf());
        let resp = agent
            .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
            .await
            .expect("oauth refresh + replay on fallback should succeed");
        assert_eq!(resp.message.content.as_deref(), Some("oauth-fallback-ok"));
        assert!(store.session_spend_usd("fallback-oauth-sess").unwrap() > 0.0);
        oauth_srv.verify().await;
        anth_srv.verify().await;
    });
}

fn make_interrupt_agent(
    model: &str,
    provider_name: &str,
    fallbacks: Vec<String>,
    err_msg: &str,
    allow_strip: bool,
) -> (AgentLoop, Arc<ScriptedProvider>) {
    let interrupt = InterruptController::new();
    let intr_ref = interrupt.clone();
    let mut cfg = AgentConfig {
        model: model.into(),
        provider: Some(provider_name.into()),
        ..AgentConfig::default()
    };
    cfg.retry.max_retries = 0;
    cfg.retry.fallback_models = fallbacks;
    let provider = Arc::new(
        ScriptedProvider::new(vec![Err(AgentError::LlmApi(err_msg.into()))])
            .with_on_call(move |_| intr_ref.interrupt(Some("user cancelled".into()))),
    );
    let agent = AgentLoop::with_interrupt(
        cfg,
        Arc::new(ToolRegistry::new()),
        provider.clone(),
        interrupt,
    )
    .with_fallback_policy(FallbackPolicy::default().with_allow_tool_stripping(allow_strip));
    (agent, provider)
}

#[tokio::test]
async fn interrupts_abort_fallback_candidates_and_tool_strip_retry() {
    let (retry_agent, retry_prov) = make_interrupt_agent(
        "openai:gpt-5.4",
        "openai",
        vec!["openai:gpt-5.4-mini".into()],
        "503 primary",
        false,
    );
    let err = retry_agent
        .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Interrupted { .. }), "{err}");
    assert_eq!(retry_prov.models(), vec!["gpt-5.4"]);

    let (tool_agent, tool_prov) = make_interrupt_agent(
        "openai:gpt-5.4",
        "openai",
        vec!["openai:gpt-5.4-mini".into()],
        "400 Invalid tools payload",
        false,
    );
    let err = tool_agent
        .call_llm_with_retry_inner(&text_ctx(), &[sample_tool_schema()], None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Interrupted { .. }), "{err}");
    assert_eq!(tool_prov.models(), vec!["gpt-5.4"]);

    let (strip_agent, strip_prov) = make_interrupt_agent(
        "nous:primary-model",
        "nous",
        Vec::new(),
        "400 Invalid tools payload",
        true,
    );
    let err = strip_agent
        .call_llm_with_retry_inner(&text_ctx(), &[sample_tool_schema()], None, None)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Interrupted { .. }), "{err}");
    assert_eq!(strip_prov.models(), vec!["primary-model"]);
}

#[tokio::test]
async fn provider_interruptions_stop_both_primary_and_fallback_dispatch() {
    for interrupt_primary in [true, false] {
        let home = tempfile::tempdir().unwrap();
        let mut cfg = AgentConfig {
            model: "openai:gpt-5.4".into(),
            provider: Some("openai".into()),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            isolated: true,
            code_index_enabled: false,
            ..AgentConfig::default()
        };
        cfg.retry.max_retries = 0;
        cfg.retry.fallback_models = vec!["openai:gpt-5.4-mini".into()];
        let mut outcomes = Vec::new();
        let mut expected = vec!["gpt-5.4"];
        if !interrupt_primary {
            outcomes.push(Err(AgentError::LlmApi("503 primary".into())));
            expected.push("gpt-5.4-mini");
        }
        outcomes.push(Err(AgentError::Interrupted {
            message: Some("caller cancelled".into()),
        }));
        let provider = Arc::new(ScriptedProvider::new(outcomes));
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), provider.clone());
        let err = agent
            .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::Interrupted { message: Some(m) } if m == "caller cancelled")
        );
        assert_eq!(provider.models(), expected);
    }
}
