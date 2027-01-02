// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn memory_sync_keeps_the_words_of_an_acp_image_prompt() {
    let parts = json!([
        {"type": "text", "text": "What does this chart show?"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,aGVsbG8="}},
        {"type": "text", "text": "Answer briefly."}
    ]);
    // As the ACP adapter sends a prompt with an image: its parts as JSON.
    let messages = vec![
        Message::user(format!("__hermes_acp_parts_json__:{parts}")),
        Message::assistant("A rising line."),
    ];
    assert_eq!(
        extract_last_user_assistant(&messages),
        (
            "What does this chart show?\nAnswer briefly.".to_string(),
            "A rising line.".to_string()
        )
    );
    let plain = vec![Message::user("Plain words."), Message::assistant("Reply.")];
    assert_eq!(
        extract_last_user_assistant(&plain),
        ("Plain words.".to_string(), "Reply.".to_string())
    );
}

#[test]
fn test_governor_reduces_budget_under_high_pressure() {
    let mut ctx = ContextManager::default_budget();
    let payload = "x".repeat(((ctx.max_context_chars() as f64) * 0.9) as usize);
    ctx.add_message(Message::user(payload));
    let config = AgentConfig {
        max_tokens: Some(1200),
        ..AgentConfig::default()
    };
    let gov = governor_for_turn(&config, &ctx, 12, None);
    assert!(gov.pressure >= 0.9);
    assert!(gov.max_tokens.unwrap_or(1200) < 1200);
    assert!(gov.tool_concurrency <= 4);
}

#[test]
fn test_governor_reduces_budget_under_latency_degradation() {
    let ctx = ContextManager::default_budget();
    let config = AgentConfig {
        max_tokens: Some(1200),
        ..AgentConfig::default()
    };
    for (latency, token_budget, max_tools) in [(4000.0, 600, 4), (7000.0, 300, 2)] {
        let runtime = GovernorRuntimeState {
            avg_llm_latency_ms: Some(latency),
            avg_tool_error_rate: 0.0,
            consecutive_error_turns: 0,
        };
        let gov = governor_for_turn(&config, &ctx, 6, Some(&runtime));
        assert!(gov.latency_degraded);
        assert!(!gov.error_degraded);
        assert_eq!(gov.max_tokens, Some(token_budget));
        assert!((1..=max_tools).contains(&gov.tool_concurrency));
    }
}

#[test]
fn test_governor_reduces_budget_under_error_degradation() {
    let ctx = ContextManager::default_budget();
    let config = AgentConfig {
        max_tokens: Some(1200),
        ..AgentConfig::default()
    };
    for (error_rate, error_turns, token_budget, max_tools) in [
        (0.25, 0, 600, 4),
        (0.0, 1, 600, 4),
        (0.55, 0, 300, 2),
        (0.0, 3, 300, 2),
    ] {
        let runtime = GovernorRuntimeState {
            avg_llm_latency_ms: Some(1000.0),
            avg_tool_error_rate: error_rate,
            consecutive_error_turns: error_turns,
        };
        let gov = governor_for_turn(&config, &ctx, 10, Some(&runtime));
        assert!(gov.error_degraded);
        assert!(!gov.latency_degraded);
        assert_eq!(gov.max_tokens, Some(token_budget));
        assert!((1..=max_tools).contains(&gov.tool_concurrency));
    }
}

#[test]
fn test_tool_loop_guard_trips_on_consecutive_full_failure_turns() {
    assert!(!should_trip_tool_loop_guard_with_config(
        2, 2, 2, true, 3, 1
    ));
    assert!(should_trip_tool_loop_guard_with_config(3, 2, 2, true, 3, 1));
    assert!(!should_trip_tool_loop_guard_with_config(
        3, 2, 2, false, 3, 1
    ));
}

#[test]
fn test_tool_loop_guard_ignores_partial_success_turns() {
    assert!(!should_trip_tool_loop_guard_with_config(
        4, 3, 2, true, 2, 1
    ));
}

#[test]
fn test_looks_like_tool_error_output_detects_json_error_envelope() {
    assert!(looks_like_tool_error_output(
        r#"{"error":"Invalid tool parameters: Missing 'platform' parameter"}"#
    ));
    assert!(looks_like_tool_error_output(
        r#"{"success":false,"message":"failed"}"#
    ));
    assert!(!looks_like_tool_error_output(
        r#"{"success":true,"result":"ok"}"#
    ));
}

#[test]
fn test_looks_like_tool_error_output_detects_text_error_signatures() {
    assert!(looks_like_tool_error_output("error: invalid request"));
    assert!(looks_like_tool_error_output(
        "Invalid tool parameters: Missing 'platform' parameter"
    ));
    assert!(!looks_like_tool_error_output("all good"));
}

#[test]
fn test_redact_json_value_masks_sensitive_fields() {
    let mut payload = serde_json::json!({
        "api_key": "abc",
        "nested": { "token": "def", "safe": "ok" },
        "list": [{"password":"x"}, {"value":"y"}],
        "text": "Authorization: Bearer sk-secretvalue12345"
    });
    redact_json_value(&mut payload);
    assert_eq!(payload["api_key"], "[redacted]");
    assert_eq!(payload["nested"]["token"], "[redacted]");
    assert_eq!(payload["nested"]["safe"], "ok");
    assert_eq!(payload["list"][0]["password"], "[redacted]");
    assert_eq!(payload["text"], "Authorization: Bearer [redacted]");
}

