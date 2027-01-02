// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

mod coverage_agent_loop_part2 {
    use super::coverage_agent_loop::{
        base_cfg, make_schema, make_tc, poisoned_mutex, with_trace, QueueProvider,
    };
    use super::*;

    #[test]
    fn finalizer_helpers_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set("HERMES_HOME", home.path().to_str().unwrap());

        // claim_output_guard.rs
        assert!((objective_eval_score("mystery") - 0.4).abs() < 1e-9);

        // contextlattice_cost.rs
        assert!(!is_contextlattice_shell_invocation("not-json"));
        assert!(!is_safe_background_review_message("   "));
        let review_msgs = vec![
            Message {
                role: MessageRole::Tool,
                content: None,
                ..Message::tool_result("0", "")
            },
            Message::tool_result("1", "bad-json"),
            Message::tool_result("2", r#"{"success":true,"message":""}"#),
            Message::tool_result(
                "3",
                r#"{"success":true,"message":"entry removed","target":"user"}"#,
            ),
            Message::tool_result(
                "4",
                r#"{"success":true,"message":"entry replaced","target":"custom"}"#,
            ),
            Message::tool_result(
                "5",
                r#"{"success":true,"message":"entry added","target":""}"#,
            ),
            Message::tool_result("6", r#"{"success":true,"message":"checked"}"#),
        ];
        let summary = summarize_background_review_result(&review_msgs).unwrap();
        assert!(summary.contains("User profile updated"));
        assert!(summary.contains("custom updated"));
        assert_eq!(
            default_model_cost_per_million("gpt-4o-mini"),
            Some((0.15, 0.60))
        );
        assert_eq!(default_model_cost_per_million("o3"), Some((10.0, 40.0)));
        assert_eq!(
            extract_objective_state_marker("objective_state=advancing"),
            "advancing"
        );
        assert_eq!(
            extract_objective_state_marker("objective_state: flat"),
            "flat"
        );
        assert_eq!(
            extract_objective_state_marker("objective_state=   \nobjective_state:   "),
            "unspecified"
        );
        assert_eq!(
            extract_marker_values("path=\npath=a\npath=b\npath=c", "path=", 2),
            vec!["a", "b"]
        );
        let u_a = UsageStats {
            estimated_cost: Some(1.0),
            ..Default::default()
        };
        let u_none = UsageStats::default();
        assert_eq!(
            merge_usage(Some(u_a.clone()), &u_none).estimated_cost,
            Some(1.0)
        );
        assert_eq!(merge_usage(Some(u_none), &u_a).estimated_cost, Some(1.0));

        // google_workspace.rs & session_intent.rs
        let gmail_msgs = vec![
            Message::user("check my gmail inbox"),
            Message::tool_result_with_name("t1", "skill_view", "Google Workspace skill guide"),
            Message::assistant_with_tool_calls(
                None,
                vec![make_tc(
                    "c1",
                    "terminal",
                    r#"{"command":"python google-workspace/setup.py"}"#,
                )],
            ),
            Message::tool_result_with_name("c1", "terminal", "NOT_AUTHENTICATED error"),
        ];
        assert!(google_workspace_auth_blocker_mutation_guard(
            &gmail_msgs,
            &[make_tc("m1", "terminal", r#"{"command":"echo dummy"}"#)]
        )
        .is_some());
        assert!(history_includes_google_workspace_auth_blocker(&gmail_msgs));
        assert_eq!(RepoReviewToolProfileMode::parse("invalid"), None);
        assert_eq!(RepoReviewToolProfileMode::Off.as_str(), "off");

        // tool_budget.rs
        let repo_msgs = vec![Message::user(
            "research and investigate src/lib.rs root cause",
        )];
        let mut budget_state = RepoReviewBudgetState {
            repeat_streak: 5,
            low_signal_streak: 5,
            last_discovery_signature: None,
            last_signal_score: 0.0,
        };
        {
            let _g = EnvVarGuard::set("HERMES_REPO_REVIEW_DISCOVERY_BUDGET_MODE", "off");
            let mut calls = vec![make_tc("1", "search_files", "{}")];
            assert!(apply_repo_review_discovery_budget_policy(
                &mut calls,
                &repo_msgs,
                &mut budget_state
            )
            .is_none());
        }
        {
            let _g = EnvVarGuard::set("HERMES_REPO_REVIEW_DISCOVERY_BUDGET_MODE", "enforce");
            let mut calls = vec![
                make_tc("1", "todo", "{}"),
                make_tc("2", "search_files", "{}"),
                make_tc("3", "search_files", "{}"),
            ];
            let note = apply_repo_review_discovery_budget_policy(
                &mut calls,
                &repo_msgs,
                &mut budget_state,
            );
            assert!(note.is_some());
            assert!(calls.iter().any(|c| c.function.name == "todo"));
        }
    }

    #[test]
    fn tools_background_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let mut cfg = base_cfg(home.path());
        cfg.session_id = None;
        cfg.max_turns = 0;
        cfg.retry.fallback_model = Some("openai:gpt-6-luna".into());
        cfg.background_review_enabled = true;
        cfg.background_review_metrics_enabled = true;
        cfg.skill_creation_nudge_interval = 1;

        let mut reg = ToolRegistry::new();
        reg.register(
            "skill_manage",
            make_schema("skill_manage"),
            Arc::new(|_| Ok("ok".into())),
        );
        reg.register(
            "delegate_task",
            make_schema("delegate_task"),
            Arc::new(|args| Ok(args.to_string())),
        );
        let reg = Arc::new(reg);
        let err_provider =
            QueueProvider::from_responses(vec![Err(AgentError::LlmApi("fail".into()))]);
        let mut agent = AgentLoop::new(cfg, reg.clone(), err_provider);

        let mut ctx = ContextManager::new(1000);
        AgentLoop::sync_stored_tool_calls(&mut ctx, 99, &[]);
        let mut search_tc = make_tc("s1", "session_search", "{}");
        agent.hydrate_session_search_args(&mut search_tc);

        let cheap_cfg = |provider: Option<&str>, model: Option<&str>| CheapModelRouteConfig {
            provider: provider.map(str::to_string),
            model: model.map(str::to_string),
            base_url: None,
            api_key_env: None,
        };
        assert!(agent
            .try_build_cheap_runtime(&cheap_cfg(None, None), None)
            .is_err());
        assert!(agent
            .try_build_cheap_runtime(&cheap_cfg(Some("openai"), None), None)
            .is_err());
        {
            let _c = EnvVarGuard::set(
                "HERMES_COPILOT_ACP_COMMAND",
                "definitely_missing_binary_xyz",
            );
            assert!(agent
                .try_build_cheap_runtime(&cheap_cfg(Some("copilot-acp"), Some("gpt-4o")), None)
                .is_err());
        }
        {
            let exe = std::env::current_exe().unwrap();
            let _c = EnvVarGuard::set("HERMES_COPILOT_ACP_COMMAND", exe.to_str().unwrap());
            assert!(agent
                .try_build_cheap_runtime(&cheap_cfg(Some("copilot-acp"), Some("gpt-4o")), None)
                .is_ok());
        }

        // Route learning expired removal + disabled + poisoned
        agent.route_learning.lock().unwrap().insert(
            "openai:stale".into(),
            RouteLearningStats {
                samples: 1,
                success_rate: 1.0,
                avg_latency_ms: 100.0,
                consecutive_failures: 0,
                updated_at_unix_ms: 1,
            },
        );
        assert!(agent.route_learning_stats_for_key("openai:stale").is_none());
        {
            let _off = EnvVarGuard::set("HERMES_SMART_ROUTING_LEARNING_ENABLED", "0");
            agent.update_route_learning(None, Some("gpt-4o"), 10, true);
        }
        agent.route_learning = poisoned_mutex(HashMap::new());
        assert!(agent.route_learning_stats_for_key("openai:x").is_none());
        agent.update_route_learning(None, Some("gpt-4o"), 10, true);

        assert_eq!(
            agent.resolve_cost_degrade_model().as_deref(),
            Some("openai:gpt-6-luna")
        );
        assert_eq!(
            agent
                .resolve_reliability_degrade_model("openai:gpt-4o", None)
                .as_deref(),
            Some("openai:gpt-6-luna")
        );
        assert_eq!(
            agent.resolve_reliability_degrade_model("openai:gpt-6-luna", None),
            None
        );
        agent.config.retry.fallback_model = Some("   ".into());
        assert!(agent.resolve_cost_degrade_model().is_some());
        assert_eq!(agent.background_review_config().max_turns, 16);

        let term_res = AgentLoop::execute_tool_call_terminal(
            &reg,
            "d1",
            "delegate_task",
            json!({"task": "sub"}),
            2,
            0,
            Some(1.5),
        );
        assert!(term_res.content.contains("parent_budget_remaining_usd"));
        let non_obj = AgentLoop::execute_tool_call_terminal(
            &reg,
            "d2",
            "delegate_task",
            json!(123),
            2,
            0,
            None,
        );
        assert_eq!(non_obj.content, "123");

        {
            let _paused = EnvVarGuard::set("HERMES_DELEGATION_PAUSED", "1");
            let mut calls = vec![make_tc("d1", "delegate_task", "{}")];
            agent.cap_delegates(&mut calls);
            assert!(calls.is_empty());
            let mut other = vec![make_tc("o1", "echo", "{}")];
            agent.cap_delegates(&mut other);
            assert_eq!(other.len(), 1);
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        with_trace(|| {
            rt.block_on(async {
                // Orchestrated delegate_task without toolset (inherits tool_schemas)
                let orch = Arc::new(
                    crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
                        &agent,
                        home.path().to_path_buf(),
                    ),
                );
                let orch_agent =
                    AgentLoop::new(base_cfg(home.path()), reg.clone(), Arc::new(DummyProvider))
                        .with_sub_agent_orchestrator(orch)
                        .with_plugins(poisoned_mutex(PluginManager::new()));
                let mut errs = Vec::new();
                let res = orch_agent
                    .execute_tool_calls(
                        &[
                            make_tc("d1", "delegate_task", r#"{"task":"child"}"#),
                            make_tc("s1", "skill_manage", "{}"),
                        ],
                        1,
                        2,
                        &[make_schema("skill_manage")],
                        false,
                        None,
                        None,
                        usize::MAX,
                        &mut errs,
                    )
                    .await;
                assert_eq!(res.len(), 2);

                // Unmatched middleware ToolResult skips post-tool hook/callback without panicking
                let seen_tools = Arc::new(Mutex::new(Vec::<String>::new()));
                let seen_ref = seen_tools.clone();
                let outcomes = Arc::new(Mutex::new(Vec::new()));
                let outcomes_ref = outcomes.clone();
                let post_agent =
                    AgentLoop::new(base_cfg(home.path()), reg.clone(), Arc::new(DummyProvider))
                        .with_callbacks(AgentCallbacks {
                            on_tool_complete: Some(Box::new(move |name, _| {
                                seen_ref.lock().unwrap().push(name.to_string());
                            })),
                            on_tool_outcome: Some(Box::new(move |_, result, failed| {
                                outcomes_ref
                                    .lock()
                                    .expect("outcomes")
                                    .push((result.to_string(), failed));
                            })),
                            ..Default::default()
                        });
                post_agent.notify_post_tool_results(
                    &[
                        make_tc("m1", "skill_manage", "{}"),
                        make_tc("m2", "skill_manage", "{}"),
                    ],
                    &[
                        ToolResult::ok("unmatched-middleware-id", "ignored"),
                        ToolResult::ok("m1", "ok"),
                        ToolResult::err("m2", "refused"),
                    ],
                    1,
                );
                assert_eq!(
                    *seen_tools.lock().unwrap(),
                    vec!["skill_manage".to_string(); 2]
                );
                assert_eq!(
                    *outcomes.lock().expect("outcomes"),
                    [("ok".to_string(), false), ("refused".to_string(), true)]
                );

                // Code index refresh JoinError logs warning cleanly
                AgentLoop::log_code_index_refresh_result(Ok(()));
                let join_err =
                    tokio::task::spawn_blocking(|| panic!("simulated refresh panic")).await;
                assert!(join_err.is_err());
                AgentLoop::log_code_index_refresh_result(join_err);

                // Background review: below threshold (no-op) + due with fresh failing provider
                agent.evolution_counters.lock().unwrap().iters_since_skill = 0;
                assert!(agent.spawn_background_review(1, &ctx, false).is_none());

                let mut rev_cfg = base_cfg(home.path());
                rev_cfg.background_review_enabled = true;
                rev_cfg.skill_creation_nudge_interval = 1;
                // Keep the checkout scan outside the dispatch deadline.
                rev_cfg.code_index_enabled = false;
                let rev_provider =
                    QueueProvider::from_responses(vec![Err(AgentError::LlmApi("fail".into()))]);
                let rev_agent = AgentLoop::new(rev_cfg, reg.clone(), rev_provider.clone());
                rev_agent
                    .evolution_counters
                    .lock()
                    .unwrap()
                    .iters_since_skill = 1;
                let review_handle = rev_agent
                    .spawn_background_review(1, &ctx, false)
                    .expect("background review task should be spawned");
                tokio::time::timeout(Duration::from_secs(2), review_handle)
                    .await
                    .expect("background review task should finish within timeout")
                    .expect("background review task should not panic");
                assert_eq!(rev_provider.remaining_responses(), 0);
            });
        });
    }
}
