// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

    /// A loop with a provider of each kind: `mock` stands in for the cloud.
    fn cloud_rule_agent(cloud_escalation: CloudEscalationPolicy) -> AgentLoop {
        let provider = |url: &str| RuntimeProviderConfig {
            api_key: Some("made-up".to_string()),
            base_url: Some(url.to_string()),
            ..RuntimeProviderConfig::default()
        };
        let config = AgentConfig {
            model: "ollama:main".to_string(),
            cloud_escalation,
            runtime_providers: HashMap::from([
                ("mock".to_string(), provider("http://127.0.0.1:9")),
                ("ollama".to_string(), provider("http://127.0.0.1:9")),
                ("anthropic".to_string(), provider("http://127.0.0.1:9")),
                ("moa".to_string(), provider("https://cloud.invalid/v1")),
                ("custom".to_string(), provider("https://cloud.invalid/v1")),
            ]),
            ..AgentConfig::default()
        };
        AgentLoop::new(config, Arc::new(ToolRegistry::new()), Arc::new(DummyProvider))
    }

    #[test]
    fn a_route_of_the_loop_stays_on_this_computer_when_the_rule_says_so() {
        if run_isolated_agent_test(
            "agent_loop::tests::a_route_of_the_loop_stays_on_this_computer_when_the_rule_says_so",
        ) {
            return;
        }
        let build = |rule, provider: &str| {
            let agent = cloud_rule_agent(rule);
            let route = agent.build_runtime_provider(provider, "m", None, None, None, None, None);
            let delegate = agent.build_delegation_runtime_provider(provider, "m", None, None);
            assert_eq!(route.is_ok(), delegate.is_ok(), "{provider}");
            route.map(|_| ()).map_err(|err| err.to_string())
        };
        let cloud = ["mock", "custom", "moa", "vertex", "openrouter", "bedrock"];
        for provider in cloud {
            let err = build(CloudEscalationPolicy::Never, provider).unwrap_err();
            assert!(err.contains("cloud_escalation"), "{provider}: {err}");
        }
        for provider in ["ollama", "anthropic"] {
            assert_eq!(build(CloudEscalationPolicy::Never, provider), Ok(()), "{provider}");
        }
        for provider in ["mock", "custom", "vertex", "ollama"] {
            assert_eq!(build(CloudEscalationPolicy::Allow, provider), Ok(()), "{provider}");
        }
        std::env::set_var(crate::local_policy::CLOUD_ESCALATION_ENV, "never");
        assert!(build(CloudEscalationPolicy::Allow, "mock").is_err(), "the environment's limit");
    }

    #[tokio::test]
    async fn a_route_of_the_loop_asks_for_no_ollama_cloud_model_when_the_rule_says_so() {
        let agent = cloud_rule_agent(CloudEscalationPolicy::Never);
        for (provider, model) in [("ollama", "gpt-oss:20b-cloud"), ("anthropic", "gemma4:cloud")] {
            let route = agent.build_runtime_provider(provider, model, None, None, None, None, None);
            let delegate = agent.build_delegation_runtime_provider(provider, model, None, None);
            for built in [route.unwrap(), delegate.unwrap()] {
                let err = built
                    .chat_completion(&[Message::user("private")], &[], None, None, None, None)
                    .await
                    .unwrap_err()
                    .to_string();
                assert!(err.contains("Ollama runs this model in its cloud"), "{model}: {err}");
            }
        }
    }

    #[tokio::test]
    async fn a_route_on_this_computer_uses_the_keys_of_its_credential_pool() {
        let agent = cloud_rule_agent(CloudEscalationPolicy::Never);
        let pool = Arc::new(CredentialPool::single("pool-key"));
        for provider in ["ollama", "anthropic"] {
            let server = wiremock::MockServer::start().await;
            let (url, pool) = (server.uri(), Some(&pool));
            let route =
                agent.build_runtime_provider(provider, "m", Some(&url), None, None, None, pool);
            // The server answers 404 to everything. Only the key it was sent matters here.
            let _ = route
                .unwrap()
                .chat_completion(&[Message::user("hello")], &[], None, None, None, None)
                .await;
            let requests = server.received_requests().await.unwrap();
            let sent = format!("{:?}", requests.first().expect("a request").headers);
            assert!(sent.contains("pool-key") && !sent.contains("made-up"), "{provider}: {sent}");
        }
    }