#[test]
fn test_replay_recorder_adds_hash_chain_metadata() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let replay_path = tmp.path().join("trace.jsonl");
    let recorder = ReplayRecorder {
        path: Some(replay_path.clone()),
        state: Some(Arc::new(Mutex::new(ReplayState {
            seq: 0,
            prev_hash: short_sha256_hex("seed"),
            trace_root: short_sha256_hex("trace-seed"),
        }))),
    };

    recorder.record("turn_start", serde_json::json!({"token":"abc"}));
    recorder.record("tool_call", serde_json::json!({"cmd":"echo ok"}));

    let body = std::fs::read_to_string(&replay_path).expect("replay file");
    let mut lines = body.lines();
    let first: serde_json::Value =
        serde_json::from_str(lines.next().expect("line1")).expect("json line1");
    let second: serde_json::Value =
        serde_json::from_str(lines.next().expect("line2")).expect("json line2");

    assert_eq!(first["seq"], 1);
    assert_eq!(second["seq"], 2);
    assert!(first.get("trace_id").is_some());
    assert!(second.get("trace_id").is_some());
    assert_eq!(first["payload"]["token"], "[redacted]");
    assert_eq!(second["prev_hash"], first["event_hash"]);
    assert_ne!(first["event_hash"], second["event_hash"]);
}

#[tokio::test]
async fn replay_recorder_respects_explicit_home_and_unavailable_log_directory() {
    const CHILD: &str = "REFORMED_TEST_REPLAY_HOME";
    if std::env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let executable = std::env::current_dir()
            .unwrap()
            .join(std::env::args_os().next().unwrap());
        let mut command = tokio::process::Command::new(executable);
        let (_, test_module) = module_path!().split_once("::").unwrap();
        let test_name = format!(
            "{test_module}::replay_recorder_respects_explicit_home_and_unavailable_log_directory"
        );
        command
            .env_clear()
            .env(CHILD, "1")
            .env("HERMES_REPLAY_ENABLED", " Yes ")
            .env("HERMES_HOME", root.path().join("environment"))
            .current_dir(root.path())
            .kill_on_drop(true)
            .args(["--exact", &test_name]);
        for key in ["LLVM_PROFILE_FILE", "SystemRoot"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(15), command.output())
                .await
                .expect("isolated replay test timed out")
                .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed;"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let root = std::env::current_dir().unwrap();
    let config_home = root.join("profile");
    let config = AgentConfig {
        hermes_home: Some(config_home.to_string_lossy().into_owned()),
        ..AgentConfig::default()
    };
    let recorder = ReplayRecorder::for_session(&config, "Draft review #1");
    let path = config_home.join("logs/replay/Draft_review__1.jsonl");
    assert_eq!(recorder.path.as_deref(), Some(path.as_path()));
    recorder.record("turn_start", json!({"purpose": "draft review"}));
    let entry: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(entry["seq"], 1);
    assert_eq!(entry["prev_hash"], short_sha256_hex("session:Draft_review__1:v1"));
    assert_eq!(entry["payload"]["purpose"], "draft review");
    assert!(!root.join("environment").exists());

    let fallback = ReplayRecorder::for_session(&AgentConfig::default(), " ");
    let fallback_path = fallback.path.unwrap();
    assert_eq!(fallback_path.parent(), Some(root.join("environment/logs/replay").as_path()));
    let fallback_name = fallback_path.file_name().unwrap().to_str().unwrap();
    assert!(fallback_name.starts_with("session-") && fallback_name.ends_with(".jsonl"));

    let blocked = root.join("blocked");
    std::fs::write(&blocked, "ordinary file").unwrap();
    let config = AgentConfig {
        hermes_home: Some(blocked.to_string_lossy().into_owned()),
        ..AgentConfig::default()
    };
    let recorder = ReplayRecorder::for_session(&config, "draft");
    assert!(recorder.path.is_none() && recorder.state.is_none());
    recorder.record("turn_start", json!({"purpose": "draft review"}));
    assert_eq!(std::fs::read_to_string(blocked).unwrap(), "ordinary file");
}

#[test]
fn test_detect_contextlattice_connect_intent() {
    let msgs = vec![Message::user(
        "please confirm and connect to contextlattice, then harden it",
    )];
    assert!(detect_contextlattice_connect_intent(&msgs));

    let msgs = vec![Message::user("explain contextlattice architecture only")];
    assert!(!detect_contextlattice_connect_intent(&msgs));
}

#[test]
fn test_contextlattice_connect_system_hint_emitted() {
    let msgs = vec![Message::user("connect to contextlattice and verify health")];
    let hint = contextlattice_connect_system_hint(&msgs).expect("expected hint");
    assert!(hint.contains("contextlattice_search"));
    assert!(hint.contains("HERMES_CONTEXTLATTICE_INSTRUCTIONS_PATH"));
    assert!(hint.contains("Never use terminal command `contextlattice`"));
}

