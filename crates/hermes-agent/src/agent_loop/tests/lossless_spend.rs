fn summary_usage(cost: Option<f64>) -> UsageStats {
    UsageStats {
        prompt_tokens: 5_000,
        completion_tokens: 500,
        total_tokens: 5_500,
        estimated_cost: cost,
        ..Default::default()
    }
}

fn summary_budget(session: &str) -> AgentConfig {
    AgentConfig {
        max_cost_usd: Some(1.0),
        prompt_cost_per_million_usd: Some(1.0),
        completion_cost_per_million_usd: Some(2.0),
        ..summary_config(session, true)
    }
}

#[test]
fn lossless_summary_uses_the_forced_budget_route() {
    if run_isolated_agent_test("agent_loop::tests::lossless_summary_uses_the_forced_budget_route") {
        return;
    }
    block_on(async {
        use wiremock::matchers::{body_partial_json, method};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({"model": "budget-small"})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "model": "budget-small",
                "choices": [{"message": {"role": "assistant", "content": "rejected"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 5000, "completion_tokens": 500, "total_tokens": 5500}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let primary = SummaryScript::new(good_summary, None);
        let (agent, home) = summary_agent(
            summary_budget("summary-route"),
            ToolRegistry::new(),
            primary.clone(),
        );
        let mut state = compacted_run(&agent, &home).await;
        let mut route = agent.turn_route_cost_guard("custom:budget-small".into());
        route.base_url = Some(format!("{}/v1", server.uri()));
        state.forced_runtime_route = Some(route);
        assert_eq!(
            agent.summary_pricing_model(&state, "budget-small"),
            "custom:budget-small"
        );
        assert_eq!(
            agent.summary_pricing_model(&state, "different"),
            "different"
        );
        agent.finish_lossless_compaction(&mut state).await;
        assert!(primary.requests(true).is_empty());
        assert_eq!(state.reported_cost(), Some(0.006));
        server.verify().await;
    });
}

#[test]
fn lossless_summary_skips_an_unavailable_forced_route() {
    if run_isolated_agent_test(
        "agent_loop::tests::lossless_summary_skips_an_unavailable_forced_route",
    ) {
        return;
    }
    let primary = SummaryScript::new(good_summary, None);
    let (agent, home) = summary_agent(
        summary_budget("summary-unavailable"),
        ToolRegistry::new(),
        primary.clone(),
    );
    let mut state = block_on(compacted_run(&agent, &home));
    let before = state.ctx.get_messages().to_vec();
    state.forced_runtime_route = Some(agent.turn_route_cost_guard("missing-fixture:small".into()));
    block_on(agent.finish_lossless_compaction(&mut state));
    assert!(primary.requests(true).is_empty());
    assert_eq!(state.ctx.get_messages(), before);
    assert_eq!(state.reported_cost(), Some(0.0));
}

#[test]
fn a_summary_keeps_the_configured_provider_when_the_reply_echoes_the_wire_model() {
    let session = "summary-prefixed-model";
    let config = AgentConfig {
        model: "deepseek:deepseek-chat".into(),
        provider: None,
        max_cost_usd: Some(1.0),
        ..summary_config(session, true)
    };
    let usage = summary_usage(None);
    let expected = estimate_usage_cost_usd(&usage, &config.model, &config).expect("listed rate");
    let provider = SummaryScript::with_summary_usage(good_summary, None, Some(usage));
    let (agent, home) = summary_agent(config, ToolRegistry::new(), provider.clone());
    let agent = agent.with_session_budget_root(home.path().into());
    let store = crate::SessionPersistence::new(home.path());
    assert_eq!(store.session_spend_usd(session).unwrap(), 0.0);
    let mut state = block_on(compacted_run(&agent, &home));
    assert_eq!(
        agent.summary_pricing_model(&state, "substitute"),
        "substitute"
    );
    block_on(agent.finish_lossless_compaction(&mut state));
    assert_eq!(provider.requests(true).len(), 1);
    assert_eq!(state.reported_cost(), Some(expected));
    assert_eq!(store.session_spend_usd(session).unwrap(), expected);
}

#[test]
fn unconfirmed_summary_spend_flushes_memory_before_stopping() {
    let session = "summary-unconfirmed-flush";
    let config = AgentConfig {
        skip_memory: false,
        ..summary_budget(session)
    };
    let provider = SummaryScript::new(good_summary, None);
    let (agent, home) = summary_agent(config, ToolRegistry::new(), provider.clone());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let (_, manager) = agent_with_session_end_hook(Arc::new(SessionTrackingHook {
        session: Mutex::new(session.into()),
        captured: captured.clone(),
    }));
    let agent = agent
        .with_memory(manager)
        .with_session_budget_root(home.path().into());
    let result = run_in_loop(&agent, lossless_history(), false);
    assert!(!result.finished_naturally);
    assert_eq!(provider.requests(true).len(), 1);
    assert!(provider.requests(false).is_empty());
    assert_eq!(*captured.lock().unwrap(), [session]);
}

#[test]
fn a_priced_summary_below_the_cap_charges_once_even_if_the_envelope_is_rejected() {
    for stream in [false, true] {
        for accepted in [false, true] {
            let session = format!("summary-paid-{stream}-{accepted}");
            let summarise: Summarise = if accepted {
                good_summary
            } else {
                |_| Ok("invalid".into())
            };
            let provider =
                SummaryScript::with_summary_usage(summarise, None, Some(summary_usage(None)));
            let (agent, home) = summary_agent(
                summary_budget(&session),
                ToolRegistry::new(),
                provider.clone(),
            );
            let agent = agent.with_session_budget_root(home.path().into());
            let result = run_in_loop(&agent, lossless_history(), stream);
            assert!(result.finished_naturally);
            assert_eq!(provider.requests(true).len(), 1);
            let turns = provider.requests(false);
            assert_eq!(turns.len(), 1);
            assert_eq!(
                lossless_summary_text(&turns[0].messages).contains("> Model summary."),
                accepted
            );
            assert_eq!(result.session_cost_usd, Some(0.006));
            assert_eq!(result.usage, Some(summary_usage(Some(0.006))));
            let store = crate::SessionPersistence::new(home.path());
            assert_eq!(store.session_spend_usd(&session).unwrap(), 0.006);
            store
                .begin_budget_request(&session)
                .expect("charge settled");
        }
    }
}

#[test]
fn a_summary_that_exhausts_the_cap_prevents_the_next_turn() {
    for stream in [false, true] {
        let session = format!("summary-cap-{stream}");
        let provider =
            SummaryScript::with_summary_usage(good_summary, None, Some(summary_usage(Some(0.75))));
        let (agent, home) = summary_agent(
            summary_budget(&session),
            ToolRegistry::new(),
            provider.clone(),
        );
        let agent = agent.with_session_budget_root(home.path().into());
        let store = crate::SessionPersistence::new(home.path());
        assert_eq!(store.session_spend_usd(&session).unwrap(), 0.0);
        store.begin_budget_request(&session).unwrap();
        store.charge_session(&session, 0.25).unwrap();
        let result = run_in_loop(&agent, lossless_history(), stream);
        assert!(!result.finished_naturally && tripped(&result));
        assert_eq!(provider.requests(true).len(), 1);
        assert!(provider.requests(false).is_empty());
        assert_eq!(result.session_cost_usd, Some(0.75));
        assert_eq!(store.session_spend_usd(&session).unwrap(), 1.0);
        assert!(!result.messages.iter().any(|m| m
            .content
            .as_deref()
            .is_some_and(|s| s.starts_with("<context-summary"))));
    }
}

#[test]
fn insufficient_headroom_keeps_the_heuristic_without_reserving_or_dispatching() {
    let config = summary_budget("summary-headroom");
    let provider = SummaryScript::new(good_summary, None);
    let (agent, home) = summary_agent(config, ToolRegistry::new(), provider.clone());
    for spent in [0.499, 0.5] {
        let mut state = block_on(compacted_run(&agent, &home));
        state.spent_before_run_usd = 0.5;
        state.session_cost_usd = spent;
        let before = state.ctx.get_messages().to_vec();
        block_on(agent.finish_lossless_compaction(&mut state));
        assert_eq!(state.ctx.get_messages(), before);
        assert_eq!(state.session_cost_usd, spent);
        assert!(!state.summary_spend_unconfirmed);
        assert!(provider.requests(true).is_empty());
    }
}

#[test]
fn a_definite_summary_rejection_releases_only_its_own_reservation() {
    let session = "summary-rejected";
    let provider = SummaryScript::new(|_| Err(AgentError::AuthFailed("denied".into())), None);
    let (agent, home) = summary_agent(
        summary_budget(session),
        ToolRegistry::new(),
        provider.clone(),
    );
    let agent = agent.with_session_budget_root(home.path().into());
    let result = run_in_loop(&agent, lossless_history(), false);
    assert!(result.finished_naturally);
    assert_eq!(provider.requests(true).len(), 1);
    assert_eq!(provider.requests(false).len(), 1);
    assert_eq!(result.session_cost_usd, Some(0.0));
    let store = crate::SessionPersistence::new(home.path());
    store.begin_budget_request(session).unwrap();
    let result = run_in_loop(&agent, lossless_history(), false);
    assert!(!result.finished_naturally);
    assert_eq!(provider.requests(true).len(), 1);
    assert_eq!(provider.requests(false).len(), 1);
    assert!(store.begin_budget_request(session).is_err());
}

#[tokio::test]
async fn an_existing_interrupt_does_not_reserve_or_dispatch_summary_work() {
    let session = "summary-already-stopped";
    let provider = SummaryScript::new(good_summary, None);
    let (agent, home) = summary_agent(
        summary_budget(session),
        ToolRegistry::new(),
        provider.clone(),
    );
    let agent = agent.with_session_budget_root(home.path().into());
    let store = crate::SessionPersistence::new(home.path());
    assert_eq!(store.session_spend_usd(session).unwrap(), 0.0);
    let mut state = compacted_run(&agent, &home).await;
    let before = state.ctx.get_messages().to_vec();
    agent.interrupt.interrupt(None);
    agent.finish_lossless_compaction(&mut state).await;
    assert_eq!(state.ctx.get_messages(), before);
    assert!(provider.requests(true).is_empty());
    assert_eq!(state.reported_cost(), Some(0.0));
    store
        .begin_budget_request(session)
        .expect("nothing reserved");
}

#[tokio::test]
async fn a_missing_price_preserves_token_counts_but_never_reports_a_partial_total() {
    let session = "summary-priced-and-unpriced";
    let provider = SummaryScript::with_summary_usage(good_summary, None, Some(summary_usage(None)));
    let config = AgentConfig {
        model: "unlisted-summary-model".into(),
        ..summary_config(session, true)
    };
    let (agent, home) = summary_agent(config, ToolRegistry::new(), provider);
    let mut state = compacted_run(&agent, &home).await;
    state.record_usage(&summary_usage(Some(0.3)));
    state.session_cost_usd = 0.3;
    agent.finish_lossless_compaction(&mut state).await;
    assert_eq!(state.session_cost_usd, 0.3);
    assert_eq!(
        state.accumulated_usage.as_ref().unwrap().estimated_cost,
        Some(0.3)
    );
    assert_eq!(state.reported_cost(), None);
    let result =
        AgentLoop::complete_memory_flush(agent.run_unified_loop(&mut state, &RunMode::Blocking))
            .await
            .unwrap();
    assert!(result.finished_naturally);
    assert_eq!(result.session_cost_usd, None);
    assert_eq!(agent.last_run_known_cost_usd(), 0.3);
    assert!(agent.last_run_spend_unconfirmed());
    let usage = result.usage.unwrap();
    assert_eq!(usage.total_tokens, 11_000);
    assert_eq!(usage.estimated_cost, None);

    let follow_up_provider =
        SummaryScript::with_summary_usage(good_summary, None, Some(summary_usage(Some(0.1))));
    let (follow_up_agent, _home2) = summary_agent(
        summary_config(session, true),
        ToolRegistry::new(),
        follow_up_provider.clone(),
    );
    follow_up_agent.set_session_spent_usd(agent.last_run_known_cost_usd());
    follow_up_agent.set_session_spend_unconfirmed(agent.last_run_spend_unconfirmed());
    let stopped = follow_up_agent
        .run(vec![Message::user("continue")], None)
        .await
        .unwrap();
    assert!(!stopped.finished_naturally);
    assert_eq!(stopped.session_cost_usd, None);
    assert!(follow_up_provider.requests(false).is_empty());
}

#[test]
fn a_summary_cannot_overflow_confirmed_session_spend() {
    let session = "summary-overflow";
    let provider =
        SummaryScript::with_summary_usage(good_summary, None, Some(summary_usage(Some(f64::MAX))));
    let config = AgentConfig {
        max_cost_usd: Some(f64::MAX),
        ..summary_budget(session)
    };
    let (agent, home) = summary_agent(config, ToolRegistry::new(), provider);
    let agent = agent.with_session_budget_root(home.path().into());
    let store = crate::SessionPersistence::new(home.path());
    assert_eq!(store.session_spend_usd(session).unwrap(), 0.0);
    store.begin_budget_request(session).unwrap();
    store.charge_session(session, f64::MAX / 2.0).unwrap();
    let result = run_in_loop(&agent, lossless_history(), false);
    assert_eq!(result.session_cost_usd, None);
    assert_eq!(store.session_spend_usd(session).unwrap(), f64::MAX / 2.0);
    assert!(store.begin_budget_request(session).is_err());
}

#[test]
fn an_unpriced_reply_never_turns_into_a_free_summary() {
    for cap in [Some(1.0), None] {
        for usage in [
            None,
            Some(summary_usage(Some(f64::NAN))),
            Some(summary_usage(Some(-1.0))),
        ] {
            let session = "summary-missing-price";
            let tokens = usage.as_ref().map(|stats| stats.total_tokens);
            let provider = SummaryScript::with_summary_usage(good_summary, None, usage);
            let config = AgentConfig {
                max_cost_usd: cap,
                ..summary_budget(session)
            };
            let (agent, home) = summary_agent(config, ToolRegistry::new(), provider.clone());
            let agent = agent.with_session_budget_root(home.path().into());
            let result = run_in_loop(&agent, lossless_history(), false);
            assert_eq!(result.finished_naturally, cap.is_none());
            assert_eq!(result.session_cost_usd, None);
            assert_eq!(
                result.usage.as_ref().map(|stats| stats.total_tokens),
                tokens
            );
            assert_eq!(result.usage.and_then(|u| u.estimated_cost), None);
            assert_eq!(provider.requests(true).len(), 1);
            assert_eq!(provider.requests(false).len(), usize::from(cap.is_none()));
            if cap.is_some() {
                let store = crate::SessionPersistence::new(home.path());
                assert!(store.begin_budget_request(session).is_err());
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancelled_capped_summaries_keep_the_archive_and_unconfirmed_spend() {
    for interrupt in [false, true] {
        let session = "summary-cancelled";
        let provider = Arc::new(SilentSummariser::default());
        let (agent, home) = summary_agent(
            summary_budget(session),
            ToolRegistry::new(),
            provider.clone(),
        );
        let agent = agent.with_session_budget_root(home.path().into());
        let mut run = std::pin::pin!(agent.run(lossless_history(), None));
        if interrupt {
            assert!(tokio::time::timeout(Duration::from_secs(10), run.as_mut())
                .await
                .is_err());
            agent.interrupt.interrupt(None);
        }
        let result = run.await.unwrap();
        assert!(!result.finished_naturally);
        assert_eq!(result.interrupted, interrupt);
        assert_eq!(result.session_cost_usd, None);
        assert_eq!(context_archives(&home).len(), 1);
        assert!(lossless_summary_text(&result.messages).contains("[Conversation summary]"));
        assert!(provider.seen.lock().unwrap().is_empty());
        let store = crate::SessionPersistence::new(home.path());
        assert!(store
            .begin_budget_request(session)
            .unwrap_err()
            .to_string()
            .contains("unconfirmed spend"));
    }
}

#[tokio::test]
async fn summary_spend_and_unconfirmed_flag_survive_an_error_turn() {
    struct FailMainProvider(Arc<SummaryScript>);

    #[async_trait::async_trait]
    impl LlmProvider for FailMainProvider {
        async fn chat_completion(
            &self,
            messages: &[Message],
            tools: &[ToolSchema],
            max_tokens: Option<u32>,
            temperature: Option<f64>,
            model: Option<&str>,
            extra_body: Option<&serde_json::Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            if max_tokens == Some(2048) {
                self.0
                    .chat_completion(messages, tools, max_tokens, temperature, model, extra_body)
                    .await
            } else {
                Err(AgentError::LlmApi("provider down".into()))
            }
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&serde_json::Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            futures::stream::once(async { Err(AgentError::LlmApi("provider down".into())) }).boxed()
        }
    }

    let session = "summary-err-turn";
    let script = SummaryScript::with_summary_usage(good_summary, None, Some(summary_usage(None)));
    let provider = Arc::new(FailMainProvider(script.clone()));
    let config = AgentConfig {
        max_cost_usd: None,
        model: "unlisted-summary-model".into(),
        ..summary_config(session, true)
    };
    let (agent, home) = summary_agent(config, ToolRegistry::new(), provider);
    let mut state = compacted_run(&agent, &home).await;
    state.record_usage(&summary_usage(Some(0.2)));
    state.session_cost_usd = 0.2;
    agent.finish_lossless_compaction(&mut state).await;
    let res = agent.run_unified_loop(&mut state, &RunMode::Blocking).await;
    assert!(matches!(res, Err(AgentError::LlmApi(_))), "{res:?}");
    assert_eq!(agent.last_run_known_cost_usd(), 0.2);
    assert!(agent.last_run_spend_unconfirmed());

    let follow_up_provider =
        SummaryScript::with_summary_usage(good_summary, None, Some(summary_usage(Some(0.1))));
    let (follow_up, _home2) = summary_agent(
        summary_budget(session),
        ToolRegistry::new(),
        follow_up_provider.clone(),
    );
    follow_up.set_session_spent_usd(agent.last_run_known_cost_usd());
    follow_up.set_session_spend_unconfirmed(agent.last_run_spend_unconfirmed());
    follow_up
        .last_run_known_cost_usd
        .store(0.42_f64.to_bits(), Ordering::Relaxed);
    follow_up
        .last_run_spend_unconfirmed
        .store(true, Ordering::Relaxed);
    let refused = follow_up
        .run(vec![Message::user("continue")], None)
        .await
        .unwrap();
    assert!(!refused.finished_naturally);
    assert_eq!(refused.session_cost_usd, None);
    assert!(refused
        .messages
        .last()
        .and_then(|m| m.content.as_deref())
        .is_some_and(|text| text.contains("unconfirmed")));
    assert_eq!(follow_up.last_run_known_cost_usd(), 0.0);
    assert!(!follow_up.last_run_spend_unconfirmed());
    assert!(follow_up_provider.requests(false).is_empty());
    // `run_stream` also clears stale last_run spend before returning the refusal.
    follow_up
        .last_run_known_cost_usd
        .store(0.42_f64.to_bits(), Ordering::Relaxed);
    follow_up
        .last_run_spend_unconfirmed
        .store(true, Ordering::Relaxed);
    let refused_again = follow_up
        .run_stream(
            vec![Message::user("continue again")],
            None,
            Some(Box::new(|_| {})),
        )
        .await
        .unwrap();
    assert!(!refused_again.finished_naturally);
    assert_eq!(follow_up.last_run_known_cost_usd(), 0.0);
    assert!(!follow_up.last_run_spend_unconfirmed());
}
