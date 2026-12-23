mod quota_failover {
    use super::coverage_agent_loop::base_cfg;
    use super::*;
    use hermes_intelligence::usage_pricing::get_pricing_entry;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PROMPT_TOKENS: u32 = 60_000;

    fn isolated(test: &str) -> bool {
        run_isolated_agent_test(&format!("agent_loop::tests::quota_failover::{test}"))
    }

    fn refusal(status: u16, message: &str) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_json(json!({"error": {"message": message}}))
    }

    fn answer(model: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "model": model,
            "choices": [{
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": PROMPT_TOKENS,
                "completion_tokens": 0,
                "total_tokens": PROMPT_TOKENS
            }
        }))
    }

    /// A fake provider that gives each reply once, in order, and only to a
    /// request that carries its own key.
    async fn fake_provider(name: &str, replies: Vec<ResponseTemplate>) -> MockServer {
        let server = MockServer::start().await;
        for reply in replies {
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .and(header("authorization", format!("Bearer {name}-key")))
                .respond_with(reply)
                .up_to_n_times(1)
                .mount(&server)
                .await;
        }
        server
    }

    /// The model each request to `server` asked for, with any key.
    async fn models(server: &MockServer) -> Vec<String> {
        let requests = server.received_requests().await.unwrap();
        requests
            .iter()
            .map(|request| {
                let body: Value = request.body_json().unwrap();
                body["model"].as_str().unwrap().to_string()
            })
            .collect()
    }

    /// An agent whose primary is the fake `nous`; the other servers are only in
    /// its provider configuration.
    fn agent_on_nous(
        home: &tempfile::TempDir,
        servers: &[(&str, &MockServer)],
        fallbacks: &[&str],
        max_cost_usd: Option<f64>,
    ) -> AgentLoop {
        let runtime = |name: &str, server: &MockServer| RuntimeProviderConfig {
            api_key: Some(format!("{name}-key")),
            base_url: Some(format!("{}/v1", server.uri())),
            request_timeout_seconds: Some(30.0),
            ..RuntimeProviderConfig::default()
        };
        let mut cfg = base_cfg(home.path());
        cfg.model = "nous:primary-model".into();
        cfg.provider = Some("nous".into());
        cfg.code_index_enabled = false;
        cfg.session_id = Some("fixture".into());
        cfg.max_cost_usd = max_cost_usd;
        cfg.retry.base_delay_ms = 0;
        cfg.retry.max_delay_ms = 0;
        cfg.retry.fallback_models = fallbacks.iter().map(ToString::to_string).collect();
        cfg.retry.fallback_model = cfg.retry.fallback_models.first().cloned();
        cfg.runtime_providers = servers
            .iter()
            .map(|(name, server)| (name.to_string(), runtime(name, server)))
            .collect();
        let nous_url = cfg.runtime_providers["nous"].base_url.clone().unwrap();
        let primary = GenericProvider::new(nous_url, "nous-key", "primary-model");
        AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(primary))
            .with_session_budget_root(home.path().into())
    }

    #[tokio::test]
    async fn a_capped_session_moves_to_the_other_provider_and_keeps_its_cap() {
        if isolated("a_capped_session_moves_to_the_other_provider_and_keeps_its_cap") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let nous = fake_provider(
            "nous",
            vec![
                refusal(400, "Your credit balance is too low to access the API"),
                refusal(402, "Insufficient Balance"),
            ],
        )
        .await;
        let deepseek = fake_provider(
            "deepseek",
            vec![answer("deepseek-chat"), answer("deepseek-chat")],
        )
        .await;
        let price = get_pricing_entry("deepseek-chat", Some("deepseek"), None)
            .and_then(|entry| entry.input_cost_per_million)
            .unwrap();
        let reply_usd = price * f64::from(PROMPT_TOKENS) / 1_000_000.0;
        let agent = agent_on_nous(
            &home,
            &[("nous", &nous), ("deepseek", &deepseek)],
            &["deepseek:deepseek-chat"],
            Some(reply_usd * 1.5),
        );

        let first = agent.run(vec![Message::user("one")], None).await.unwrap();
        assert!(first.finished_naturally && !tripped(&first));
        let second = agent.run(vec![Message::user("two")], None).await.unwrap();
        assert!(tripped(&second), "the second reply passes the cap");
        let third = agent.run(vec![Message::user("three")], None).await.unwrap();
        assert!(tripped(&third));

        assert_eq!(models(&nous).await, ["primary-model"; 2]);
        assert_eq!(models(&deepseek).await, ["deepseek-chat"; 2]);
        let spent = crate::SessionPersistence::new(home.path())
            .session_spend_usd("fixture")
            .unwrap();
        assert!((spent - 2.0 * reply_usd).abs() < 1e-9, "{spent}");
    }

    #[tokio::test]
    async fn each_entry_of_a_chain_of_3_is_tried_at_its_own_address() {
        if isolated("each_entry_of_a_chain_of_3_is_tried_at_its_own_address") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let nous = fake_provider("nous", vec![refusal(402, "Insufficient credits")]).await;
        let openai = fake_provider("openai", vec![refusal(429, "Slow down")]).await;
        let deepseek = fake_provider("deepseek", vec![refusal(401, "Key revoked")]).await;
        let groq = fake_provider("groq", vec![answer("fixture-model")]).await;
        let agent = agent_on_nous(
            &home,
            &[
                ("nous", &nous),
                ("openai", &openai),
                ("deepseek", &deepseek),
                ("groq", &groq),
            ],
            &[
                "openai:gpt-4.1",
                "deepseek:deepseek-chat",
                "groq:fixture-model",
            ],
            Some(1.0),
        );

        let result = agent.run(vec![Message::user("one")], None).await.unwrap();

        assert!(result.finished_naturally);
        assert_eq!(models(&nous).await, ["primary-model"]);
        assert_eq!(models(&openai).await, ["gpt-4.1"]);
        assert_eq!(models(&deepseek).await, ["deepseek-chat"]);
        assert_eq!(models(&groq).await, ["fixture-model"]);
    }

    #[tokio::test]
    async fn a_fallback_that_cannot_be_used_is_not_sent_to_the_primary() {
        if isolated("a_fallback_that_cannot_be_used_is_not_sent_to_the_primary") {
            return;
        }
        for (policy, reason) in [
            (None, "No base_url configured"),
            (Some(("HERMES_CLOUD_ESCALATION", "never")), "local-only"),
            (Some(("HERMES_REQUIRE_ZDR", "1")), "zero data retention"),
        ] {
            let home = tempfile::tempdir().unwrap();
            let nous = fake_provider("nous", vec![refusal(429, "Slow down")]).await;
            let groq = fake_provider("groq", vec![answer("fixture-model")]).await;
            let mut servers = vec![("nous", &nous)];
            if policy.is_some() {
                servers.push(("groq", &groq));
            }
            let _policy = policy.map(|(name, value)| EnvVarGuard::set(name, value));
            let agent = agent_on_nous(&home, &servers, &["groq:fixture-model"], None);

            let err = agent
                .run(vec![Message::user("one")], None)
                .await
                .unwrap_err()
                .to_string();

            assert!(err.contains(reason), "{err}");
            assert_eq!(models(&nous).await, ["primary-model"]);
            assert!(models(&groq).await.is_empty());
        }
    }

    #[tokio::test]
    async fn without_a_fallback_a_402_ends_the_run_at_once_and_frees_the_next_turn() {
        if isolated("without_a_fallback_a_402_ends_the_run_at_once_and_frees_the_next_turn") {
            return;
        }
        for streaming in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let nous = fake_provider(
                "nous",
                vec![
                    refusal(402, "Insufficient credits"),
                    answer("primary-model"),
                ],
            )
            .await;
            let agent = agent_on_nous(&home, &[("nous", &nous)], &[], Some(1.0));

            let prompt = vec![Message::user("one")];
            let refused = if streaming {
                agent.run_stream(prompt, None, Some(Box::new(|_| {}))).await
            } else {
                agent.run(prompt, None).await
            };
            assert!(refused.unwrap_err().to_string().contains("402"));
            assert_eq!(models(&nous).await.len(), 1);

            let next = agent.run(vec![Message::user("two")], None).await.unwrap();
            assert!(next.finished_naturally);
        }
    }

    #[tokio::test]
    async fn a_402_moves_to_the_next_key_of_the_pool() {
        if isolated("a_402_moves_to_the_next_key_of_the_pool") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let nous = fake_provider("nous", vec![answer("primary-model")]).await;
        Mock::given(header("authorization", "Bearer spent-key"))
            .respond_with(refusal(402, "Insufficient credits"))
            .mount(&nous)
            .await;
        let pool = Arc::new(CredentialPool::new(vec![
            "spent-key".into(),
            "nous-key".into(),
        ]));
        let mut agent = agent_on_nous(&home, &[("nous", &nous)], &[], Some(1.0))
            .with_primary_credential_pool(pool.clone());
        let primary = GenericProvider::new(format!("{}/v1", nous.uri()), "", "primary-model")
            .with_credential_pool(pool);
        agent.llm_provider = Arc::new(primary);

        let result = agent.run(vec![Message::user("one")], None).await.unwrap();

        assert!(result.finished_naturally);
        assert_eq!(models(&nous).await.len(), 2);
    }

    #[tokio::test]
    async fn a_fallback_gets_nested_tool_calls_and_not_the_primary_extra_body() {
        if isolated("a_fallback_gets_nested_tool_calls_and_not_the_primary_extra_body") {
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let nous = fake_provider("nous", vec![refusal(429, "Slow down")]).await;
        let xai = fake_provider("xai", vec![answer("grok-4")]).await;
        let servers = [("nous", &nous), ("xai", &xai)];
        let mut agent = agent_on_nous(&home, &servers, &["xai:grok-4"], None);
        agent.config.extra_body = Some(json!({"provider": {"order": ["fixture"]}}));
        // The client for xai sends chat completions whatever the mode says.
        let xai_config = agent.config.runtime_providers.get_mut("xai").unwrap();
        xai_config.api_mode = Some(ApiMode::CodexResponses);
        let call = json!({"id": "call-1", "name": "fixture_tool", "arguments": "{}"});
        let mut ctx = ContextManager::default_budget();
        ctx.add_message(Message::user("one"));
        ctx.add_message(Message::assistant_with_tool_calls(
            None,
            vec![serde_json::from_value(call).unwrap()],
        ));
        ctx.add_message(Message::tool_result("call-1", "done"));

        agent
            .call_llm_with_retry_inner(&ctx, &[], None, None)
            .await
            .unwrap();

        let requests = xai.received_requests().await.unwrap();
        let body: Value = requests[0].body_json().unwrap();
        let sent = &body["messages"][1]["tool_calls"][0];
        assert_eq!(sent["type"], "function", "{body}");
        assert_eq!(sent["function"]["name"], "fixture_tool", "{body}");
        assert!(body.get("provider").is_none(), "{body}");
    }

    #[test]
    fn a_fallback_provider_needs_a_key_and_a_known_address() {
        if isolated("a_fallback_provider_needs_a_key_and_a_known_address") {
            return;
        }
        for (provider, key, refused) in [
            ("groq", true, Some("No base_url configured")),
            ("deepseek", false, Some("No API key configured")),
            ("deepseek", true, None),
            ("anthropic", true, None),
            ("openrouter", true, None),
            ("minimax", true, None),
        ] {
            let home = tempfile::tempdir().unwrap();
            let fallback = format!("{provider}:fixture-model");
            let mut cfg = base_cfg(home.path());
            cfg.model = "nous:primary-model".into();
            cfg.retry.fallback_model = Some(fallback.clone());
            let config = RuntimeProviderConfig {
                api_key: key.then(|| "fixture-key".into()),
                ..RuntimeProviderConfig::default()
            };
            cfg.runtime_providers.insert(provider.into(), config);
            let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(DummyProvider));

            let err = agent.fallback_runtime(&fallback).err();

            match (err, refused) {
                (Some(err), Some(reason)) => assert!(err.to_string().contains(reason), "{err}"),
                (err, refused) => {
                    assert!(err.is_none() && refused.is_none(), "{provider}: {err:?}")
                }
            }
        }
    }

    #[test]
    fn only_a_restricting_value_counts_as_a_policy() {
        if isolated("only_a_restricting_value_counts_as_a_policy") {
            return;
        }
        for (name, value, applies) in [
            ("HERMES_CLOUD_ESCALATION", "", false),
            ("HERMES_CLOUD_ESCALATION", " Allow ", false),
            ("HERMES_CLOUD_ESCALATION", "never", true),
            ("HERMES_CLOUD_ESCALATION", "unknown", true),
            ("HERMES_REQUIRE_ZDR", "allow", false),
            ("HERMES_REQUIRE_ZDR", "false", false),
            ("HERMES_REQUIRE_ZDR", "0", false),
            ("HERMES_REQUIRE_ZDR", "off", false),
            ("HERMES_REQUIRE_ZDR", "1", true),
        ] {
            let _policy = EnvVarGuard::set(name, value);
            assert_eq!(outbound_policy_applies(), applies, "{name}={value}");
        }
    }

    #[test]
    fn only_a_configured_fallback_leaves_the_primary() {
        if isolated("only_a_configured_fallback_leaves_the_primary") {
            return;
        }
        for (primary, fallback, configured, leaves) in [
            ("nous:primary-model", "openai:gpt-4o-mini", true, true),
            // The built-in last resort, which nobody configured.
            ("nous:primary-model", "openai:gpt-4o-mini", false, false),
            ("nous:primary-model", "NOUS:spare-model", true, false),
            ("nous:primary-model", "spare-model", true, false),
            ("nous:primary-model", "main:spare-model", true, false),
            // One provider name, but another address.
            (
                "minimax:primary-model",
                "minimax-cn:spare-model",
                true,
                true,
            ),
        ] {
            let mut cfg = AgentConfig {
                model: primary.into(),
                ..AgentConfig::default()
            };
            let _home = isolate_route_learning_home(&mut cfg);
            cfg.retry.fallback_models = configured
                .then(|| fallback.to_string())
                .into_iter()
                .collect();
            for name in ["openai", "minimax-cn"] {
                cfg.runtime_providers.insert(
                    name.into(),
                    RuntimeProviderConfig {
                        api_key: Some(format!("{name}-key")),
                        ..RuntimeProviderConfig::default()
                    },
                );
            }
            let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(DummyProvider));

            let runtime = agent.fallback_runtime(fallback).unwrap();

            assert_eq!(runtime.is_some(), leaves, "{primary} to {fallback}");
        }
    }

    #[test]
    fn out_of_credit_replies_are_classed_with_rate_limits() {
        for (err, want) in [
            ("API error 402 Payment Required: ", ErrorClass::RateLimit),
            (
                "API error 402 Payment Required: Insufficient Balance",
                ErrorClass::RateLimit,
            ),
            ("HTTP 402: no body", ErrorClass::RateLimit),
            (
                "API error 400 Bad Request: Your credit balance is too low to access the API",
                ErrorClass::RateLimit,
            ),
            (
                "API error 403 Forbidden: Your team has used all available credits",
                ErrorClass::RateLimit,
            ),
            ("API error 403 Forbidden: no access", ErrorClass::Auth),
            (
                "API error 401 Unauthorized: check your billing page",
                ErrorClass::Auth,
            ),
            (
                "API error 400 Bad Request: request req_402a failed",
                ErrorClass::Fatal,
            ),
            (
                "API error 400 Bad Request: Invalid 'tools[0].name': billing lookup",
                ErrorClass::Fatal,
            ),
        ] {
            assert_eq!(classify_error(err), want, "{err}");
        }
    }

    #[test]
    fn only_a_refusal_before_the_model_ran_frees_the_reservation() {
        for (err, unbilled) in [
            ("API error 401 Unauthorized: x", true),
            ("API error 402 Payment Required: x", true),
            ("API error 429 Too Many Requests: x", true),
            (
                "API error 400 Bad Request: Your credit balance is too low",
                true,
            ),
            (
                "API error 403 Forbidden: Your team has used all available credits",
                true,
            ),
            ("API error 400 Bad Request: x", false),
            ("API error 403 Forbidden: no access", false),
            (
                "API error 502 Bad Gateway: upstream sent 402 Payment Required",
                false,
            ),
            (
                "API error 502 Bad Gateway: upstream sent 429 Too Many Requests",
                false,
            ),
            ("Stream read error: 429", false),
        ] {
            let err = AgentError::LlmApi(err.into());
            assert_eq!(is_unbilled_refusal(&err), unbilled, "{err}");
        }
    }
}