#[test]
fn test_contextlattice_intelligence_system_hint_requires_tools_and_intent() {
    let msgs = vec![Message::user(
        "perform deep repo audit and objective verification on /tmp/repo",
    )];
    let tools = vec![
        ToolSchema::new("contextlattice_search", "search", JsonSchema::new("object")),
        ToolSchema::new(
            "contextlattice_context_pack",
            "pack",
            JsonSchema::new("object"),
        ),
    ];
    let hint = contextlattice_intelligence_system_hint(&msgs, &tools).expect("expected hint");
    assert!(hint.contains("ContextLattice-first intelligence policy active"));
    assert!(hint.contains("scoped retrieval"));
    assert!(hint.contains("Copy numeric facts verbatim"));
}

#[test]
fn test_contextlattice_intelligence_system_hint_skips_without_tools() {
    let msgs = vec![Message::user(
        "perform deep repo audit and objective verification on /tmp/repo",
    )];
    let tools = vec![ToolSchema::new(
        "terminal",
        "terminal",
        JsonSchema::new("object"),
    )];
    assert!(contextlattice_intelligence_system_hint(&msgs, &tools).is_none());
}

#[test]
fn test_contextlattice_shell_invocation_detector() {
    assert!(is_contextlattice_shell_invocation(
        r#"{"command":"contextlattice"}"#
    ));
    assert!(is_contextlattice_shell_invocation(
        r#"{"command":"contextlattice status"}"#
    ));
    assert!(!is_contextlattice_shell_invocation(
        r#"{"command":"which contextlattice"}"#
    ));
    assert!(!is_contextlattice_shell_invocation(r#"{"command":"ls"}"#));
}

#[test]
fn test_repo_review_tool_profile_keeps_todo_filters_messaging() {
    let _guard = env_test_lock();
    let _env = EnvVarGuard::set("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "balanced");
    let msgs = vec![Message::user("review repo at /tmp/app and diagnose issue")];
    let mut calls = vec![
        ToolCall {
            id: "a".to_string(),
            function: hermes_core::FunctionCall {
                name: "todo".to_string(),
                arguments: "{}".to_string(),
            },
            extra_content: None,
        },
        ToolCall {
            id: "b".to_string(),
            function: hermes_core::FunctionCall {
                name: "telegram_send".to_string(),
                arguments: r#"{"text":"status"}"#.to_string(),
            },
            extra_content: None,
        },
    ];
    let note = apply_repo_review_tool_profile_narrowing(&mut calls, &msgs);
    assert!(note.is_some());
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "todo");
}

#[test]
fn turn_tool_preparation_keeps_only_calls_the_history_can_use() {
    let _guard = env_test_lock();
    let _profile = EnvVarGuard::set("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "balanced");
    let _budget = EnvVarGuard::set("HERMES_REPO_REVIEW_DISCOVERY_BUDGET_MODE", "enforce");
    let _threshold = EnvVarGuard::set("HERMES_REPO_REVIEW_LOW_SIGNAL_STREAK_THRESHOLD", "2");
    let _keep = EnvVarGuard::set("HERMES_REPO_REVIEW_KEEP_LIMIT_LOW_SIGNAL", "1");
    let agent = AgentLoop::new(
        AgentConfig::default(),
        Arc::new(ToolRegistry::new()),
        Arc::new(FinalizerReplyProvider {
            calls: Default::default(),
            first_reply: None,
            reply: String::new(),
            retry_contract: None,
        }),
    );
    let call = |id: &str, name: &str, arguments: serde_json::Value| ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: arguments.to_string(),
        },
        extra_content: None,
    };
    let mut budget = RepoReviewBudgetState {
        low_signal_streak: 2,
        ..Default::default()
    };
    let mut review = ContextManager::new(100_000);
    review.add_message(Message::user("Review repo at /tmp/app and diagnose issue"));
    let unrelated = call("filter", "telegram_send", json!({"text": "status"}));
    let calls = [
        call("keep", "read_file", json!({"path": "src/lib.rs"})),
        call("trim", "read_file", json!({"path": "src/main.rs"})),
        unrelated.clone(),
    ];
    let assistant_idx = review.get_messages().len();
    review.add_message(Message::assistant_with_tool_calls(None, calls.to_vec()));
    let prepared = agent
        .prepare_turn_tool_calls(&calls, &mut review, assistant_idx, &mut budget)
        .unwrap();
    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0].id, "keep");
    let stored = review.get_messages()[assistant_idx]
        .tool_calls
        .as_ref()
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, "keep");
    assert!(review.get_messages().iter().any(|message| {
        message
            .content
            .as_deref()
            .is_some_and(|text| text.contains("Discovery budget policy engaged"))
    }));

    let unrelated = [unrelated];
    let assistant_idx = review.get_messages().len();
    review.add_message(Message::assistant_with_tool_calls(None, unrelated.to_vec()));
    assert!(agent
        .prepare_turn_tool_calls(&unrelated, &mut review, assistant_idx, &mut budget)
        .is_none());
    assert!(review.get_messages()[assistant_idx..]
        .iter()
        .all(|message| message.tool_calls.is_none()));
    let retry = review.get_messages().last().unwrap();
    assert_eq!(retry.role, MessageRole::System);
    assert!(retry
        .content
        .as_deref()
        .is_some_and(|text| text.contains("policy filtered this turn")));

    let mut mail = ContextManager::new(100_000);
    mail.add_message(Message::user("Summarise recent Gmail messages."));
    mail.add_message(Message::tool_result_with_name(
        "probe",
        "terminal",
        "NOT_AUTHENTICATED: No token",
    ));
    let mutation = [call("blocked", "write_file", json!({"path": "fixture.json"}))];
    let assistant_idx = mail.get_messages().len();
    mail.add_message(Message::assistant_with_tool_calls(None, mutation.to_vec()));
    assert!(agent
        .prepare_turn_tool_calls(&mutation, &mut mail, assistant_idx, &mut budget)
        .is_none());
    let redirect = &mail.get_messages()[assistant_idx..];
    assert_eq!(redirect.len(), 2);
    assert!(redirect.iter().all(|message| message.tool_calls.is_none()));
    assert_eq!(redirect[0].role, MessageRole::System);
    assert!(redirect[0]
        .content
        .as_deref()
        .is_some_and(|text| text.contains("Google Workspace auth blocker already observed")));
    assert_eq!(redirect[1].role, MessageRole::User);
    assert!(redirect[1]
        .content
        .as_deref()
        .is_some_and(|text| text.contains("Final-answer the exact Google Workspace auth blocker")));
}

