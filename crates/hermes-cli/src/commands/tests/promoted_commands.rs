// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

    #[tokio::test]
    async fn cli_reload_skills_reports_snapshot_and_queues_note() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let skill_dir = tmp.path().join("skills").join("release-captain");
        std::fs::create_dir_all(&skill_dir).expect("create skill dir");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: Release Captain\ndescription: Release workflow\n---\n# Release Captain\n1. Inspect changed files\n",
        )
        .expect("write skill");
        let mut app = build_test_app_with_stream(tmp.path()).await;

        handle_slash_command(&mut app, "/reload", &["skills"])
            .await
            .expect("reload skills");

        let out = latest_ui_assistant_text(&app);
        assert!(out.contains("Reloaded installed skill commands"));
        assert!(out.contains("/release-captain"));
        assert!(out.contains("no prompt cache was invalidated"));
        assert_eq!(app.pending_system_note_count(), 1);
    }

    #[tokio::test]
    async fn retired_reload_names_print_one_line_hint_and_run_nothing() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        for (cmd, notice) in [
            ("/reload-mcp", "`/reload-mcp` is now `/reload mcp`."),
            ("/reload_mcp", "`/reload-mcp` is now `/reload mcp`."),
            ("/mcp-reload", "`/mcp-reload` is now `/reload mcp`."),
            ("/mcp_reload", "`/mcp-reload` is now `/reload mcp`."),
            ("/reload-skills", "`/reload-skills` is now `/reload skills`."),
            ("/reload_skills", "`/reload-skills` is now `/reload skills`."),
        ] {
            insert_quick_command(
                &mut app,
                "rs",
                hermes_config::QuickCommandConfig {
                    kind: "alias".to_string(),
                    target: Some(cmd.to_string()),
                    ..Default::default()
                },
            );
            for typed in [cmd, "/rs"] {
                let before = app.ui_messages.len();
                let result = handle_slash_command(&mut app, typed, &[]).await.expect(cmd);
                assert_eq!(result, CommandResult::Handled, "{typed} -> {cmd}");
                assert_eq!(app.ui_messages.len(), before + 1, "{typed} -> {cmd}");
                assert_eq!(latest_ui_assistant_text(&app), notice, "{typed} -> {cmd}");
            }
        }
        assert_eq!(app.pending_system_note_count(), 0);

        handle_slash_command(&mut app, "/reload", &["env"])
            .await
            .expect("unknown reload subcommand");
        let usage = latest_ui_assistant_text(&app);
        assert_eq!(usage.lines().next(), Some("Usage: /reload [mcp|skills]"));
        assert!(usage.contains(".env and config"));
        assert!(usage.contains("refresh registered tools"));
        assert!(usage.contains("Restart the CLI to reconnect MCP servers."));
        assert_eq!(app.pending_system_note_count(), 0);
    }

    #[tokio::test]
    async fn local_slash_memory_reports_backend_status_without_mutating_it() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::local_slash_memory_reports_backend_status_without_mutating_it",
        ) {
            return;
        }
        let home = hermes_config::hermes_home();
        let mut app = build_test_app_with_stream(&home).await;
        assert!(app.state_root.starts_with(&home));

        assert_eq!(
            handle_slash_command(&mut app, "/memory", &[]).await.unwrap(),
            CommandResult::Handled
        );
        let pending = latest_ui_assistant_text(&app);
        assert!(pending.contains("does not expose a memory write approval queue"));
        assert!(!pending.contains("No pending memory writes."));
        assert!(pending.contains("Memory provider: not configured"));

        let legacy = app.state_root.join("memory.db");
        std::fs::write(&legacy, "legacy fixture").unwrap();
        handle_slash_command(&mut app, "/memory", &["status"])
            .await
            .unwrap();
        assert!(latest_ui_assistant_text(&app).contains("legacy sqlite artifact only"));

        let marker = app.state_root.join(".memory_disabled");
        std::fs::write(&marker, "").unwrap();
        handle_slash_command(&mut app, "/memory", &["status"])
            .await
            .unwrap();
        assert!(latest_ui_assistant_text(&app).contains("Memory provider: disabled"));
        handle_slash_command(&mut app, "/memory", &["reset"])
            .await
            .unwrap();
        assert!(latest_ui_assistant_text(&app).contains("Use `reformed memory status|setup|off|reset`"));
        assert!(marker.is_file());
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), "legacy fixture");
    }

    #[tokio::test]
    async fn local_slash_cron_lists_the_scheduled_jobs() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::local_slash_cron_lists_the_scheduled_jobs",
        ) {
            return;
        }
        let home = hermes_config::hermes_home();
        let mut app = build_test_app_with_stream(&home).await;
        let manage = "To add, change, pause or remove a job, use `reformed cron` in a shell.";
        assert_eq!(
            command_output(&mut app, "/cron", &[]).await,
            format!("No scheduled jobs.\n{manage}")
        );

        let mut named = hermes_cron::CronJob::new("0 9 * * *", "Water the plants");
        named.id = "job-a".into();
        named.name = Some("Morning reminder".into());
        let next = hermes_core::time::rfc3339(named.next_run.unwrap());
        let mut paused = hermes_cron::CronJob::new("0 9 * * *", "Close the windows");
        paused.id = "job-b".into();
        paused.status = hermes_cron::JobStatus::Paused;
        paused.next_run = None;
        for job in [paused, named] {
            app.cron_scheduler.create_job(job).await.unwrap();
        }
        let paused_next = app
            .cron_scheduler
            .list_jobs()
            .await
            .into_iter()
            .find(|job| job.id == "job-b")
            .unwrap()
            .next_run
            .map_or_else(|| "none".to_string(), hermes_core::time::rfc3339);
        assert_eq!(
            command_output(&mut app, "/cron", &[]).await,
            format!(
                "Scheduled jobs (2):\n  job-a  [0 9 * * *]  Active  next run: {next}  Morning reminder\n  job-b  [0 9 * * *]  Paused  next run: {paused_next}  Close the windows\n{manage}"
            )
        );
    }

    #[tokio::test]
    async fn promoted_snapshot_command_lists_snapshots() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_snapshot_command(&mut app, &[]).expect("snapshot list");
        assert_eq!(result, CommandResult::Handled);

        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Session snapshots:") || output.contains("No snapshots found in"));
    }

    #[tokio::test]
    async fn promoted_rollback_command_shows_controls() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_rollback_command(&mut app, &[]).expect("rollback list");
        assert_eq!(result, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Rollback controls:"));
    }

    #[tokio::test]
    async fn promoted_queue_command_shows_usage_and_status() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let usage = handle_queue_command(&mut app, &[]).expect("queue usage");
        assert_eq!(usage, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Usage: /queue <prompt>"));

        let status = handle_queue_command(&mut app, &["status"]).expect("queue status");
        assert_eq!(status, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Background queue status:"));
    }

    #[tokio::test]
    async fn promoted_steer_command_sets_and_clears_instruction() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let steer = handle_slash_command(&mut app, "/steer", &["focus", "on", "repo", "map"]).await;
        assert_eq!(steer.expect("set steer"), CommandResult::Handled);
        assert_eq!(
            current_session_steer(&app).as_deref(),
            Some("focus on repo map")
        );
        assert!(latest_ui_assistant_text(&app).contains("Steering instruction set."));

        handle_steer_command(&mut app, &["clear"]).expect("clear steer");
        assert!(current_session_steer(&app).is_none());
        assert!(latest_ui_assistant_text(&app).contains("Cleared session steering instruction."));
    }

    #[test]
    fn acp_steer_prompt_queues_the_guidance_without_interrupting() {
        let session_id = "session-steer-marker".to_string();
        let controller = hermes_agent::InterruptController::new();
        let interrupts = Arc::new(Mutex::new(HashMap::from([(
            session_id.clone(),
            controller.clone(),
        )])));
        let executor = CliAcpPromptExecutor {
            config: Arc::new(GatewayConfig::default()),
            tool_registry: Arc::new(hermes_tools::ToolRegistry::new()),
            terminal_backend: crate::terminal_backend::build_terminal_backend(
                &GatewayConfig::default(),
            ),
            interrupts,
            event_sink: Arc::new(hermes_acp::EventSink::default()),
            session_manager: Arc::new(hermes_acp::SessionManager::new()),
        };
        let session = hermes_acp::SessionState::new(session_id, ".".to_string());

        assert!(hermes_acp::AcpPromptExecutor::steer_prompt(
            &executor,
            &session,
            "prefer the simpler fix"
        )
        .expect("steer prompt"));

        // The agent wraps the guidance in the steer markers when it delivers
        // it with a tool result; the turn goes on.
        assert!(controller.take_interrupt_graceful().is_none());
        assert_eq!(
            controller.take_steer().as_deref(),
            Some("prefer the simpler fix")
        );
    }

    #[test]
    fn acp_queues_a_steer_the_turn_never_delivered_ahead_of_the_queue() {
        let sessions = hermes_acp::SessionManager::new();
        let session = sessions.create_session(".");
        sessions.push_queued_prompt(&session.session_id, "queued meanwhile");
        let controller = hermes_agent::InterruptController::new();
        assert!(controller.steer("prefer the simpler fix"));

        requeue_leftover_steer(&controller, &sessions, &session.session_id);

        assert_eq!(
            sessions
                .get_session(&session.session_id)
                .unwrap()
                .queued_prompts,
            vec!["prefer the simpler fix", "queued meanwhile"]
        );
        assert_eq!(controller.take_steer(), None);
    }

    #[test]
    fn acp_refuses_a_steer_that_arrives_after_the_turn_took_its_leftover() {
        let sessions = hermes_acp::SessionManager::new();
        let session = sessions.create_session(".");
        let controller = hermes_agent::InterruptController::new();
        // A `/steer` that cloned the controller before the turn ended still holds it.
        let held_by_steer = controller.clone();

        requeue_leftover_steer(&controller, &sessions, &session.session_id);

        assert!(
            !held_by_steer.steer("prefer the simpler fix"),
            "a steer no one will deliver was accepted"
        );
        assert_eq!(controller.take_steer(), None);
    }

    #[test]
    fn acp_cancel_leaves_no_steer_to_queue() {
        let sessions = hermes_acp::SessionManager::new();
        let session = sessions.create_session(".");
        let controller = hermes_agent::InterruptController::new();
        assert!(controller.steer("prefer the simpler fix"));

        controller.interrupt(None);
        assert!(
            !controller.steer("sent after the cancel"),
            "a steer after the cancel was kept for the stopped turn"
        );
        requeue_leftover_steer(&controller, &sessions, &session.session_id);

        assert!(sessions
            .get_session(&session.session_id)
            .unwrap()
            .queued_prompts
            .is_empty());
    }

    struct CliNoopTool {
        schema: hermes_core::ToolSchema,
    }

    #[async_trait::async_trait]
    impl hermes_core::ToolHandler for CliNoopTool {
        async fn execute(
            &self,
            _params: serde_json::Value,
        ) -> Result<String, hermes_core::ToolError> {
            Ok("ok".to_string())
        }

        fn schema(&self) -> hermes_core::ToolSchema {
            self.schema.clone()
        }
    }

    fn register_cli_noop_tool(registry: &hermes_tools::ToolRegistry, name: &str) {
        let schema =
            hermes_core::tool_schema(name, "CLI noop", hermes_core::JsonSchema::new("object"));
        registry.register(
            name,
            "mcp-test",
            schema.clone(),
            Arc::new(CliNoopTool { schema }),
            Arc::new(|| true),
            Vec::new(),
            true,
            "CLI noop",
            "mcp",
            None,
        );
    }

    #[tokio::test]
    async fn reload_mcp_refreshes_agent_snapshot_from_runtime_registry() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        assert!(app.agent.tool_registry.get("mcp_srv_ping").is_none());
        register_cli_noop_tool(&app.tool_registry, "mcp_srv_ping");

        let result = handle_reload_command(&mut app, &["MCP"]).expect("reload mcp");

        assert_eq!(result, CommandResult::Handled);
        assert!(app.agent.tool_registry.get("mcp_srv_ping").is_some());
        assert!(app
            .tool_schemas
            .iter()
            .any(|schema| schema.name == "mcp_srv_ping"));
        let out = latest_ui_assistant_text(&app);
        assert!(out.starts_with("Refreshed the list of registered tools ("));
        assert!(out.contains("Added: mcp_srv_ping"));
        assert!(out.contains("Restart the CLI to reconnect MCP servers."));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn acp_local_terminal_uses_the_prompt_sessions_working_directory() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let first_path = first.path().canonicalize().unwrap();
        let second_path = second.path().canonicalize().unwrap();
        let mut config = GatewayConfig::default();
        config
            .platform_toolsets
            .insert("desktop".into(), Vec::new());
        let backend = crate::terminal_backend::build_terminal_backend(&config);
        let tool_registry = Arc::new(hermes_tools::ToolRegistry::new());
        let skill_store = Arc::new(hermes_skills::FileSkillStore::new(first_path.join("skills")));
        let skills = Arc::new(hermes_skills::SkillManager::new(skill_store));
        hermes_tools::register_builtin_tools(&tool_registry, Arc::clone(&backend), skills);
        let executor = CliAcpPromptExecutor {
            config: Arc::new(config),
            tool_registry,
            terminal_backend: backend,
            interrupts: Arc::new(Mutex::new(HashMap::new())),
            event_sink: Arc::new(hermes_acp::EventSink::default()),
            session_manager: Arc::new(hermes_acp::SessionManager::new()),
        };
        let first_session = hermes_acp::SessionState::new(
            "session-1".into(),
            first_path.to_str().unwrap().to_owned(),
        );
        let second_session = hermes_acp::SessionState::new(
            "session-2".into(),
            second_path.to_str().unwrap().to_owned(),
        );
        let tools = executor.current_tool_schemas();
        // Editors keep tools the command line leaves out by default, whatever
        // the desktop app's own list says.
        assert!(tools.iter().any(|tool| tool.name == "project_tree"));
        let first_tools = executor.tools_for_prompt(&first_session, &tools);
        let second_tools = executor.tools_for_prompt(&second_session, &tools);
        let first_call = &first_tools.get("terminal").unwrap().handler;
        let second_call = &second_tools.get("terminal").unwrap().handler;

        let decode = |output: String| serde_json::from_str::<serde_json::Value>(&output).unwrap();
        let first_output = decode(
            first_call(serde_json::json!({"command": "pwd", "task_id": "session-2"})).unwrap(),
        );
        assert_eq!(first_output["result"], first_path.to_str().unwrap());
        let second_output = decode(second_call(serde_json::json!({"command": "pwd"})).unwrap());
        assert_eq!(second_output["result"], second_path.to_str().unwrap());
        let explicit = decode(
            first_call(serde_json::json!({"command": "pwd", "workdir": second_path})).unwrap(),
        );
        assert_eq!(explicit["result"], second_path.to_str().unwrap());

        first.close().unwrap();
        let missing = decode(first_call(serde_json::json!({"command": "pwd"})).unwrap());
        assert!(missing["error"]
            .as_str()
            .unwrap()
            .contains("Command did not run."));
    }

    #[test]
    fn acp_prompt_executor_respects_mcp_toolset_gate() {
        let mut config = GatewayConfig::default();
        config
            .platform_toolsets
            .insert("cli".to_string(), vec!["file".to_string()]);
        let tool_registry = Arc::new(hermes_tools::ToolRegistry::new());
        let executor = CliAcpPromptExecutor {
            terminal_backend: crate::terminal_backend::build_terminal_backend(&config),
            config: Arc::new(config),
            tool_registry: Arc::clone(&tool_registry),
            interrupts: Arc::new(Mutex::new(HashMap::new())),
            event_sink: Arc::new(hermes_acp::EventSink::default()),
            session_manager: Arc::new(hermes_acp::SessionManager::new()),
        };
        let file_schema = hermes_core::tool_schema(
            "read_file",
            "Read file",
            hermes_core::JsonSchema::new("object"),
        );
        tool_registry.register(
            "read_file",
            "file",
            file_schema.clone(),
            Arc::new(CliNoopTool {
                schema: file_schema,
            }),
            Arc::new(|| true),
            Vec::new(),
            true,
            "Read file",
            "file",
            None,
        );
        assert!(executor
            .current_tool_schemas()
            .iter()
            .any(|schema| schema.name == "read_file"));
        assert!(!executor
            .current_tool_schemas()
            .iter()
            .any(|schema| schema.name == "mcp_srv_ping"));

        let schema = hermes_core::tool_schema(
            "mcp_srv_ping",
            "MCP ping",
            hermes_core::JsonSchema::new("object"),
        );
        tool_registry.register(
            "mcp_srv_ping",
            "mcp-srv",
            schema.clone(),
            Arc::new(CliNoopTool { schema }),
            Arc::new(|| true),
            Vec::new(),
            true,
            "MCP ping",
            "mcp",
            None,
        );

        assert!(!executor
            .current_tool_schemas()
            .iter()
            .any(|schema| schema.name == "mcp_srv_ping"));
    }

    #[test]
    fn acp_prompt_executor_allows_explicit_mcp_toolset_alias() {
        let mut config = GatewayConfig::default();
        config
            .platform_toolsets
            .insert("cli".to_string(), vec!["srv".to_string()]);
        let tool_registry = Arc::new(hermes_tools::ToolRegistry::new());
        let executor = CliAcpPromptExecutor {
            terminal_backend: crate::terminal_backend::build_terminal_backend(&config),
            config: Arc::new(config),
            tool_registry: Arc::clone(&tool_registry),
            interrupts: Arc::new(Mutex::new(HashMap::new())),
            event_sink: Arc::new(hermes_acp::EventSink::default()),
            session_manager: Arc::new(hermes_acp::SessionManager::new()),
        };
        let schema = hermes_core::tool_schema(
            "mcp_srv_ping",
            "MCP ping",
            hermes_core::JsonSchema::new("object"),
        );
        tool_registry.register(
            "mcp_srv_ping",
            "mcp-srv",
            schema.clone(),
            Arc::new(CliNoopTool { schema }),
            Arc::new(|| true),
            Vec::new(),
            true,
            "MCP ping",
            "mcp",
            None,
        );
        tool_registry.register_toolset_alias("srv", "mcp-srv");

        assert!(executor
            .current_tool_schemas()
            .iter()
            .any(|schema| schema.name == "mcp_srv_ping"));
    }

    #[tokio::test]
    async fn promoted_btw_command_queues_ephemeral_background_task() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result =
            handle_btw_command(&mut app, &["why", "is", "latency", "high?"]).expect("btw command");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("[/btw queued]"));
        assert!(output.contains("Question: why is latency high?"));
    }

    #[tokio::test]
    async fn slash_auth_status_command_is_handled() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_slash_command(&mut app, "/auth", &["status"])
            .await
            .expect("auth status");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Auth status"));
    }

    #[tokio::test]
    async fn slash_runbook_and_telemetry_commands_are_handled() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let runbook = handle_slash_command(&mut app, "/runbook", &["list"])
            .await
            .expect("runbook list");
        assert_eq!(runbook, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Runbooks"));

        let telemetry = handle_slash_command(&mut app, "/telemetry", &["status"])
            .await
            .expect("telemetry status");
        assert_eq!(telemetry, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Telemetry snapshot"));
    }

    #[tokio::test]
    async fn slash_agents_pause_resume_and_status_are_handled() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;
        std::env::remove_var("HERMES_DELEGATION_PAUSED");

        let status = handle_slash_command(&mut app, "/agents", &["status"])
            .await
            .expect("agents status");
        assert_eq!(status, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Delegation spawning: active"));

        let pause = handle_slash_command(&mut app, "/agents", &["pause"])
            .await
            .expect("agents pause");
        assert_eq!(pause, CommandResult::Handled);
        assert_eq!(
            std::env::var("HERMES_DELEGATION_PAUSED").ok().as_deref(),
            Some("1")
        );
        assert!(latest_ui_assistant_text(&app).contains("paused for this runtime"));

        let resume = handle_slash_command(&mut app, "/agents", &["resume"])
            .await
            .expect("agents resume");
        assert_eq!(resume, CommandResult::Handled);
        assert_eq!(
            std::env::var("HERMES_DELEGATION_PAUSED").ok().as_deref(),
            Some("0")
        );
        assert!(latest_ui_assistant_text(&app).contains("resumed for this runtime"));
    }

    #[tokio::test]
    async fn slash_agents_doctor_uses_native_queue_audit() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let jobs = tmp.path().join("background_jobs");
        std::fs::create_dir_all(&jobs).expect("jobs dir");
        std::fs::write(
            jobs.join("one.json"),
            r#"{"id":"dupe","status":"running","task":"inspect"}"#,
        )
        .expect("write one");
        std::fs::write(
            jobs.join("two.json"),
            r#"{"id":"dupe","status":"queued","task":"inspect again"}"#,
        )
        .expect("write two");
        std::fs::write(jobs.join("bad.json"), "{not json").expect("write bad");
        let mut app = build_test_app_with_stream(tmp.path()).await;

        handle_slash_command(&mut app, "/agents", &["doctor"])
            .await
            .expect("agents doctor");
        let out = latest_ui_assistant_text(&app);
        assert!(out.contains("Queue manifest audit (native)"));
        assert!(out.contains("json=3"));
        assert!(out.contains("malformed=1"));
        assert!(out.contains("duplicate_ids=1"));
        assert!(!out.contains("audit_background_queue.py"));
        assert!(out.ends_with("- delegation state: `/agents status`"), "{out}");
    }

    #[tokio::test]
    async fn promoted_sethome_command_sets_status_and_clears_marker() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        handle_sethome_command(&mut app, &["alpha-room"]).expect("set home");
        assert!(latest_ui_assistant_text(&app).contains("Home marker updated."));
        let marker = load_home_session_marker().expect("home marker");
        assert_eq!(
            marker.get("home").and_then(|v| v.as_str()),
            Some("alpha-room")
        );

        handle_sethome_command(&mut app, &["status"]).expect("home status");
        assert!(latest_ui_assistant_text(&app).contains("Home marker file:"));

        handle_sethome_command(&mut app, &["clear"]).expect("home clear");
        assert!(latest_ui_assistant_text(&app).contains("Cleared home marker."));
        assert!(load_home_session_marker().is_none());
    }

    #[tokio::test]
    async fn promoted_paste_command_uses_test_clipboard_override() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        std::env::set_var("HERMES_TEST_CLIPBOARD_TEXT", "alpha clipboard payload");
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_paste_command(&mut app, &[]).expect("paste command");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Clipboard captured:"));
        assert!(output.contains("alpha clipboard payload"));
    }

    #[tokio::test]
    async fn promoted_gquota_command_emits_provider_diagnostics() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_gquota_command(&mut app, &[]).await.expect("gquota");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Gemini sign-in check"));
        assert!(output.contains("active provider:"));
    }

    #[tokio::test]
    async fn promoted_image_command_queues_and_consumes_hint() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_image_command(&mut app, &[]).expect("image status");
        assert_eq!(result, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("No pending image hint."));

        let missing = tmp.path().join("missing.png");
        let missing = missing.to_str().expect("fixture path");
        let result = handle_image_command(&mut app, &[missing]).expect("queue missing image");
        assert_eq!(result, CommandResult::Handled);
        assert_eq!(app.pending_image_hint(), Some(missing));
        assert!(latest_ui_assistant_text(&app).contains("(path not found right now)"));

        let result = handle_image_command(&mut app, &[" "]).expect("blank image path");
        assert_eq!(result, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Usage: /image <path> [question] | /image clear"));
        assert_eq!(app.pending_image_hint(), Some(missing));

        let existing = tmp.path().join("fixture image.png");
        std::fs::File::create(&existing).expect("create fixture");
        let existing = existing.to_str().expect("fixture path");
        let result = handle_image_command(&mut app, &[existing]).expect("queue existing image");
        assert_eq!(result, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains(&format!("Image hint queued: `{existing}`.")));

        let result = handle_image_command(&mut app, &[]).expect("pending image status");
        assert_eq!(result, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains(&format!("Pending image hint: {existing}")));

        let prepared = app.prepare_user_message("analyze the screenshot");
        assert_eq!(
            prepared,
            format!("[IMAGE_HINT] path={existing}\nanalyze the screenshot")
        );
        assert!(app.pending_image_hint().is_none());

        handle_image_command(&mut app, &[missing]).expect("requeue image hint");
        assert_eq!(app.pending_image_hint(), Some(missing));
        let cleared = handle_image_command(&mut app, &["clear"]).expect("image clear");
        assert_eq!(cleared, CommandResult::Handled);
        assert!(latest_ui_assistant_text(&app).contains("Cleared pending image hint"));
        assert!(app.pending_image_hint().is_none());
    }

    #[tokio::test]
    async fn promoted_feedback_command_writes_feedback_log() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_feedback_command(&mut app, &["solid", "repro", "steps"])
            .expect("feedback write");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Feedback captured in"));

        let path = feedback_log_path();
        let raw = std::fs::read_to_string(&path).expect("read feedback log");
        assert!(raw.contains("\"note\":\"solid repro steps\""));
    }

    #[tokio::test]
    async fn promoted_debug_dump_command_writes_session_snapshot() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        app.messages.push(hermes_core::Message::user("hello"));
        let result = handle_debug_dump_command(&mut app, &[]).expect("debug dump");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Debug snapshot written."));

        let sessions_dir = app.state_root.join("sessions");
        let count = std::fs::read_dir(sessions_dir)
            .expect("sessions dir")
            .filter_map(|entry| entry.ok())
            .count();
        assert!(count > 0);
    }

    #[tokio::test]
    async fn promoted_plan_status_command_emits_queue_summary() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_plan_command(&mut app, &["status"]).expect("plan status");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Planner queue status"));
        assert!(output.contains("queued="));
        assert!(output.contains("steering=(none)"));
        assert!(output.contains("objective=(none)"));

        let steer = "界".repeat(161);
        let objective = "é".repeat(160);
        set_session_steer(&mut app, Some(steer.clone()));
        app.set_session_objective(Some(objective.clone()));
        handle_slash_command(&mut app, "/plan", &["list"])
            .await
            .expect("plan list");
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains(&format!("steering={}…", "界".repeat(159))));
        assert!(output.contains(&format!("objective={objective}")));
        assert_eq!(current_session_steer(&app), Some(steer));
        assert_eq!(app.session_objective.as_ref(), Some(&objective));
    }

    #[tokio::test]
    async fn promoted_planner_and_graph_commands_explain_unknown_options() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        for (cmd, args, usage) in [
            ("/plan", &["caps", "unknown"][..], "Usage: /plan caps ["),
            ("/graph", &["help"], "Usage: /graph ["),
            ("/plan", &["depth", "unknown"], "Usage: /plan depth ["),
            ("/graph", &["unknown"], "Usage: /graph ["),
        ] {
            let before = app.ui_messages.len();
            let result = handle_slash_command(&mut app, cmd, args)
                .await
                .expect("command guidance");
            assert_eq!(result, CommandResult::Handled);
            assert!(app.ui_messages.len() > before, "{cmd} {args:?}");
            assert!(
                latest_ui_assistant_text(&app).contains(usage),
                "{cmd} {args:?}"
            );
        }
    }

    #[tokio::test]
    async fn promoted_kanban_routes_board_status_and_specification_usage() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::promoted_kanban_routes_board_status_and_specification_usage",
        ) {
            return;
        }
        let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
        for (action, expected) in [
            ("status", "Kanban board:"),
            ("SpEcIfY", "Usage: kanban specify <task-id>"),
        ] {
            let result = handle_slash_command(&mut app, "/kanban", &[action])
                .await
                .expect("kanban command");
            assert_eq!(result, CommandResult::Handled);
            assert!(latest_ui_assistant_text(&app).contains(expected), "{action}");
        }
    }

    #[tokio::test]
    async fn promoted_lsp_command_emits_status_and_refresh_guidance() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::promoted_lsp_command_emits_status_and_refresh_guidance",
        ) {
            return;
        }
        let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
        let agent = &mut std::sync::Arc::make_mut(&mut app.config).agent;
        agent.code_index_enabled = true;
        agent.code_index_max_files = 27;
        agent.code_index_max_symbols = 183;
        agent.lsp_context_enabled = false;
        agent.lsp_context_max_chars = 2048;

        for args in [&[][..], &["status"][..], &["SHOW"][..]] {
            let before = app.ui_messages.len();
            let result = handle_slash_command(&mut app, "/lsp", args).await.unwrap();
            assert_eq!(result, CommandResult::Handled);
            assert_eq!(app.ui_messages.len(), before + 1);
            let reply = &app.ui_messages[before].message;
            assert_eq!(reply.role, hermes_core::MessageRole::Assistant);
            let output = reply.content.as_deref().expect("status text");
            for expected in [
                "LSP/code-index status",
                "code_index_enabled: yes",
                "code_index_max_files: 27",
                "code_index_max_symbols: 183",
                "lsp_context_enabled: no",
                "lsp_context_max_chars: 2048",
            ] {
                assert!(output.lines().any(|line| line.trim() == expected), "{output}");
            }
        }

        for (subcommand, expected) in [
            (
                "refresh",
                "There is nothing to refresh by hand. When the code index is on, it is brought up to date at the start of each turn.",
            ),
            (
                "help",
                "Usage: /lsp [status]\n  status   show code-index + LSP context configuration",
            ),
            ("unknown", "Usage: /lsp [status]"),
        ] {
            let before = app.ui_messages.len();
            let result = handle_slash_command(&mut app, "/lsp", &[subcommand])
                .await
                .unwrap();
            assert_eq!(result, CommandResult::Handled);
            assert_eq!(app.ui_messages.len(), before + 1);
            let reply = &app.ui_messages[before].message;
            assert_eq!(reply.role, hermes_core::MessageRole::Assistant);
            assert_eq!(reply.content.as_deref(), Some(expected));
        }
    }

    #[tokio::test]
    async fn promoted_approve_and_deny_commands_operate_on_pairing_store() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let store = PairingStore::open_default();
        let pending = crate::pairing_store::PairedDevice {
            device_id: "device-01".to_string(),
            name: Some("Test device".to_string()),
            status: PairingStatus::Pending,
            created_at: hermes_core::time::now_rfc3339(),
            last_seen: None,
            shared_secret: None,
        };
        let approved = crate::pairing_store::PairedDevice {
            device_id: "device-02".to_string(),
            status: PairingStatus::Approved,
            ..pending.clone()
        };
        store.save(&[pending, approved]).expect("seed pairing store");
        let inventory_path = PairingStore::default_path();
        let saved = std::fs::read(&inventory_path).expect("read pairing fixture");

        handle_approve_command(&mut app, &["list"]).expect("list pending devices");
        let pending = latest_ui_assistant_text(&app);
        assert!(pending.contains("device-01 (Test device)"));
        assert!(!pending.contains("device-02"));

        handle_deny_command(&mut app, &["list"]).expect("list revoke candidates");
        let candidates = latest_ui_assistant_text(&app);
        assert!(candidates.contains("device-01 [pending]"));
        assert!(candidates.contains("device-02 [approved]"));
        assert_eq!(
            std::fs::read(&inventory_path).expect("read pairing fixture after listing"),
            saved
        );

        handle_approve_command(&mut app, &["device-01"]).expect("approve");
        assert!(latest_ui_assistant_text(&app).contains("Approved device 'device-01'"));

        handle_deny_command(&mut app, &["device-01"]).expect("deny");
        assert!(latest_ui_assistant_text(&app).contains("Revoked device 'device-01'"));
    }

    #[test]
    fn test_acp_history_to_messages_preserves_multimodal_user_content_marker() {
        let history = vec![serde_json::json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "check this"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAA"}}
            ]
        })];
        let messages = acp_history_to_messages(&history, "");
        assert_eq!(messages.len(), 1);
        let content = messages[0].content.as_deref().unwrap_or("");
        assert!(content.starts_with(ACP_MULTIMODAL_PREFIX));
    }

    #[test]
    fn test_acp_cancel_before_a_turn_registers_its_interrupt_still_interrupts_it() {
        let sessions = hermes_acp::SessionManager::new();
        let interrupts = Mutex::new(HashMap::new());
        let id = sessions.create_session(".").session_id;

        // No cancel: the turn runs.
        let first = sessions.prompt_received(&id).unwrap();
        assert!(matches!(
            sessions.begin_turn(&id, Some(first)),
            hermes_acp::TurnStart::Started(_)
        ));
        assert!(!register_interrupt(&interrupts, &sessions, &id).is_interrupted());

        // A cancel recorded before the turn registers its interrupt (the
        // handler records one before looking for an interrupt): the new
        // interrupt starts interrupted.
        sessions.request_cancel(&id);
        assert!(register_interrupt(&interrupts, &sessions, &id).is_interrupted());

        // The cancel covered that turn only: the next one is not cancelled.
        sessions.finish_turn(&id, first, hermes_acp::SessionPhase::Idle);
        let second = sessions.prompt_received(&id).unwrap();
        sessions.begin_turn(&id, Some(second));
        assert!(!register_interrupt(&interrupts, &sessions, &id).is_interrupted());
    }

    #[test]
    fn test_acp_history_to_messages_sends_text_only_user_content_as_text() {
        let history = vec![serde_json::json!({
            "role": "user",
            "content": [{"type": "text", "text": "say hello"}]
        })];
        let messages = acp_history_to_messages(&history, "");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content.as_deref(), Some("say hello"));
    }

    #[test]
    fn test_acp_history_to_messages_flattens_assistant_parts_to_text() {
        let history = vec![serde_json::json!({
            "role": "assistant",
            "content": [
                {"type": "text", "text": "done"},
                {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
            ]
        })];
        let messages = acp_history_to_messages(&history, "");
        assert_eq!(messages.len(), 1);
        let content = messages[0].content.as_deref().unwrap_or("");
        assert!(content.contains("done"));
        assert!(content.contains("Attached image"));
    }

    #[test]
    fn test_acp_stream_callbacks_route_reasoning_and_message_deltas() {
        let sink = Arc::new(hermes_acp::EventSink::default());
        let streamed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let callbacks = acp_stream_callbacks(
            "session-1",
            sink.clone(),
            streamed.clone(),
            AcpRunningCalls::default(),
        );

        callbacks.on_thinking.as_ref().unwrap()("actual reasoning");
        callbacks.on_stream_delta.as_ref().unwrap()("streamed answer");
        callbacks.on_thinking.as_ref().unwrap()("   ");
        callbacks.on_stream_delta.as_ref().unwrap()("");

        assert!(streamed.load(std::sync::atomic::Ordering::Acquire));
        let events = sink.drain_all();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, hermes_acp::AcpEventKind::AgentThoughtChunk);
        assert_eq!(
            events[0].session_update.as_deref(),
            Some("agent_thought_chunk")
        );
        assert_eq!(events[0].text.as_deref(), Some("actual reasoning"));
        assert_eq!(events[1].kind, hermes_acp::AcpEventKind::MessageDelta);
        assert_eq!(events[1].text.as_deref(), Some("streamed answer"));
    }

    /// Each pushed tool event as its kind, call ID, name and status.
    fn acp_tool_events(
        sink: &hermes_acp::EventSink,
    ) -> Vec<(hermes_acp::AcpEventKind, String, String, String)> {
        let text = |value: Option<String>| value.unwrap_or_default();
        sink.drain_all()
            .into_iter()
            .map(|e| {
                (
                    e.kind,
                    text(e.tool_call_id),
                    text(e.tool_name),
                    text(e.status),
                )
            })
            .collect()
    }

    #[test]
    fn acp_tool_events_go_out_as_each_call_starts_and_ends() {
        use hermes_acp::AcpEventKind::{PlanUpdate, ToolCallComplete, ToolCallStart};
        let sink = Arc::new(hermes_acp::EventSink::default());
        let running = AcpRunningCalls::default();
        let callbacks =
            acp_stream_callbacks("session-1", sink.clone(), Arc::default(), running.clone());
        let start = callbacks.on_tool_call_start.as_ref().unwrap();
        let end = callbacks.on_tool_call_outcome.as_ref().unwrap();

        start(
            "tc-read",
            "read_file",
            &serde_json::json!({"path": "/etc/hosts"}),
        );
        start("tc-todo", "todo", &serde_json::Value::Null);
        let started = sink.drain_all();
        assert_eq!(started.len(), 2);
        assert_eq!(started[0].kind, ToolCallStart);
        assert_eq!(started[0].session_id, "session-1");
        assert_eq!(started[0].tool_call_id.as_deref(), Some("tc-read"));
        assert_eq!(started[0].tool_name.as_deref(), Some("read_file"));
        assert_eq!(started[0].arguments.as_ref().unwrap()["path"], "/etc/hosts");

        // The results come back in any order.
        let todos = r#"{"todos":[{"id":"patch","content":"Patch renderer","status":"in_progress"}]}"#;
        end("tc-todo", "todo", todos, false);
        end("tc-read", "read_file", "127.0.0.1 localhost", false);
        let ended = sink.drain_all();
        let kinds: Vec<_> = ended.iter().map(|event| event.kind.clone()).collect();
        assert_eq!(kinds, [ToolCallComplete, PlanUpdate, ToolCallComplete]);
        assert_eq!(ended[0].tool_call_id.as_deref(), Some("tc-todo"));
        let entries = ended[1].entries.as_ref().unwrap();
        assert_eq!(entries[0].content, "Patch renderer");
        assert_eq!(ended[2].tool_call_id.as_deref(), Some("tc-read"));
        assert_eq!(ended[2].result.as_deref(), Some("127.0.0.1 localhost"));

        running.end_all("session-1", &sink);
        assert!(sink.is_empty(), "a finished call was ended twice");
    }

    #[test]
    fn acp_calls_without_an_id_pair_up_and_a_stopped_call_ends_as_failed() {
        use hermes_acp::AcpEventKind::{ToolCallComplete, ToolCallStart};
        let sink = Arc::new(hermes_acp::EventSink::default());
        let running = AcpRunningCalls::default();
        let callbacks =
            acp_stream_callbacks("session-1", sink.clone(), Arc::default(), running.clone());
        let start = callbacks.on_tool_call_start.as_ref().unwrap();
        let end = callbacks.on_tool_call_outcome.as_ref().unwrap();

        start(" ", "terminal", &serde_json::Value::Null);
        end(" ", "terminal", "ok", false);
        start("tc-2", "terminal", &serde_json::Value::Null);
        running.end_all("session-1", &sink);

        let events = acp_tool_events(&sink);
        let id = events[0].1.clone();
        assert!(id.starts_with("tc-") && id.len() > 3, "{id}");
        let event = |kind, id: &str, status: &str| {
            (kind, id.to_string(), "terminal".to_string(), status.to_string())
        };
        assert_eq!(
            events,
            [
                event(ToolCallStart, &id, ""),
                event(ToolCallComplete, &id, "completed"),
                event(ToolCallStart, "tc-2", ""),
                event(ToolCallComplete, "tc-2", "failed"),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn acp_turn_shows_a_tool_call_before_the_answer_that_follows_it() {
        use hermes_acp::AcpEventKind::{MessageDelta, ToolCallComplete, ToolCallStart};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _guard = test_env_lock::lock_async().await;
        let home = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(home.path());
        let server = MockServer::start().await;
        let reply = |delta: serde_json::Value, finish: &str| {
            let chunk = serde_json::json!({
                "id": "1",
                "object": "chat.completion.chunk",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            });
            ResponseTemplate::new(200).set_body_raw(
                format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                "text/event-stream",
            )
        };
        let call = serde_json::json!({"role": "assistant", "tool_calls": [{
            "index": 0,
            "id": "call-1",
            "type": "function",
            "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
        }]});
        let answer = serde_json::json!({"role": "assistant", "content": "final answer"});
        for (body, calls) in [(reply(call, "tool_calls"), 1), (reply(answer, "stop"), 9)] {
            Mock::given(method("POST"))
                .and(path("/v1/chat/completions"))
                .respond_with(body)
                .up_to_n_times(calls)
                .mount(&server)
                .await;
        }

        let mut config = GatewayConfig {
            model: Some("openai:gpt-4o-mini".into()),
            ..Default::default()
        };
        config
            .platform_toolsets
            .insert("cli".into(), vec!["file".into()]);
        config.llm_providers.insert(
            "openai".into(),
            hermes_config::LlmProviderConfig {
                api_key: Some("test-key".into()),
                base_url: Some(format!("{}/v1", server.uri())),
                ..Default::default()
            },
        );
        let tool_registry = Arc::new(hermes_tools::ToolRegistry::new());
        let schema = hermes_core::tool_schema(
            "read_file",
            "Read file",
            hermes_core::JsonSchema::new("object"),
        );
        tool_registry.register(
            "read_file",
            "file",
            schema.clone(),
            Arc::new(CliNoopTool { schema }),
            Arc::new(|| true),
            Vec::new(),
            true,
            "Read file",
            "file",
            None,
        );
        let sink = Arc::new(hermes_acp::EventSink::default());
        let executor = CliAcpPromptExecutor {
            terminal_backend: crate::terminal_backend::build_terminal_backend(&config),
            config: Arc::new(config),
            tool_registry,
            interrupts: Arc::new(Mutex::new(HashMap::new())),
            event_sink: sink.clone(),
            session_manager: Arc::new(hermes_acp::SessionManager::new()),
        };
        let session = hermes_acp::SessionState::new("session-1".into(), ".".into());
        let output =
            hermes_acp::AcpPromptExecutor::execute_prompt(&executor, &session, "read a.txt", &[])
                .await
                .expect("turn");

        assert_eq!(output.response_text, "final answer");
        assert!(output.events.is_empty(), "an event is sent twice");
        let kinds: Vec<_> = acp_tool_events(&sink)
            .into_iter()
            .map(|(kind, ..)| kind)
            .collect();
        let at = |kind| kinds.iter().position(|k| *k == kind);
        assert_eq!(at(ToolCallStart), Some(0), "{kinds:?}");
        assert_eq!(at(ToolCallComplete), Some(1), "{kinds:?}");
        assert_eq!(at(MessageDelta), Some(2), "{kinds:?}");
    }

    #[test]
    fn test_acp_usage_from_agent_usage_maps_top_level_agent_fields() {
        let usage = hermes_core::UsageStats {
            prompt_tokens: 123,
            completion_tokens: 45,
            total_tokens: 168,
            estimated_cost: Some(0.0123),
            ..Default::default()
        };

        let acp_usage = acp_usage_from_agent_usage(&usage);

        assert_eq!(acp_usage.input_tokens, 123);
        assert_eq!(acp_usage.output_tokens, 45);
        assert_eq!(acp_usage.total_tokens, 168);
        assert_eq!(acp_usage.thought_tokens, None);
        assert_eq!(acp_usage.cached_read_tokens, None);
    }

    #[test]
    fn acp_usage_carries_the_prompt_cache_reads() {
        let usage = hermes_core::UsageStats {
            prompt_tokens: 1_000,
            completion_tokens: 10,
            total_tokens: 1_010,
            cache_read_tokens: 800,
            cache_write_tokens: 150,
            ..Default::default()
        };

        let acp_usage = acp_usage_from_agent_usage(&usage);

        assert_eq!(acp_usage.input_tokens, 1_000);
        assert_eq!(acp_usage.cached_read_tokens, Some(800));
    }

    #[tokio::test]
    async fn usage_command_reports_actual_session_usage_without_estimated_cost() {
        let _guard = test_env_lock::lock_async().await;
        hermes_core::credits::clear_last_nous_credits_state();
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        app.apply_agent_result(hermes_core::AgentResult {
            messages: vec![
                hermes_core::Message::user("measure usage"),
                hermes_core::Message::assistant("measured"),
            ],
            finished_naturally: true,
            total_turns: 1,
            tool_errors: Vec::new(),
            usage: Some(hermes_core::UsageStats {
                prompt_tokens: 12,
                completion_tokens: 3,
                total_tokens: 15,
                estimated_cost: Some(0.0123),
                cache_read_tokens: 9,
                ..Default::default()
            }),
            interrupted: false,
            reply_cut_off: false,
            session_cost_usd: Some(0.0123),
            session_started_hooks_fired: false,
            compressed_transcripts: Vec::new(),
        });

        let result = handle_slash_command(&mut app, "/usage", &[])
            .await
            .expect("usage command");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Last response: 12 prompt / 3 completion / 15 total tokens"));
        assert!(output.contains("Actual session: 12 prompt / 3 completion / 15 total tokens"));
        assert!(output.contains("15 total tokens, 9 prompt read from cache (75.0%)"));
        assert!(!output.contains("Actual cost"));
        assert!(!output.contains("$0.0123"));
        hermes_core::credits::clear_last_nous_credits_state();
    }

    #[tokio::test]
    async fn usage_command_includes_last_nous_credits_state() {
        let _guard = test_env_lock::lock_async().await;
        hermes_core::credits::clear_last_nous_credits_state();
        hermes_core::credits::capture_nous_credits_from_pairs([
            ("x-nous-credits-version", "1"),
            ("x-nous-credits-remaining-micros", "12000000"),
            ("x-nous-credits-remaining-usd", "12.00"),
            ("x-nous-credits-subscription-micros", "5000000"),
            ("x-nous-credits-subscription-usd", "5.00"),
            ("x-nous-credits-subscription-limit-micros", "10000000"),
            ("x-nous-credits-subscription-limit-usd", "10.00"),
            ("x-nous-credits-rollover-micros", "1000000"),
            ("x-nous-credits-purchased-micros", "7000000"),
            ("x-nous-credits-purchased-usd", "7.00"),
            ("x-nous-credits-denominator-kind", "subscription_cap"),
            ("x-nous-credits-paid-access", "true"),
        ])
        .expect("capture credits");
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_slash_command(&mut app, "/usage", &[])
            .await
            .expect("usage command");
        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Nous credits"));
        assert!(output.contains("Subscription: 50% remaining (50% used)"));
        assert!(output.contains("Total usable: 12.00"));
        hermes_core::credits::clear_last_nous_credits_state();
    }

    #[tokio::test]
    async fn billing_command_renders_billing_surface_when_logged_out() {
        let _guard = test_env_lock::lock_async().await;
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let _real_home_guard = EnvVarGuard::set("HOME", tmp.path());
        let _auth_file_guard = EnvVarGuard::set("HERMES_AUTH_FILE", tmp.path().join("auth.json"));
        let _nous_oauth_guard =
            EnvVarGuard::set("HERMES_NOUS_OAUTH_FILE", tmp.path().join("nous_oauth.json"));
        let mut app = build_test_app_with_stream(tmp.path()).await;

        let result = handle_slash_command(&mut app, "/billing", &[])
            .await
            .expect("billing command");

        assert_eq!(result, CommandResult::Handled);
        let output = latest_ui_assistant_text(&app);
        assert!(output.contains("Nous billing"));
        assert!(output.contains("Not logged into Nous Portal"));
        assert!(output.contains("Manage on portal:"));
    }

    #[test]
    fn test_acp_setup_browser_dependency_checks_forward_yes_flag() {
        let mut calls = Vec::new();
        let checks = acp_setup_browser_dependency_checks(true, |command| {
            calls.push(command.to_string());
            true
        })
        .expect("dependencies should pass");

        assert_eq!(calls, vec!["node", "agent-browser"]);
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].dependency, "node");
        assert_eq!(checks[1].dependency, "browser");
        assert!(checks.iter().all(|check| check.available));
        assert!(checks.iter().all(|check| !check.interactive));
    }

    #[test]
    fn command_on_path_prefers_managed_node_before_path() {
        let _guard = env_test_lock();
        let tmp = tempdir().expect("tempdir");
        let _home_guard = TempHomeGuard::new(tmp.path());
        let _path_guard = EnvVarGuard::set("PATH", "");
        write_test_executable(&tmp.path().join("node").join("bin").join("node"));

        assert!(command_on_path("node"));
    }

    #[test]
    fn whatsapp_bridge_help_says_what_is_needed_and_where_it_looks() {
        assert_eq!(
            whatsapp_bridge_help("http://127.0.0.1:3000/qr", Path::new("config.yaml")),
            "This command needs a WhatsApp Web bridge that you run yourself.\n\
             Reformed Agent does not include one.\n\
             The command looks for the QR code at http://127.0.0.1:3000/qr.\n\
             To use another address, set 'platforms.whatsapp.bridge_url' in config.yaml."
        );
    }

    #[test]
    fn test_acp_setup_browser_dependency_checks_stops_on_node_failure() {
        let mut calls = Vec::new();
        let err = acp_setup_browser_dependency_checks(false, |command| {
            calls.push(command.to_string());
            command != "node"
        })
        .expect_err("node failure should stop setup-browser");

        assert_eq!(calls, vec!["node"]);
        assert!(err.to_string().contains("node"));
    }

    #[tokio::test]
    async fn local_slash_title_is_saved_and_survives_the_next_save() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::local_slash_title_is_saved_and_survives_the_next_save",
        ) {
            return;
        }
        let home = hermes_config::hermes_home();
        let mut app = build_test_app_with_stream(&home).await;

        for (args, expected) in [
            (&[][..], "No session title."),
            (&["Herons"][..], "This session is not saved yet."),
        ] {
            handle_slash_command(&mut app, "/title", args).await.unwrap();
            let text = latest_ui_assistant_text(&app);
            assert!(text.starts_with(expected), "{text}");
        }

        app.messages.push(hermes_core::Message::user("Count the herons."));
        let long = "é".repeat(100);
        for (args, expected) in [
            (&["Night", "herons "][..], "Session title saved: Night herons"),
            (&["a", &long], "That title is too long. Use 100 characters at most."),
            (&[], "Session title: Night herons"),
            (&[&long], &format!("Session title saved: {long}")),
        ] {
            app.persist_session_snapshot(None).unwrap();
            handle_slash_command(&mut app, "/title", args).await.unwrap();
            assert_eq!(latest_ui_assistant_text(&app), expected);
        }
    }

    #[tokio::test]
    async fn local_slash_verbose_reports_the_active_tracing_level() {
        use tracing::instrument::WithSubscriber;

        struct LogLevel(tracing::Level);

        impl tracing::Subscriber for LogLevel {
            fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
                *metadata.level() <= self.0
            }

            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }

            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, _: &tracing::Event<'_>) {}
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }

        if !crate::isolated_test_profile::enter(
            "commands::tests::local_slash_verbose_reports_the_active_tracing_level",
        ) {
            return;
        }
        let home = hermes_config::hermes_home();
        let mut app = build_test_app_with_stream(&home).await;

        for (level, expected) in [
            (
                tracing::Level::WARN,
                "Detailed logging is off. To turn it on, start again with `reformed -v`.",
            ),
            (tracing::Level::INFO, "Detailed logging is on for this session."),
        ] {
            let result = handle_slash_command(&mut app, "/verbose", &[])
                .with_subscriber(LogLevel(level))
                .await
                .expect("execute verbose command");
            assert_eq!(result, CommandResult::Handled);
            assert_eq!(latest_ui_assistant_text(&app), expected);
        }
    }

    #[tokio::test]
    async fn commands_missing_from_this_version_say_so_and_stay_out_of_help() {
        if !crate::isolated_test_profile::enter(
            "commands::tests::commands_missing_from_this_version_say_so_and_stay_out_of_help",
        ) {
            return;
        }
        let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
        let status_bar =
            "The status bar is always shown. Use `/battery` to show or hide the battery level in it.";
        for (command, expected) in [
            (
                "/handoff",
                "This version cannot hand a session to a chat platform. Carry on here, or start a new chat on that platform.",
            ),
            ("/statusbar", status_bar),
            ("/sb", status_bar),
            ("/footer", status_bar),
            ("/indicator", status_bar),
            (
                "/yolo",
                "Your approval setting still applies, and this command does not change it. Use `/approvals` to see or change it.",
            ),
            (
                "/fixture-unknown",
                "Unknown command: /fixture-unknown. Type /help for available commands.",
            ),
        ] {
            assert_eq!(command_output(&mut app, command, &["telegram"]).await, expected);
            assert!(SLASH_COMMANDS.iter().all(|(name, _)| *name != command));
            assert!(!autocomplete(command).contains(&command));
        }
        assert!(!hermes_config::hermes_home().join("handoff_requests").exists());
    }
