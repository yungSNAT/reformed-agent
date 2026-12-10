mod coverage_agent_loop {
    use super::*;
    use hermes_core::{FunctionCall, FunctionCallDelta, StreamDelta, ToolCallDelta};
    use std::collections::VecDeque;

    fn make_tc(id: &str, name: &str, args: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            function: FunctionCall {
                name: name.to_string(),
                arguments: args.to_string(),
            },
            extra_content: None,
        }
    }

    fn make_schema(name: &str) -> ToolSchema {
        ToolSchema::new(name, name, JsonSchema::new("object"))
    }

    fn poisoned_mutex<T: Send + 'static>(value: T) -> Arc<Mutex<T>> {
        let arc = Arc::new(Mutex::new(value));
        let cloned = arc.clone();
        let _ = std::thread::spawn(move || {
            let _guard = cloned.lock().unwrap();
            panic!("intentional poison");
        })
        .join();
        arc
    }

    fn with_trace<F: FnOnce() -> R, R>(f: F) -> R {
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(std::io::sink)
            .finish();
        let _guard = tracing::subscriber::set_default(sub);
        f()
    }

    fn base_cfg(home: &Path) -> AgentConfig {
        AgentConfig {
            hermes_home: Some(home.to_string_lossy().into_owned()),
            skip_memory: true,
            skip_context_files: true,
            max_turns: 4,
            ..AgentConfig::default()
        }
    }

    struct QueueProvider {
        responses: Mutex<VecDeque<Result<LlmResponse, AgentError>>>,
        streams: Mutex<VecDeque<Vec<Result<StreamChunk, AgentError>>>>,
    }

    impl QueueProvider {
        fn from_responses(items: Vec<Result<LlmResponse, AgentError>>) -> Arc<Self> {
            let mut streams = VecDeque::new();
            for item in &items {
                let chunks = match item {
                    Ok(resp) => {
                        let tool_calls = resp.message.tool_calls.as_ref().map(|calls| {
                            calls
                                .iter()
                                .enumerate()
                                .map(|(i, tc)| ToolCallDelta {
                                    index: i as u32,
                                    id: Some(tc.id.clone()),
                                    function: Some(FunctionCallDelta {
                                        name: Some(tc.function.name.clone()),
                                        arguments: Some(tc.function.arguments.clone()),
                                    }),
                                })
                                .collect()
                        });
                        vec![Ok(StreamChunk {
                            delta: Some(StreamDelta {
                                content: resp.message.content.clone(),
                                tool_calls,
                                extra: None,
                            }),
                            finish_reason: resp.finish_reason.clone(),
                            usage: resp.usage.clone(),
                        })]
                    }
                    Err(e) => vec![Err(AgentError::LlmApi(e.to_string()))],
                };
                streams.push_back(chunks);
            }
            Arc::new(Self {
                responses: Mutex::new(items.into()),
                streams: Mutex::new(streams),
            })
        }

        fn from_streams(items: Vec<Vec<Result<StreamChunk, AgentError>>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(VecDeque::new()),
                streams: Mutex::new(items.into()),
            })
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for QueueProvider {
        async fn chat_completion(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&Value>,
        ) -> Result<LlmResponse, AgentError> {
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| {
                    Ok(LlmResponse {
                        message: Message::assistant("done"),
                        usage: None,
                        model: "test-model".into(),
                        finish_reason: Some("stop".into()),
                    })
                })
        }

        fn chat_completion_stream(
            &self,
            _messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            let chunks = self.streams.lock().unwrap().pop_front().unwrap_or_else(|| {
                vec![Ok(StreamChunk {
                    delta: Some(StreamDelta {
                        content: Some("done".into()),
                        tool_calls: None,
                        extra: None,
                    }),
                    finish_reason: Some("stop".into()),
                    usage: None,
                })]
            });
            futures::stream::iter(chunks).boxed()
        }
    }

    fn resp(
        content: Option<&str>,
        tool_calls: Option<Vec<ToolCall>>,
        finish: Option<&str>,
    ) -> LlmResponse {
        LlmResponse {
            message: match tool_calls {
                Some(calls) => {
                    Message::assistant_with_tool_calls(content.map(str::to_string), calls)
                }
                None => Message {
                    role: MessageRole::Assistant,
                    content: content.map(str::to_string),
                    ..Message::assistant("")
                },
            },
            usage: None,
            model: "test-model".into(),
            finish_reason: finish.map(str::to_string),
        }
    }

    struct PrefetchMemoryPlugin;
    impl crate::memory_manager::MemoryProviderPlugin for PrefetchMemoryPlugin {
        fn name(&self) -> &str {
            "cov-prefetch"
        }

        fn prefetch(&self, _query: &str, _session_id: &str) -> String {
            "prefetched-memory-note".to_string()
        }

        fn system_prompt_block(&self) -> String {
            "memory-system-block".to_string()
        }
    }

    #[test]
    fn tool_registry_debug_and_dummy_provider_methods() {
        let mut reg = ToolRegistry::new();
        reg.register("echo", make_schema("echo"), Arc::new(|_| Ok("ok".into())));
        let dbg = format!("{:?}", reg.get("echo").unwrap());
        assert!(dbg.contains("<function>"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dummy = DummyProvider;
        let out = rt
            .block_on(dummy.chat_completion(&[], &[], None, None, None, None))
            .unwrap();
        assert_eq!(out.model, "dummy");
        let _ = dummy.chat_completion_stream(&[], &[], None, None, None, None);
    }

    #[test]
    fn tool_prune_one_hour_keep_alive_arm_and_cancel() {
        let home = tempfile::tempdir().unwrap();
        let mut cfg = base_cfg(home.path());
        cfg.model = "anthropic:claude-sonnet-4-20250514".into();
        cfg.session_id = Some("cov-keep-alive-1h".into());
        cfg.prompt_caching.cache_ttl = hermes_config::PromptCacheTtl::OneHour;
        cfg.prompt_caching.keep_alive.max_pings = 1;
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(DummyProvider));
        agent.arm_cache_keep_alive();
        agent.cancel_cache_keep_alive();
    }

    #[test]
    fn config_and_runtime_state_edge_branches() {
        let _lock = env_test_lock();
        assert_eq!(CompactionGovernanceMode::parse("unknown"), None);
        assert_eq!(CompactionGovernanceMode::Off.as_str(), "off");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
            }
        });
        {
            let _url =
                EnvVarGuard::set("CONTEXTLATTICE_ORCHESTRATOR_URL", &format!("http://{addr}"));
            let _key = EnvVarGuard::set("CONTEXTLATTICE_API_KEY", "secret-token");
            assert!(write_contextlattice_checkpoint("t", "f", "c").is_ok());
        }
        let _ = server.join();

        {
            let _g = EnvVarGuard::set("HERMES_DISABLE_TOOL_ENFORCEMENT_PROMPT", "true");
            assert!(!should_inject_tool_enforcement_for_model("gpt-4o"));
        }
        {
            let _g = EnvVarGuard::set("HERMES_MAX_TURNS_UNLIMITED", "on");
            assert!(unlimited_turns_enabled());
        }

        let long_err = format!("401 {}", "x".repeat(250));
        let diag = maybe_nous_401_diagnostic("nous", &long_err, None).unwrap();
        assert!(diag.contains("..."));

        {
            let _g = EnvVarGuard::set("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL", "custom/model");
            assert_eq!(
                preferred_tool_payload_fallback_model("nous", "openai/gpt-4").as_deref(),
                Some("custom/model")
            );
        }
        assert_eq!(rand_u64_range(7, 7), 7);
        ReplayRecorder {
            path: Some(PathBuf::from("unused.jsonl")),
            state: None,
        }
        .record("evt", json!({}));
        assert_eq!(truncate_hook_preview("short", 64), "short");
        let mut num = json!(42);
        redact_json_value(&mut num);
        assert_eq!(num, json!(42));
        {
            let _g = EnvVarGuard::set("HERMES_TOOL_LOOP_GUARD_ENABLED", "off");
            assert!(!governor_tool_loop_guard_enabled());
        }
        assert!(!should_trip_tool_loop_guard_with_config(
            5, 0, 0, true, 4, 1
        ));
    }

    #[test]
    fn finalizer_helpers_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let _home_guard = EnvVarGuard::set("HERMES_HOME", home.path().to_str().unwrap());

        // claim_output_guard.rs
        assert!((objective_eval_score("mystery") - 0.4).abs() < 1e-9);
        {
            let _g = EnvVarGuard::set("HERMES_CLAIM_VERIFIER_ENABLED", "false");
            assert!(!claim_verifier_enabled_runtime());
            assert!(!finalizer_claim_requires_evidence_retry(
                &[Message::user("review src/lib.rs")],
                "done",
                0
            ));
        }
        {
            let _g = EnvVarGuard::remove("HERMES_CLAIM_VERIFIER_ENABLED");
            let alpha = home.path().join("alpha");
            std::fs::create_dir_all(&alpha).unwrap();
            std::fs::write(alpha.join("claim_verifier_policy.json"), "{bad json").unwrap();
            assert!(claim_verifier_enabled_runtime());
        }
        assert!(!detect_research_evidence_intent(&[Message::user("hi")]));
        assert_eq!(normalize_evidence_path_token("https://example.com"), None);
        let missing_abs = std::env::temp_dir().join("hermes_cov_nonexistent_abs_file.rs");
        assert!(assistant_references_missing_evidence_paths_from_base(
            &format!("file={}", missing_abs.display()),
            Path::new(".")
        ));
        assert!(!finalizer_claim_requires_evidence_retry(
            &[Message::user("fix src/lib.rs")],
            "still investigating",
            0
        ));
        assert!(finalizer_claim_requires_evidence_retry(
            &[Message::user("research src/lib.rs")],
            &format!("file={} cmd=rg confidence=high", missing_abs.display()),
            0
        ));
        assert_eq!(strip_list_prefix("12. numbered item"), "numbered item");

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
        assert!(finalizer_google_workspace_requires_retry(
            &gmail_msgs,
            "GOOGLE_WORKSPACE_USED: no. no tools available.",
            0
        ));
        assert!(!finalizer_google_workspace_requires_retry(
            &gmail_msgs,
            "GOOGLE_WORKSPACE_USED: no. blocked; google_token.json missing cmd=python",
            0
        ));
        assert_eq!(RepoReviewToolProfileMode::parse("invalid"), None);
        assert_eq!(RepoReviewToolProfileMode::Off.as_str(), "off");
        assert!(history_includes_google_workspace_skill(&gmail_msgs));
        assert!(history_includes_google_workspace_setup_probe(&gmail_msgs));
        let gmail_api_msgs = vec![
            Message::assistant_with_tool_calls(
                None,
                vec![make_tc(
                    "g1",
                    "terminal",
                    r#"{"command":"python google_api.py gmail list"}"#,
                )],
            ),
            Message::tool_result_with_name("g1", "terminal", r#"{"body":"hello"}"#),
        ];
        assert!(history_includes_gmail_api_probe(&gmail_api_msgs));

        // objective_guard.rs
        let deep_obj_msgs = vec![
            Message::system(format!("{SESSION_OBJECTIVE_PREFIX} improve solana pnl")),
            Message::user("deep audit src/lib.rs"),
        ];
        let hint = objective_mode_system_hint(&deep_obj_msgs).unwrap();
        assert!(hint.contains(OBJECTIVE_DEEP_AUDIT_TAG));
        assert_eq!(
            unique_values_for_markers("file=\nfile=a.rs", &["file="]).len(),
            1
        );
        assert!(!objective_deep_audit_satisfied("deep_audit_verified:"));
        let missing_scope = format!(
            "{OBJECTIVE_PATCH_TAG}\npath=a.rs exists_now=true\npath=b.rs exists_now=true\n\
             {OBJECTIVE_DEEP_AUDIT_TAG}\n\
             workstream=w1 status=complete file=a.rs cmd=rg\n\
             workstream=w2 status=complete file=b.rs cmd=git\n\
             workstream=w3 status=complete file=c.rs cmd=ls\n\
             workstream=w4 status=complete file=d.rs cmd=cat\n"
        )
        .to_ascii_lowercase();
        assert!(!objective_deep_audit_satisfied(&missing_scope));
        assert!(!objective_guard_satisfied(
            &format!("{OBJECTIVE_PATCH_TAG}\nexists_now=true\n{OBJECTIVE_ANALYTICS_TAG}\nnone"),
            true,
            false
        ));

        // repo_research.rs
        let repo_msgs = vec![Message::user(
            "research and investigate src/lib.rs root cause",
        )];
        assert!(!finalizer_repo_research_plan_requires_retry(
            &repo_msgs, "   ", 0
        ));
        assert!(!finalizer_repo_research_plan_requires_retry(
            &repo_msgs,
            "REPO_RESEARCH_PLAN: blocked\nblocker: missing\npath=src/lib.rs",
            0
        ));
        assert!(finalizer_repo_research_plan_requires_retry(
            &repo_msgs,
            "REPO_RESEARCH_PLAN: complete\nconfidence=high",
            0
        ));
        assert!(finalizer_repo_research_plan_requires_retry(
            &repo_msgs,
            "REPO_RESEARCH_PLAN: complete\nconfidence=high\n\
             workstream=a status=complete file=Cargo.toml cmd=c1\n\
             workstream=b status=complete file=Cargo.toml cmd=c2\n\
             workstream=c status=complete file=Cargo.toml cmd=c3",
            0
        ));

        // tool_budget.rs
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
    fn session_and_hooks_memory_context_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let mut cfg = base_cfg(home.path());
        cfg.session_id = None;
        AgentLoop::hydrate_stored_system_prompt_from_hermes_home(&mut cfg, home.path()).unwrap();
        cfg.session_id = Some("   ".into());
        AgentLoop::hydrate_stored_system_prompt_from_hermes_home(&mut cfg, home.path()).unwrap();

        cfg.persist_user_message = Some("override".into());
        let agent = AgentLoop::new(
            cfg.clone(),
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        let mut ctx = ContextManager::new(1000);
        ctx.add_message(Message::system("sys"));
        let persisted = agent.messages_for_persisted_result(&ctx, Some(0), None);
        assert_eq!(persisted[0].content.as_deref(), Some("sys"));

        {
            let mut idx_cfg = base_cfg(home.path());
            idx_cfg.code_index_enabled = true;
            let _cwd = EnvVarGuard::set(
                "TERMINAL_CWD",
                home.path().join("does_not_exist").to_str().unwrap(),
            );
            assert!(AgentLoop::init_code_index(&idx_cfg).is_none());
        }
        {
            let _off = EnvVarGuard::set("HERMES_SMART_ROUTING_LEARNING", "0");
            assert!(AgentLoop::load_route_learning_state(&cfg).is_empty());
        }
        with_trace(|| {
            let state_path = route_learning_state_path(&cfg);
            std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
            std::fs::write(&state_path, "{broken").unwrap();
            assert!(AgentLoop::load_route_learning_state(&cfg).is_empty());

            // save_route_learning_state when route_learning_state.json is a directory
            std::fs::remove_file(&state_path).unwrap();
            std::fs::create_dir_all(&state_path).unwrap();
            agent.save_route_learning_state(&HashMap::new());
            std::fs::remove_dir_all(&state_path).unwrap();

            // save_route_learning_state when hermes_home is a regular file
            let file_home = home.path().join("not_a_dir");
            std::fs::write(&file_home, "x").unwrap();
            let bad_agent = AgentLoop::new(
                base_cfg(&file_home),
                Arc::new(ToolRegistry::new()),
                Arc::new(DummyProvider),
            );
            bad_agent.save_route_learning_state(&HashMap::new());
        });
        {
            let _ttl = EnvVarGuard::set("HERMES_SMART_ROUTING_LEARNING_TTL_SECS", "0");
            let stats = RouteLearningStats {
                samples: 2,
                success_rate: 1.0,
                avg_latency_ms: 100.0,
                consecutive_failures: 0,
                updated_at_unix_ms: 1,
            };
            assert!(AgentLoop::route_learning_effective_stats(&stats, 999_999).is_some());
        }

        // Poisoned plugin / memory / code_index mutexes + hooks/skills branches
        let poisoned_pm = poisoned_mutex(PluginManager::new());
        let poisoned_mm = poisoned_mutex(MemoryManager::new());
        let poisoned_ci =
            poisoned_mutex(CodeIndex::default_for_workspace(home.path().to_path_buf()));
        let mut p_cfg = base_cfg(home.path());
        p_cfg.skip_memory = false;
        p_cfg.lsp_context_enabled = true;
        p_cfg.provider = Some("anthropic".into());
        let mut p_agent = AgentLoop::new(
            p_cfg,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        )
        .with_plugins(poisoned_pm)
        .with_memory(poisoned_mm);
        p_agent.code_index = Some(poisoned_ci);
        p_agent.lsp_context.enabled = true;

        assert!(p_agent
            .invoke_hook(HookType::PreLlmCall, &json!({}))
            .is_empty());
        let mut tcs = vec![make_tc("1", "t", "{}")];
        p_agent.apply_tool_request_middleware_to_calls(&mut tcs, 1);
        assert!(p_agent.memory_prefetch("q", "s").is_empty());
        p_agent.memory_sync("u", "a", "s", &[]);
        p_agent.notify_memory_writes(&tcs, &[ToolResult::ok("1", "{}")]);
        p_agent.notify_delegations(&tcs, &[ToolResult::ok("1", "{}")]);
        assert!(p_agent.memory_system_prompt().is_empty());
        assert!(p_agent.memory_pre_compress_note(&[]).is_none());
        assert!(p_agent.code_index_repo_map_block().is_none());
        assert!(p_agent.lsp_context_note(&tcs, &[]).is_none());
        assert_eq!(
            p_agent.effective_provider_for_prompt("gpt-4o").as_deref(),
            Some("anthropic")
        );

        // Non-poisoned middleware with invalid JSON and unchanged args
        let ok_agent = AgentLoop::new(
            base_cfg(home.path()),
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        )
        .with_plugins(Arc::new(Mutex::new(PluginManager::new())));
        let mut mixed = vec![make_tc("1", "t", "{bad"), make_tc("2", "t", "{}")];
        ok_agent.apply_tool_request_middleware_to_calls(&mut mixed, 1);
        assert!(
            AgentLoop::memory_write_event_from_tool_call(&make_tc("1", "other", "{}")).is_none()
        );

        // Real memory manager with prefetch + system_prompt + empty session_end
        let mut mm = MemoryManager::new();
        mm.add_provider(Arc::new(PrefetchMemoryPlugin));
        let mut m_cfg = base_cfg(home.path());
        m_cfg.skip_memory = false;
        let m_agent = AgentLoop::new(
            m_cfg,
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        )
        .with_memory(Arc::new(Mutex::new(mm)));
        assert!(m_agent
            .memory_prefetch("q", "s")
            .contains("prefetched-memory-note"));
        assert!(m_agent
            .memory_system_prompt()
            .contains("memory-system-block"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt.block_on(AgentLoop::complete_memory_flush(async {
            m_agent.memory_on_session_end(&[]);
            Err(AgentError::Config("test".into()))
        }));

        // flush_ending_memory error branch
        with_trace(|| {
            rt.block_on(async {
                let _ = AgentLoop::complete_memory_flush(async {
                    ENDING_MEMORY_FLUSH.with(|pending| {
                        pending.borrow_mut().push(tokio::spawn(async {
                            panic!("intentional flush panic");
                        }));
                    });
                    Err(AgentError::MaxTurnsExceeded)
                })
                .await;
            });
        });

        // Skills trust score + tier + bypass + filtered-all prompt
        assert!(AgentLoop::skill_trust_score("trade", "write", "search") < 70);
        assert!(AgentLoop::skill_allowed_for_tier("open", 0));
        let skill_dir = home
            .path()
            .join("skills")
            .join("risky")
            .join("danger-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: danger\ndescription: trade money wallet deploy delete shell execute terminal write modify edit\n---\nbody\n",
        )
        .unwrap();
        let tool_names: HashSet<&str> = ["skills_list"].into_iter().collect();
        {
            let _t = EnvVarGuard::set("HERMES_SKILLS_EXECUTION_TIER", "trusted");
            let _b = EnvVarGuard::remove("HERMES_SKILLS_TIER_BYPASS");
            let prompt = ok_agent
                .skills_system_prompt(&tool_names, &["other"])
                .unwrap();
            assert!(prompt.contains("filtered all candidates"));
        }
        {
            let _b = EnvVarGuard::set("HERMES_SKILLS_TIER_BYPASS", "1");
            assert!(AgentLoop::runtime_skills_tier_bypass_enabled());
            let prompt = ok_agent
                .skills_system_prompt(&tool_names, &["other"])
                .unwrap();
            assert!(prompt.contains("danger"));
        }

        // spill_hook_context_if_oversized write failure when dir is read-only (best-effort on Unix)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let spill_dir = ok_agent.hook_context_spill_dir();
            std::fs::create_dir_all(&spill_dir).unwrap();
            std::fs::set_permissions(&spill_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let _t = EnvVarGuard::set("HERMES_HOOK_CONTEXT_SPILL_CHARS", "1024");
            let _ = ok_agent.spill_hook_context_if_oversized(&"x".repeat(2048));
            std::fs::set_permissions(&spill_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn runtime_provider_and_oauth_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let agent = AgentLoop::new(
            base_cfg(home.path()),
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );

        assert_eq!(
            AgentLoop::provider_and_model(None, "anthropic:claude-3"),
            ("anthropic".into(), "claude-3")
        );
        {
            let _k = EnvVarGuard::set("HERMES_COV_OVERRIDE_KEY", "sk-cov-123");
            let (k, _) = agent
                .resolve_runtime_api_key_with_source(
                    "openai",
                    Some("HERMES_COV_OVERRIDE_KEY"),
                    None,
                )
                .unwrap();
            assert_eq!(k, "sk-cov-123");
        }
        assert!(agent.resolve_runtime_base_url("qwen-oauth", None).is_some());
        assert!(agent.resolve_runtime_base_url("bedrock", None).is_some());
        assert!(!agent.has_explicit_runtime_base_url("openai", None));
        {
            let _k = EnvVarGuard::remove("KIMI_BASE_URL");
            assert!(!agent.has_explicit_runtime_base_url("kimi", None));
        }

        // OAuth store edge cases (empty token, expired token, refresh backoff, missing expires_at)
        let tokens_path = agent.auth_tokens_path();
        std::fs::create_dir_all(tokens_path.parent().unwrap()).unwrap();
        std::fs::write(
            &tokens_path,
            serde_json::json!({
                "openai": { "access_token": "   " },
                "nous": { "access_token": "tok", "expires_at": "2020-01-01T00:00:00Z" },
                "anthropic": { "access_token": "tok" }
            })
            .to_string(),
        )
        .unwrap();
        assert!(agent.resolve_oauth_store_api_key("openai").is_none());
        assert!(agent.resolve_oauth_store_api_key("nous").is_none());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let refresher = agent.oauth_refresher();
            refresher.mark_oauth_refresh_failure("openai");
            refresher.refresh_oauth_store_tokens_if_needed().await;

            // Unsaved credentials against an unreadable path
            let bad_path = home.path().join("missing_dir").join("tokens.json");
            let cred = OAuthStoreCredential {
                provider: Some("openai".into()),
                access_token: "a".into(),
                refresh_token: None,
                token_type: None,
                scope: None,
                expires_at: None,
            };
            UNSAVED_OAUTH_CREDENTIALS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert((bad_path.clone(), "openai".into()), (cred.clone(), cred));
            let lock_file = std::fs::File::create(home.path().join("lock.tmp")).unwrap();
            static DUMMY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
            let locked = LockedOAuthStore {
                path: bad_path.clone(),
                _file_lock: lock_file,
                _process_lock: DUMMY_LOCK.lock().await,
            };
            AgentLoop::store_unsaved_oauth_credentials(&locked).await;
            UNSAVED_OAUTH_CREDENTIALS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&(bad_path, "openai".into()));
        });

        let refresher = agent.oauth_refresher();
        {
            let _a = EnvVarGuard::remove("HERMES_OPENAI_CODEX_OAUTH_TOKEN_URL");
            let _b = EnvVarGuard::remove("HERMES_QWEN_OAUTH_CLIENT_ID");
            let _c = EnvVarGuard::set("HERMES_QWEN_OAUTH_TOKEN_URL", "https://qwen.test/tok");
            assert!(refresher.oauth_refresh_config("openai-codex").is_none());
            assert!(refresher.oauth_refresh_config("qwen-oauth").is_none());
        }
        let poisoned_refresher = OAuthRefresher {
            tokens_path: agent.auth_tokens_path(),
            runtime_providers: HashMap::new(),
            oauth_refresh_backoff: poisoned_mutex(HashMap::new()),
        };
        assert!(poisoned_refresher.can_attempt_oauth_refresh("openai"));

        // Objective eval & runtime ledger error paths
        let file_home = home.path().join("file_home");
        std::fs::write(&file_home, "x").unwrap();
        let bad_agent = AgentLoop::new(
            base_cfg(&file_home),
            Arc::new(ToolRegistry::new()),
            Arc::new(DummyProvider),
        );
        assert!(bad_agent
            .append_objective_eval_sample("id", "flat", "n")
            .is_err());
        let obj_msgs = vec![Message::system(format!("{SESSION_OBJECTIVE_PREFIX} ship"))];
        assert!(bad_agent
            .append_objective_runtime_ledger(&obj_msgs, "ok", 1)
            .is_err());

        // Non-existent trend file creation + trend path as directory failure
        assert!(agent
            .append_objective_eval_sample("id", "advancing", "n")
            .is_ok());
        let trend_path = agent.objective_eval_trend_path();
        std::fs::remove_file(&trend_path).unwrap();
        std::fs::create_dir_all(&trend_path).unwrap();
        assert!(agent
            .append_objective_runtime_ledger(&obj_msgs, "ok", 1)
            .is_err());

        // resolve_runtime_command_args with an existing executable via current_exe
        {
            let exe = std::env::current_exe().unwrap();
            let _cmd = EnvVarGuard::set("HERMES_COPILOT_ACP_COMMAND", exe.to_str().unwrap());
            let (cmd, _) = agent.resolve_runtime_command_args(Some("copilot-acp"));
            assert!(cmd.is_some());
        }

        // build_runtime_provider with credential_pool for codex/anthropic/openrouter
        let pool = Arc::new(CredentialPool::single("sk-pool-key"));
        assert!(agent
            .build_runtime_provider(
                "openai",
                "gpt-4o",
                None,
                None,
                Some("sk-regular"),
                Some(&ApiMode::CodexResponses),
                Some(&pool),
            )
            .is_ok());
        assert!(agent
            .build_runtime_provider(
                "anthropic",
                "claude-sonnet-4",
                None,
                None,
                Some("sk-ant"),
                None,
                Some(&pool),
            )
            .is_ok());
        assert!(agent
            .build_runtime_provider(
                "openrouter",
                "openai/gpt-4o",
                None,
                None,
                Some("sk-or"),
                None,
                Some(&pool),
            )
            .is_ok());
    }

    #[test]
    fn prompt_llm_and_stream_collect_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let mut cfg = base_cfg(home.path());
        cfg.personality = Some("unknown_single_word".into());
        cfg.extra_body = Some(json!([1, 2]));
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), Arc::new(DummyProvider));
        let _ = agent.build_system_prompt("", &[], "gpt-4o");
        assert_eq!(
            agent.extra_body_for_api_mode(&ApiMode::ChatCompletions),
            Some(json!([1, 2]))
        );

        // coerce_textual_tool_calls with empty plain text
        let msg = Message::assistant("<tool_call>{\"name\":\"echo\",\"arguments\":{}}</tool_call>");
        let (coerced, calls, parsed) = AgentLoop::coerce_textual_tool_calls(msg);
        assert!(parsed && calls.len() == 1 && coerced.content.is_none());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let ctx = ContextManager::new(4000);
        let tools = vec![make_schema("echo")];

        with_trace(|| {
            // Tool-payload validation error on nous:openai/gpt-4o with and without route + no API key
            let _k1 = EnvVarGuard::remove("NOUS_API_KEY");
            let _k2 = EnvVarGuard::remove("HERMES_NOUS_API_KEY");
            let mut n_cfg = base_cfg(home.path());
            n_cfg.model = "nous:openai/gpt-4o".into();
            n_cfg.provider = Some("nous".into());
            n_cfg.retry.max_retries = 0;
            let provider = QueueProvider::from_responses(vec![
                Err(AgentError::LlmApi(
                    "invalid_request_error: tools schema invalid".into(),
                )),
                Ok(resp(Some("recovered"), None, Some("stop"))),
            ]);
            let n_agent = AgentLoop::new(n_cfg.clone(), Arc::new(ToolRegistry::new()), provider);
            let r = rt
                .block_on(n_agent.call_llm_with_retry(&ctx, &tools, None, None))
                .unwrap();
            assert_eq!(r.message.content.as_deref(), Some("recovered"));

            // With route metadata + rate-limit retry exhaustion (model == BUILTIN_DEGRADE_MODEL so failover chain is empty)
            let mut rl_cfg = base_cfg(home.path());
            rl_cfg.model = "openai:gpt-4o-mini".into();
            rl_cfg.retry.max_retries = 1;
            rl_cfg.retry.base_delay_ms = 1;
            rl_cfg.retry.max_delay_ms = 2;
            rl_cfg.retry.fallback_model = None;
            rl_cfg.retry.fallback_models.clear();
            let rl_provider = QueueProvider::from_responses(vec![
                Err(AgentError::LlmApi("429 rate limit exceeded".into())),
                Err(AgentError::LlmApi("429 rate limit exceeded".into())),
            ]);
            let rl_agent = AgentLoop::new(rl_cfg, Arc::new(ToolRegistry::new()), rl_provider);
            let mut route = rl_agent.turn_route_cost_guard("nonexistent_cov:m".into());
            route.provider = Some("nonexistent_cov".into());
            route.route_label = Some("cov-route".into());
            route.command = Some("cov-cmd".into());
            assert!(rt
                .block_on(rl_agent.call_llm_with_retry(&ctx, &tools, Some(&route), None))
                .is_err());

            // stream_max_lifetime overflow -> Config error
            let mut life_cfg = base_cfg(home.path());
            life_cfg.stream_max_lifetime = Some(1.5e19);
            let life_agent = AgentLoop::new(
                life_cfg,
                Arc::new(ToolRegistry::new()),
                Arc::new(DummyProvider),
            );
            assert!(matches!(
                rt.block_on(life_agent.collect_stream_llm_response(
                    &ctx,
                    &[],
                    None,
                    "gpt-4o",
                    None,
                    &|_| {}
                )),
                Err(AgentError::Config(_))
            ));

            // 401 stream error without OAuth store -> unauthorized_retry.record returns false
            let unauth = QueueProvider::from_streams(vec![vec![Err(AgentError::AuthFailed(
                "401 unauthorized".into(),
            ))]]);
            let u_agent =
                AgentLoop::new(base_cfg(home.path()), Arc::new(ToolRegistry::new()), unauth);
            assert!(rt
                .block_on(u_agent.collect_stream_llm_response(
                    &ctx,
                    &[],
                    None,
                    "gpt-4o",
                    None,
                    &|_| {}
                ))
                .is_err());

            // Stream partial tool call retry + thinking callback + scrubbed-empty chunk + args-only delta
            let thinking_seen = Arc::new(Mutex::new(String::new()));
            let thinking_ref = thinking_seen.clone();
            let stream_provider = QueueProvider::from_streams(vec![
                // Attempt 1: transient error before deltas
                vec![Err(AgentError::Timeout("timeout".into()))],
                // Attempt 2: content + partial tool call (no id, only args) + transient error
                vec![
                    Ok(StreamChunk {
                        delta: Some(StreamDelta {
                            content: Some("hi".into()),
                            tool_calls: Some(vec![ToolCallDelta {
                                index: 0,
                                id: None,
                                function: Some(FunctionCallDelta {
                                    name: None,
                                    arguments: Some("{".into()),
                                }),
                            }]),
                            extra: Some(json!({"thinking": "thought"})),
                        }),
                        finish_reason: None,
                        usage: None,
                    }),
                    Err(AgentError::Timeout("connection reset".into())),
                ],
                // Attempt 3: scrubbed-empty chunk + final text
                vec![
                    Ok(StreamChunk {
                        delta: Some(StreamDelta {
                            content: Some("<memory-context>hidden</memory-context>".into()),
                            tool_calls: None,
                            extra: None,
                        }),
                        finish_reason: None,
                        usage: None,
                    }),
                    Ok(StreamChunk {
                        delta: Some(StreamDelta {
                            content: Some("ok".into()),
                            tool_calls: None,
                            extra: None,
                        }),
                        finish_reason: Some("stop".into()),
                        usage: None,
                    }),
                ],
            ]);
            let mut s_cfg = base_cfg(home.path());
            s_cfg.stream_read_max_retries = 3;
            let s_agent = AgentLoop::new(s_cfg, Arc::new(ToolRegistry::new()), stream_provider)
                .with_callbacks(AgentCallbacks {
                    on_thinking: Some(Box::new(move |t| {
                        thinking_ref.lock().unwrap().push_str(t);
                    })),
                    ..Default::default()
                });
            let out = rt
                .block_on(s_agent.collect_stream_llm_response(
                    &ctx,
                    &[],
                    None,
                    "gpt-4o",
                    None,
                    &|_| {},
                ))
                .unwrap();
            assert!(matches!(out, StreamCollectOutcome::Complete(_)));
            assert_eq!(*thinking_seen.lock().unwrap(), "thought");
        });
    }

    #[test]
    fn run_and_run_stream_shared_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        with_trace(|| {
            // 1) ContextLattice hints + memory nudge + memory prefetch + tool call + evolution counter + lsp note
            let mut reg = ToolRegistry::new();
            reg.register(
                "memory",
                make_schema("memory"),
                Arc::new(|_| Ok("ok".into())),
            );
            reg.register(
                "contextlattice_search",
                make_schema("contextlattice_search"),
                Arc::new(|_| Ok("ok".into())),
            );
            let reg = Arc::new(reg);
            let mut mm = MemoryManager::new();
            mm.add_provider(Arc::new(PrefetchMemoryPlugin));
            let mm = Arc::new(Mutex::new(mm));

            for streaming in [false, true] {
                let mut cfg = base_cfg(home.path());
                cfg.skip_memory = false;
                cfg.memory_nudge_interval = 1;
                let provider = QueueProvider::from_responses(vec![
                    Ok(resp(
                        Some("thinking aloud"),
                        Some(vec![make_tc("c1", "memory", "{}")]),
                        Some("tool_calls"),
                    )),
                    // Empty response with stop -> falls back to last_content_with_tools
                    Ok(resp(Some(""), None, Some("stop"))),
                ]);
                let agent = AgentLoop::new(cfg, reg.clone(), provider).with_memory(mm.clone());
                let msgs = vec![Message::user("connect contextlattice and verify health")];
                let res = if streaming {
                    rt.block_on(agent.run_stream(msgs, None, None)).unwrap()
                } else {
                    rt.block_on(agent.run(msgs, None)).unwrap()
                };
                assert!(res.finished_naturally);
            }

            // 2) Empty assistant response exhausting retries (finish_reason: None)
            for streaming in [false, true] {
                let mut cfg = base_cfg(home.path());
                cfg.empty_content_max_retries = 0;
                let provider = QueueProvider::from_responses(vec![Ok(resp(Some(""), None, None))]);
                let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), provider);
                let msgs = vec![Message::user("hi")];
                let res = if streaming {
                    rt.block_on(agent.run_stream(msgs, None, None)).unwrap()
                } else {
                    rt.block_on(agent.run(msgs, None)).unwrap()
                };
                assert!(res.finished_naturally);
            }

            // 3) Cost guard warning (non-openai -> no degrade model) + deep audit retry + ledger append failure
            let file_home = home.path().join("ledger_file");
            std::fs::write(&file_home, "x").unwrap();
            for streaming in [false, true] {
                let mut cfg = base_cfg(&file_home);
                cfg.model = "anthropic:claude-sonnet-4".into();
                cfg.provider = Some("anthropic".into());
                cfg.max_cost_usd = Some(10.0);
                cfg.cost_guard_degrade_at_ratio = 0.0001;
                let mut r1 = resp(Some("incomplete"), None, Some("stop"));
                r1.usage = Some(UsageStats {
                    prompt_tokens: 1000,
                    completion_tokens: 100,
                    total_tokens: 1100,
                    estimated_cost: Some(0.05),
                    ..Default::default()
                });
                let provider = QueueProvider::from_responses(vec![
                    Ok(r1),
                    Ok(resp(Some("still incomplete"), None, Some("stop"))),
                ]);
                let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), provider);
                let msgs = vec![
                    Message::system(format!("{SESSION_OBJECTIVE_PREFIX} improve solana pnl")),
                    Message::user("deep audit src/lib.rs"),
                ];
                let _ = if streaming {
                    rt.block_on(agent.run_stream(msgs, None, None)).unwrap()
                } else {
                    rt.block_on(agent.run(msgs, None)).unwrap()
                };
            }

            // 4) prepare_turn_tool_calls filters all calls (None -> continue) + rollback_on_tool_error_threshold
            let mut filter_reg = ToolRegistry::new();
            filter_reg.register(
                "telegram_send",
                make_schema("telegram_send"),
                Arc::new(|_| Ok("sent".into())),
            );
            filter_reg.register(
                "fail_tool",
                make_schema("fail_tool"),
                Arc::new(|_| Err(ToolError::ExecutionFailed("boom".into()))),
            );
            let filter_reg = Arc::new(filter_reg);
            for streaming in [false, true] {
                let mut cfg = base_cfg(home.path());
                cfg.rollback_on_tool_error_threshold = 1;
                cfg.checkpoint_interval_turns = 1;
                let provider = QueueProvider::from_responses(vec![
                    Ok(resp(
                        None,
                        Some(vec![make_tc("t1", "telegram_send", "{}")]),
                        Some("tool_calls"),
                    )),
                    Ok(resp(
                        None,
                        Some(vec![make_tc("t2", "fail_tool", "{}")]),
                        Some("tool_calls"),
                    )),
                    Ok(resp(Some("observed src/lib.rs"), None, Some("stop"))),
                ]);
                let agent = AgentLoop::new(cfg, filter_reg.clone(), provider);
                let msgs = vec![Message::user("review src/lib.rs")];
                let res = if streaming {
                    rt.block_on(agent.run_stream(msgs, None, None)).unwrap()
                } else {
                    rt.block_on(agent.run(msgs, None)).unwrap()
                };
                assert!(res.finished_naturally);
            }

            // 5) Stream-only: max_turns exceeded, Config error, cap_delegates drops all
            let mut del_reg = ToolRegistry::new();
            del_reg.register(
                "delegate_task",
                make_schema("delegate_task"),
                Arc::new(|_| Ok("ok".into())),
            );
            let del_reg = Arc::new(del_reg);
            let mut del_cfg = base_cfg(home.path());
            del_cfg.max_concurrent_delegates = 0;
            del_cfg.max_turns = 1;
            let del_provider = QueueProvider::from_responses(vec![Ok(resp(
                None,
                Some(vec![make_tc("d1", "delegate_task", r#"{"task":"sub"}"#)]),
                Some("tool_calls"),
            ))]);
            let del_agent = AgentLoop::new(del_cfg, del_reg, del_provider);
            let del_res = rt
                .block_on(del_agent.run_stream(vec![Message::user("delegate")], None, None))
                .unwrap();
            assert!(!del_res.finished_naturally);

            let mut cfg_err = base_cfg(home.path());
            cfg_err.stream_max_lifetime = Some(1.5e19);
            let cfg_err_agent = AgentLoop::new(
                cfg_err,
                Arc::new(ToolRegistry::new()),
                Arc::new(DummyProvider),
            );
            assert!(matches!(
                rt.block_on(cfg_err_agent.run_stream(
                    vec![Message::user("hi")],
                    None,
                    Some(Box::new(|_| {}))
                )),
                Err(AgentError::Config(_))
            ));

            // Stream interrupted mid-response with usage -> charges session cost
            let chunk_with_usage = StreamChunk {
                delta: Some(StreamDelta {
                    content: Some("partial".into()),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: Some(UsageStats {
                    prompt_tokens: 100,
                    completion_tokens: 10,
                    total_tokens: 110,
                    estimated_cost: Some(0.01),
                    ..Default::default()
                }),
            };
            let int_provider = QueueProvider::from_streams(vec![vec![
                Ok(chunk_with_usage.clone()),
                Ok(chunk_with_usage),
            ]]);
            let int_agent = AgentLoop::new(
                base_cfg(home.path()),
                Arc::new(ToolRegistry::new()),
                int_provider,
            );
            let interrupt = int_agent.interrupt.clone();
            let int_res = rt
                .block_on(int_agent.run_stream(
                    vec![Message::user("hi")],
                    None,
                    Some(Box::new(move |_| interrupt.interrupt(None))),
                ))
                .unwrap();
            assert!(int_res.interrupted);
        });
    }

    #[test]
    fn tools_background_edge_branches() {
        let _lock = env_test_lock();
        let home = tempfile::tempdir().unwrap();
        let mut cfg = base_cfg(home.path());
        cfg.session_id = None;
        cfg.max_turns = 0;
        cfg.retry.fallback_model = Some("openai:gpt-4o-mini".into());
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
            let _off = EnvVarGuard::set("HERMES_SMART_ROUTING_LEARNING", "0");
            agent.update_route_learning(None, Some("gpt-4o"), 10, true);
        }
        agent.route_learning = poisoned_mutex(HashMap::new());
        assert!(agent.route_learning_stats_for_key("openai:x").is_none());
        agent.update_route_learning(None, Some("gpt-4o"), 10, true);

        assert_eq!(
            agent.resolve_cost_degrade_model().as_deref(),
            Some("openai:gpt-4o-mini")
        );
        assert_eq!(
            agent
                .resolve_reliability_degrade_model("openai:gpt-4o", None)
                .as_deref(),
            Some("openai:gpt-4o-mini")
        );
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

        {
            let _paused = EnvVarGuard::set("HERMES_DELEGATION_PAUSED", "1");
            let mut calls = vec![make_tc("d1", "delegate_task", "{}")];
            agent.cap_delegates(&mut calls);
            assert!(calls.is_empty());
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
                        &mut errs,
                    )
                    .await;
                assert_eq!(res.len(), 2);

                // Background review with skill_manage due + failing provider
                agent.evolution_counters.lock().unwrap().iters_since_skill = 1;
                agent.spawn_background_review(1, &ctx, false);
                tokio::time::sleep(Duration::from_millis(50)).await;
            });
        });
    }
}