#[test]
fn test_repo_review_focus_keeps_review_tools_and_skips_unrelated_calls() {
    let _guard = env_test_lock();
    let _mode = EnvVarGuard::set("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "focus");
    let messages = [Message::user("review repo at /tmp/app and diagnose issue")];
    let mut calls = ["read_file", "apply_patch", "todo", "weather", "render_chart"]
        .into_iter()
        .map(|name| ToolCall {
            id: name.to_string(),
            function: hermes_core::FunctionCall {
                name: name.to_string(),
                arguments: "{}".to_string(),
            },
            extra_content: None,
        })
        .collect::<Vec<_>>();

    let note = apply_repo_review_tool_profile_narrowing(&mut calls, &messages).unwrap();
    let retained = calls
        .iter()
        .map(|call| call.function.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(retained, ["read_file", "apply_patch", "todo"]);
    assert!(note.contains("non-repo=1, focus=1"), "{note}");
    assert!(apply_repo_review_tool_profile_narrowing(&mut calls, &messages).is_none());
}

#[test]
fn test_repo_review_tool_profile_escape_hatch_disables_filtering() {
    let _guard = env_test_lock();
    let _env = EnvVarGuard::set("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "focus");
    let msgs = vec![Message::user(
        "review repo at /tmp/app and diagnose issue; allow all tools",
    )];
    let mut calls = vec![ToolCall {
        id: "b".to_string(),
        function: hermes_core::FunctionCall {
            name: "telegram_send".to_string(),
            arguments: r#"{"text":"status"}"#.to_string(),
        },
        extra_content: None,
    }];
    let note = apply_repo_review_tool_profile_narrowing(&mut calls, &msgs);
    assert!(note.is_some());
    assert_eq!(calls.len(), 1, "escape hatch should bypass filtering");
}

#[test]
fn test_repo_review_tool_profile_off_mode_disables_filtering() {
    let _guard = env_test_lock();
    let _env = EnvVarGuard::set("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "off");
    let msgs = vec![Message::user("review repo at /tmp/app and diagnose issue")];
    let mut calls = vec![ToolCall {
        id: "b".to_string(),
        function: hermes_core::FunctionCall {
            name: "telegram_send".to_string(),
            arguments: r#"{"text":"status"}"#.to_string(),
        },
        extra_content: None,
    }];
    let note = apply_repo_review_tool_profile_narrowing(&mut calls, &msgs);
    assert!(note.is_none());
    assert_eq!(calls.len(), 1, "off mode should keep all calls");
}

#[test]
fn test_repo_review_discovery_policy_trims_repeated_loops() {
    let _guard = env_test_lock();
    let _env = EnvVarGuard::set("HERMES_REPO_REVIEW_DISCOVERY_BUDGET_MODE", "enforce");
    let msgs = vec![Message::user(
        "inspect repo /tmp/app and review codebase deeply",
    )];
    let mut state = RepoReviewBudgetState::default();
    let make_calls = || {
        vec![
            ToolCall {
                id: "1".to_string(),
                function: hermes_core::FunctionCall {
                    name: "terminal".to_string(),
                    arguments: r#"{"command":"rg -n TODO src"}"#.to_string(),
                },
                extra_content: None,
            },
            ToolCall {
                id: "2".to_string(),
                function: hermes_core::FunctionCall {
                    name: "terminal".to_string(),
                    arguments: r#"{"command":"rg -n TODO src"}"#.to_string(),
                },
                extra_content: None,
            },
            ToolCall {
                id: "3".to_string(),
                function: hermes_core::FunctionCall {
                    name: "terminal".to_string(),
                    arguments: r#"{"command":"rg -n TODO src"}"#.to_string(),
                },
                extra_content: None,
            },
        ]
    };
    let mut first = make_calls();
    assert!(apply_repo_review_discovery_budget_policy(&mut first, &msgs, &mut state).is_none());
    let mut second = make_calls();
    assert!(
        apply_repo_review_discovery_budget_policy(&mut second, &msgs, &mut state).is_none()
    );
    let mut third = make_calls();
    let note = apply_repo_review_discovery_budget_policy(&mut third, &msgs, &mut state);
    assert!(note.is_some());
    assert!(third.len() < 3);
}

#[test]
fn test_repo_review_discovery_policy_advisory_keeps_calls() {
    let _guard = env_test_lock();
    let _env = EnvVarGuard::set("HERMES_REPO_REVIEW_DISCOVERY_BUDGET_MODE", "advisory");
    let msgs = vec![Message::user(
        "inspect repo /tmp/app and review codebase deeply",
    )];
    let mut state = RepoReviewBudgetState::default();
    let mut first = vec![
        ToolCall {
            id: "1".to_string(),
            function: hermes_core::FunctionCall {
                name: "terminal".to_string(),
                arguments: r#"{"command":"rg -n TODO src"}"#.to_string(),
            },
            extra_content: None,
        },
        ToolCall {
            id: "2".to_string(),
            function: hermes_core::FunctionCall {
                name: "terminal".to_string(),
                arguments: r#"{"command":"rg -n TODO src"}"#.to_string(),
            },
            extra_content: None,
        },
        ToolCall {
            id: "3".to_string(),
            function: hermes_core::FunctionCall {
                name: "terminal".to_string(),
                arguments: r#"{"command":"rg -n TODO src"}"#.to_string(),
            },
            extra_content: None,
        },
    ];
    assert!(apply_repo_review_discovery_budget_policy(&mut first, &msgs, &mut state).is_none());
    let mut second = first.clone();
    let _ = apply_repo_review_discovery_budget_policy(&mut second, &msgs, &mut state);
    let mut third = first.clone();
    let note = apply_repo_review_discovery_budget_policy(&mut third, &msgs, &mut state);
    assert!(note.is_some());
    assert_eq!(third.len(), 3, "advisory mode must not trim tool calls");
}

#[test]
fn test_tool_result_signal_score_rewards_workstream_evidence() {
    let score = tool_result_signal_score(
        "workstream=agent status=complete file=Cargo.toml path=crates/hermes-agent/src/agent_loop.rs cmd=rg -n finalizer crates command=cargo test",
        false,
    );
    assert!(score > 0.75, "score={score}");
}

#[test]
fn test_tool_result_signal_score_discounts_missing_and_failed_evidence() {
    let report = format!(
        "file=Cargo.toml path=crates source_quality=high\n{}",
        "detail ".repeat(24)
    );
    let score = tool_result_signal_score(&report, false);
    let missing = tool_result_signal_score(&format!("{report}\nNo such file"), false);
    assert!(score > 0.6, "score={score}");
    assert!(missing < score, "missing={missing}, score={score}");
    assert_eq!(tool_result_signal_score(&report, true), 0.0);
}

#[test]
fn test_repo_review_budget_resets_the_streak_after_useful_results() {
    let _guard = env_test_lock();
    let _minimum = EnvVarGuard::set("HERMES_REPO_REVIEW_MIN_SIGNAL_SCORE", "0.5");
    let messages = [Message::user("inspect repo /tmp/app and review codebase deeply")];
    let mut state = RepoReviewBudgetState::default();

    update_repo_review_budget_state_from_results(&mut state, &messages, &[]);
    assert_eq!(state.low_signal_streak, 1);
    assert_eq!(state.last_signal_score, 0.0);

    let results = [hermes_core::ToolResult::ok(
        "read",
        "file=Cargo.toml path=crates cmd=cargo test",
    )];
    update_repo_review_budget_state_from_results(&mut state, &messages, &results);
    assert_eq!(state.low_signal_streak, 0);
    assert!(state.last_signal_score >= 0.5);
}

#[test]
fn test_google_workspace_auth_blocker_guard_blocks_setup_mutation() {
    let mut msgs = vec![Message::user(
        "Use Gmail to summarize important emails from sheawinkler@gmail.com.",
    )];
    msgs.push(Message::tool_result_with_name(
        "call_setup",
        "terminal",
        r#"{"result":"NOT_AUTHENTICATED: No token at /Users/me/.reformed-agent/google_token.json"}"#,
    ));
    let calls = vec![hermes_core::ToolCall {
        id: "write_fake".to_string(),
        function: hermes_core::FunctionCall {
            name: "write_file".to_string(),
            arguments: r#"{"path":"/tmp/simulated_clients.json","content":"{}"}"#.to_string(),
        },
        extra_content: None,
    }];

    assert!(google_workspace_auth_blocker_mutation_guard(&msgs, &calls).is_some());
    let auth_url_calls = vec![hermes_core::ToolCall {
        id: "auth_url".to_string(),
        function: hermes_core::FunctionCall {
            name: "terminal".to_string(),
            arguments: r#"{"command":"env HERMES_HOME=/Users/me/.reformed-agent python3 /Users/me/.reformed-agent/skills/productivity/google-workspace/scripts/setup.py --auth-url --services email"}"#.to_string(),
        },
        extra_content: None,
    }];
    assert!(google_workspace_auth_blocker_mutation_guard(&msgs, &auth_url_calls).is_some());
}

#[test]
fn test_terminal_command_system_hint_warns_against_shell_wrappers() {
    let tools = vec![ToolSchema::new(
        "terminal",
        "Execute command",
        JsonSchema::new("object"),
    )];
    let hint = terminal_command_system_hint(&tools).expect("terminal hint");
    assert!(hint.contains("bash -lc"));
    assert!(hint.contains("direct commands"));
}

#[test]
fn test_finalizer_action_execution_retry_detects_intent_narration() {
    let msgs = vec![Message::user(
        "proceed with deep repo review for /tmp/app and implement patches",
    )];
    assert!(finalizer_action_execution_requires_retry(
        &msgs,
        "I will proceed now and report back shortly.",
        0
    ));
    assert!(!finalizer_action_execution_requires_retry(
        &msgs,
        "I will proceed now and report back shortly.",
        2
    ));
}

#[test]
fn test_finalizer_action_execution_retry_skips_when_evidence_present() {
    let msgs = vec![Message::user(
        "proceed with deep repo review for /tmp/app and implement patches",
    )];
    assert!(!finalizer_action_execution_requires_retry(
        &msgs,
        "cmd=rg -n TODO src\nfile=/tmp/app/src/main.rs\nobjective_state=advancing",
        0
    ));
}

#[test]
fn test_coerce_textual_tool_calls_extracts_and_cleans_message() {
    let msg = Message::assistant(
        "Proceeding with discovery now.\n<tool_call name=\"skill_view\">\n<argument name=\"skill\">contextlattice-master-router</argument>\n</tool_call>",
    );
    let (coerced, calls, parsed_textual) = AgentLoop::coerce_textual_tool_calls(msg);
    assert!(parsed_textual);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "skill_view");
    assert_eq!(
        coerced.content.as_deref(),
        Some("Proceeding with discovery now.")
    );
}

#[test]
fn test_coerce_textual_tool_calls_keeps_declared_calls() {
    let msg = Message::assistant_with_tool_calls(
        Some("Running tool.".to_string()),
        vec![ToolCall {
            id: "id1".to_string(),
            function: hermes_core::FunctionCall {
                name: "terminal".to_string(),
                arguments: r#"{"command":"pwd"}"#.to_string(),
            },
            extra_content: None,
        }],
    );
    let (coerced, calls, parsed_textual) = AgentLoop::coerce_textual_tool_calls(msg);
    assert!(!parsed_textual);
    assert_eq!(calls.len(), 1);
    assert_eq!(coerced.tool_calls.as_ref().map(|v| v.len()), Some(1));
    assert_eq!(coerced.content.as_deref(), Some("Running tool."));
}

#[test]
fn test_extract_objective_state_marker_prefers_explicit_marker() {
    let text = "ANALYTICS_VERIFIED:\n- objective_state=advancing metric=+0.12 SOL";
    assert_eq!(extract_objective_state_marker(text), "advancing");
    let colon_text = "ANALYTICS_VERIFIED:\n- objective_state: regressing metric=-0.30 SOL";
    assert_eq!(extract_objective_state_marker(colon_text), "regressing");
}

#[test]
fn test_extract_marker_values_collects_unique_paths_and_cmds() {
    let text = "PATCH_VERIFIED:\n- path=/tmp/a.rs exists_now=true\n- path=/tmp/a.rs exists_now=true\n- path=/tmp/b.rs exists_now=true\nDEEP_AUDIT_VERIFIED:\n- cmd=rg -n objective src\n- cmd=cargo test -p hermes-agent objective_guard";
    let files = extract_marker_values(text, "path=", 8);
    let cmds = extract_marker_values(text, "cmd=", 8);
    assert_eq!(
        files,
        vec!["/tmp/a.rs".to_string(), "/tmp/b.rs".to_string()]
    );
    assert_eq!(cmds, vec!["rg".to_string(), "cargo".to_string()]);
}

struct FinalizerReplyProvider {
    calls: Arc<std::sync::atomic::AtomicU32>,
    first_reply: Option<&'static str>,
    reply: String,
    retry_contract: Option<&'static str>,
}

impl FinalizerReplyProvider {
    fn next_reply(&self, messages: &[Message]) -> &str {
        let attempt = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let (1, Some(contract)) = (attempt, self.retry_contract) {
            assert!(
                messages.iter().any(|message| {
                    message.role == MessageRole::System
                        && message
                            .content
                            .as_deref()
                            .is_some_and(|text| text.contains(contract))
                }),
                "provider retry is missing the system contract {contract:?}"
            );
        }
        if let (0, Some(reply)) = (attempt, self.first_reply) {
            reply
        } else {
            &self.reply
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for FinalizerReplyProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Ok(hermes_core::LlmResponse {
            message: Message::assistant(self.next_reply(messages)),
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let chunk = StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: Some(self.next_reply(messages).to_owned()),
                tool_calls: None,
                extra: None,
            }),
            finish_reason: Some("stop".into()),
            usage: None,
        };
        futures::stream::iter(vec![Ok(chunk)]).boxed()
    }
}

struct PlainEditProvider {
    calls: Arc<std::sync::atomic::AtomicU32>,
    steps: u32,
}

impl PlainEditProvider {
    fn next_attempt(&self) -> u32 {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    }

    fn tool_call() -> ToolCall {
        ToolCall {
            id: "fixture-edit".into(),
            function: hermes_core::FunctionCall {
                name: "write_file".into(),
                arguments: json!({
                    "path": "src/lib.rs",
                    "content": "for index in 0..items.len() {}\n"
                })
                .to_string(),
            },
            extra_content: None,
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for PlainEditProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let attempt = self.next_attempt();
        let (message, finish_reason) = if attempt < self.steps {
            (
                Message::assistant_with_tool_calls(None, vec![Self::tool_call()]),
                "tool_calls",
            )
        } else {
            (
                Message::assistant("Fixed the off-by-one error in the loop bound."),
                "stop",
            )
        };
        Ok(hermes_core::LlmResponse {
            message,
            usage: None,
            model: "dummy".into(),
            finish_reason: Some(finish_reason.into()),
        })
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
        let attempt = self.next_attempt();
        if attempt < self.steps {
            let call = Self::tool_call();
            let chunks = vec![
                Ok(StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: None,
                        tool_calls: Some(vec![hermes_core::ToolCallDelta {
                            index: 0,
                            id: Some(call.id),
                            function: Some(hermes_core::FunctionCallDelta {
                                name: Some(call.function.name),
                                arguments: None,
                            }),
                        }]),
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                }),
                Ok(StreamChunk {
                    delta: Some(hermes_core::StreamDelta {
                        content: None,
                        tool_calls: Some(vec![hermes_core::ToolCallDelta {
                            index: 0,
                            id: None,
                            function: Some(hermes_core::FunctionCallDelta {
                                name: None,
                                arguments: Some(call.function.arguments),
                            }),
                        }]),
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                }),
                Ok(StreamChunk {
                    delta: None,
                    finish_reason: Some("tool_calls".into()),
                    usage: None,
                }),
            ];
            return futures::stream::iter(chunks).boxed();
        }
        let chunk = StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: Some("Fixed the off-by-one error in the loop bound.".into()),
                tool_calls: None,
                extra: None,
            }),
            finish_reason: Some("stop".into()),
            usage: None,
        };
        futures::stream::iter(vec![Ok(chunk)]).boxed()
    }
}

async fn run_edit_task(steps: u32, stream: bool) -> (Arc<PlainEditProvider>, AgentResult) {
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let provider = Arc::new(PlainEditProvider { calls, steps });
    let mut config = AgentConfig {
        skip_context_files: true,
        skip_memory: true,
        code_index_enabled: false,
        budget_pressure_enabled: false,
        max_turns: 10,
        ..AgentConfig::default()
    };
    let _home = isolate_route_learning_home(&mut config);
    let mut registry = ToolRegistry::new();
    registry.register(
        "write_file",
        ToolSchema::new("write_file", "Write a file", JsonSchema::new("object")),
        Arc::new(|_| Ok("edited".to_string())),
    );
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    let messages = vec![Message::user("Fix the off-by-one error in src/lib.rs.")];
    let tools = Some(vec![ToolSchema::new(
        "write_file",
        "Write a file",
        JsonSchema::new("object"),
    )]);
    let result = if stream {
        agent
            .run_stream(messages, tools, Some(Box::new(|_| {})))
            .await
    } else {
        agent.run(messages, tools).await
    }
    .expect("agent run should finish");
    (provider, result)
}

#[tokio::test]
async fn plain_final_answer_is_accepted_once() {
    use std::sync::atomic::Ordering;

    for stream in [false, true] {
        let (provider, result) = run_edit_task(1, stream).await;
        assert!(result.finished_naturally, "stream={stream}");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2, "stream={stream}");
        assert_eq!(
            result
                .messages
                .last()
                .and_then(|message| message.content.as_deref()),
            Some("Fixed the off-by-one error in the loop bound."),
            "stream={stream}"
        );
    }
}

#[tokio::test]
async fn small_model_finishes_five_step_task() {
    use std::sync::atomic::Ordering;

    for stream in [false, true] {
        let (provider, result) = run_edit_task(5, stream).await;
        assert!(result.finished_naturally, "stream={stream}");
        assert_eq!(provider.calls.load(Ordering::SeqCst), 6, "stream={stream}");
        assert_eq!(
            result
                .messages
                .last()
                .and_then(|message| message.content.as_deref()),
            Some("Fixed the off-by-one error in the loop bound."),
            "stream={stream}"
        );
    }
}

/// A promise to act with no action is still re-asked, in both loops.
#[tokio::test]
async fn both_run_modes_reissue_final_answers_with_the_required_contract() {
    let (prompt, first_reply, contract, reply) = (
        "Verify the fixture session is ready.",
        "I will check the fixture session shortly.",
        "Execution contract",
        "BLOCKED: read_fixture is unavailable. Next probe: check the fixture registry.",
    );
    for stream in [false, true] {
        let mut config = AgentConfig {
            skip_context_files: true,
            skip_memory: true,
            ..AgentConfig::default()
        };
        let _home = isolate_route_learning_home(&mut config);
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let agent = AgentLoop::new(
            config,
            Arc::new(ToolRegistry::new()),
            Arc::new(FinalizerReplyProvider {
                calls: calls.clone(),
                first_reply: Some(first_reply),
                reply: reply.to_owned(),
                retry_contract: Some(contract),
            }),
        );
        let schema = ToolSchema::new(
            "read_fixture",
            "Read fixture notes",
            JsonSchema::new("object"),
        );
        let messages = vec![Message::user(prompt)];
        let tools = Some(vec![schema]);
        let result = if stream {
            agent.run_stream(messages, tools, Some(Box::new(|_| {}))).await
        } else {
            agent.run(messages, tools).await
        }
        .unwrap_or_else(|err| panic!("finalizer failed for {prompt:?} (stream={stream}): {err}"));
        assert!(result.finished_naturally, "{prompt:?} (stream={stream})");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "{prompt:?} (stream={stream})"
        );
        assert!(
            result.messages.iter().any(|message| {
                message.role == MessageRole::System
                    && message
                        .content
                        .as_deref()
                        .is_some_and(|text| text.contains(contract))
            }),
            "missing retry contract for {prompt:?} (stream={stream})"
        );
        assert_eq!(
            result
                .messages
                .last()
                .and_then(|message| message.content.as_deref()),
            Some(reply),
            "{prompt:?} (stream={stream})"
        );
    }
}

#[tokio::test]
async fn objective_turns_record_decisions_and_bound_the_evaluation_history() {
    use serde_json::json;

    let home = tempfile::tempdir().unwrap();
    let alpha = home.path().join("alpha");
    std::fs::create_dir(&alpha).unwrap();
    let trend = alpha.join("objective_eval_trend.json");
    let ledger = alpha.join("objective_runtime_ledger.jsonl");
    std::fs::write(&trend, r#"{"samples":false}"#).unwrap();
    let objective_id = "obj-c39e3c1ce183";
    let config = AgentConfig {
        hermes_home: Some(home.path().display().to_string()),
        stored_system_prompt: Some(format!("{SESSION_OBJECTIVE_PREFIX}Review fixture progress")),
        skip_context_files: true,
        skip_memory: true,
        ..AgentConfig::default()
    };
    let cases = [
        (false, "advancing", "promote", 1.0),
        (true, "regressing", "investigate", 0.0),
        (false, "unproven", "collect-more-evidence", 0.25),
        (true, "flat", "monitor", 0.5),
    ];
    let mut expected_entries = Vec::new();
    let mut expected_samples = Vec::new();
    for (stream, state, decision, score) in cases {
        let reply = format!("objective_state={state}\npath=fixture.md\ncmd=fixture-check");
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let agent = AgentLoop::new(
            config.clone(),
            Arc::new(ToolRegistry::new()),
            Arc::new(FinalizerReplyProvider {
                calls: calls.clone(),
                first_reply: None,
                reply,
                retry_contract: None,
            }),
        );
        let messages = vec![Message::user("What does the fixture show?")];
        let result = if stream {
            agent
                .run_stream(messages, Some(Vec::new()), Some(Box::new(|_| {})))
                .await
        } else {
            agent.run(messages, Some(Vec::new())).await
        }
        .unwrap();
        assert!(result.finished_naturally);
        let turns = 1;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), turns);
        assert_eq!(result.total_turns, turns);

        expected_entries.push((state, decision, turns));
        let text = std::fs::read_to_string(&ledger).unwrap();
        let records: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), expected_entries.len());
        for (record, (state, decision, turns)) in records.iter().zip(&expected_entries) {
            assert_eq!(record["objective_id"], objective_id);
            assert_eq!(record["objective_state"], *state);
            assert_eq!(record["decision"], *decision);
            assert_eq!(record["turns"], *turns);
            assert_eq!(record["evidence_files"], json!(["fixture.md"]));
            assert_eq!(record["evidence_commands"], json!(["fixture-check"]));
        }

        let mut data: Value = serde_json::from_slice(&std::fs::read(&trend).unwrap()).unwrap();
        let samples = data["samples"].as_array().unwrap();
        let sample = samples.last().unwrap();
        assert_eq!(sample["objective_id"], objective_id);
        assert_eq!(sample["objective_state"], state);
        assert_eq!(sample["score"], score);
        assert_eq!(sample["note"], format!("decision={decision} turns={turns}"));
        expected_samples.push(sample.clone());
        if expected_samples.len() > 512 {
            expected_samples.remove(0);
        }
        assert_eq!(*samples, expected_samples);
        if state == "advancing" {
            expected_samples.splice(0..0, (0..511).map(|index| json!({"objective_id": index})));
            data["samples"] = json!(expected_samples);
            std::fs::write(&trend, data.to_string()).unwrap();
        }
    }
}
