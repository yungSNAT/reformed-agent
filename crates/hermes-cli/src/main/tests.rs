// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_config::session::SessionConfig;
    use hermes_config::PlatformConfig;
    use hermes_gateway::dm::DmManager;
    use hermes_gateway::{Gateway, SessionManager};

    // A Tokio mutex so async tests can hold the guard across `.await`.
    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// For plain `#[test]` functions. Panics if called inside a Tokio runtime.
    pub(crate) fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
        ENV_LOCK.blocking_lock()
    }

    /// For async tests.
    async fn env_lock_async() -> tokio::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().await
    }

    #[test]
    fn gateway_memory_notifications_follow_display_config() {
        let mut cfg = GatewayConfig::default();
        assert!(gateway_memory_notifications_enabled(&cfg));

        cfg.display.memory_notifications = Some(false);
        assert!(!gateway_memory_notifications_enabled(&cfg));

        cfg.display.memory_notifications = Some(true);
        assert!(gateway_memory_notifications_enabled(&cfg));
    }

    fn cli_for_temp_state_root(temp_root: &std::path::Path) -> Cli {
        use clap::Parser;
        Cli::parse_from([
            "reformed",
            "--config-dir",
            temp_root.to_str().expect("utf8 path"),
        ])
    }

    fn test_nous_invoke_jwt(seconds: i64) -> String {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use base64::Engine as _;

        let header = serde_json::json!({ "alg": "none", "typ": "JWT" });
        let claims = serde_json::json!({
            "exp": jiff::Timestamp::now().as_second() + seconds,
            "scope": "inference:invoke",
        });
        format!(
            "{}.{}.sig",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header).expect("header json")),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).expect("claims json"))
        )
    }

    async fn spawn_nous_live_probe_server(status: &str, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind probe server");
        let addr = listener.local_addr().expect("probe server addr");
        let status = status.to_string();
        tokio::spawn(async move {
            if let Ok((mut stream, _peer)) = listener.accept().await {
                let mut buf = [0_u8; 2048];
                let _ = stream.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    fn make_platform(enabled: bool, token: Option<&str>) -> PlatformConfig {
        let mut cfg = PlatformConfig {
            enabled,
            ..Default::default()
        };
        if let Some(t) = token {
            cfg.token = Some(t.to_string());
        }
        cfg
    }

    pub(super) fn make_gateway() -> Arc<Gateway> {
        Arc::new(Gateway::new(
            Arc::new(SessionManager::new(SessionConfig::default())),
            DmManager::with_pair_behavior(),
            hermes_gateway::gateway::GatewayConfig::default(),
        ))
    }

    #[tokio::test]
    async fn gateway_tasks_release_their_owner_on_completion_and_cancellation() {
        let gateway = make_gateway();
        let owner = Arc::downgrade(&gateway);
        let recovered = gateway_task(
            gateway.clone(),
            Gateway::recover_pending_replies_with_retries,
            std::time::Duration::from_secs(60),
        )
        .await;
        assert_eq!(recovered, 0);
        assert_eq!(owner.strong_count(), 1);

        let mut watcher = Box::pin(gateway_task(
            gateway,
            Gateway::platform_reconnect_watcher,
            20,
        ));
        assert!(futures::poll!(&mut watcher).is_pending());
        assert!(owner.upgrade().is_some());
        drop(watcher);
        assert!(owner.upgrade().is_none());
    }

    #[cfg(unix)]
    include!("tests/gateway_registration_contract.rs");
    include!("tests/gateway_auth_contract.rs");
    include!("tests/auth_pool_contract.rs");
    #[cfg(feature = "gateway-ntfy")]
    include!("tests/gateway_incoming_contract.rs");
    #[cfg(all(unix, feature = "gateway-webhook"))]
    include!("tests/gateway_webhook_contract.rs");
    #[cfg(all(unix, feature = "gateway-api-server"))]
    include!("tests/gateway_api_inbound_contract.rs");

    fn assert_gateway_feature_guard(platform: &str, feature_enabled: bool, feature_name: &str) {
        if feature_enabled {
            assert_eq!(missing_gateway_adapter_feature(platform), None);
        } else {
            assert_eq!(
                missing_gateway_adapter_feature(platform),
                Some(feature_name)
            );
        }
    }

    #[test]
    fn gateway_adapter_feature_guard_normalizes_platform_aliases() {
        assert_gateway_feature_guard(
            "telegram",
            cfg!(feature = "gateway-telegram"),
            "gateway-telegram",
        );
        assert_gateway_feature_guard(
            "api-server",
            cfg!(feature = "gateway-api-server"),
            "gateway-api-server",
        );
        assert_gateway_feature_guard(
            "api_server",
            cfg!(feature = "gateway-api-server"),
            "gateway-api-server",
        );
        assert_gateway_feature_guard(
            "wecom_callback",
            cfg!(feature = "gateway-wecom-callback"),
            "gateway-wecom-callback",
        );
        assert_gateway_feature_guard("qq", cfg!(feature = "gateway-qqbot"), "gateway-qqbot");
        assert_eq!(missing_gateway_adapter_feature("unknown-platform"), None);
    }

    #[tokio::test]
    async fn retiring_a_session_closes_only_that_sessions_browser() {
        let browsers = hermes_tools::SessionBrowsers::new(|| {
            hermes_tools::backends::browser::unavailable_browser_backend("no browser here")
        });
        let ended = browsers.tool_overrides("telegram:1");
        let other = browsers.tool_overrides("telegram:2");
        let releases = hermes_tools::session_browsers::BrowserReleaseQueue::start(browsers.clone());
        releases.retirer().retire("telegram:1").await.unwrap();

        let snapshot = |overrides: &hermes_tools::ToolOverrides| {
            let handler = overrides["browser_snapshot"].clone();
            async move {
                handler
                    .execute(serde_json::json!({}))
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        let err = snapshot(&ended).await;
        assert!(err.contains("browser was closed"), "{err}");
        let err = snapshot(&other).await;
        assert!(err.contains("no browser here"), "{err}");
        let next = browsers.tool_overrides("telegram:1");
        let err = snapshot(&next).await;
        assert!(
            err.contains("no browser here"),
            "a new session got the closed browser: {err}"
        );
        releases.drain().await.unwrap();
    }

    #[cfg(feature = "gateway-api-server")]
    #[tokio::test]
    async fn gateway_reset_closes_its_chat_browser_and_keeps_the_other_chat() {
        assert_gateway_browser_reset_isolated(false).await;
    }

    #[cfg(feature = "gateway-api-server")]
    #[tokio::test]
    async fn gateway_policy_reset_closes_its_chat_browser_and_keeps_the_other_chat() {
        assert_gateway_browser_reset_isolated(true).await;
    }

    #[cfg(feature = "gateway-api-server")]
    async fn assert_gateway_browser_reset_isolated(policy_reset: bool) {
        let browsers = hermes_tools::SessionBrowsers::new(|| {
            hermes_tools::backends::browser::unavailable_browser_backend("fixture browser")
        });
        let releases = hermes_tools::session_browsers::BrowserReleaseQueue::start(browsers);
        let mut dm = DmManager::with_pair_behavior();
        dm.authorize_user("fixture");
        let mut session_config = SessionConfig::default();
        if policy_reset {
            session_config.reset_policy =
                hermes_config::SessionResetPolicy::Idle { timeout_minutes: 0 };
        }
        let gateway = Arc::new(
            Gateway::new(
                Arc::new(SessionManager::new(session_config)),
                dm,
                RuntimeGatewayConfig::default(),
            )
            .with_browser_retirement(releases.retirer()),
        );
        gateway
            .register_adapter(
                "api_server",
                Arc::new(ApiServerAdapter::new(ApiServerConfig::default())),
            )
            .await;
        let (tx, mut turns) = tokio::sync::mpsc::unbounded_channel();
        let weak_gateway = Arc::downgrade(&gateway);
        let terminal: Arc<dyn hermes_core::TerminalBackend> = Arc::new(UnreachableTerminal);
        gateway
            .set_message_handler_with_context(Arc::new(move |_messages, context| {
                let gateway = weak_gateway.upgrade().expect("gateway running");
                let overrides = gateway_turn_tool_overrides(&terminal, &gateway, &context);
                tx.send(overrides["browser_snapshot"].clone())
                    .expect("recorded browser handler");
                Box::pin(async { Ok("fixture response".into()) })
            }))
            .await;
        let incoming = |chat: &str, text: &str| GatewayIncomingMessage {
            platform: "api_server".into(),
            chat_id: chat.into(),
            user_id: "fixture".into(),
            text: text.into(),
            message_id: None,
            thread_id: None,
            is_dm: true,
        };
        for chat in ["first-chat", "second-chat"] {
            gateway
                .route_message(&incoming(chat, "open"))
                .await
                .unwrap();
        }
        let first = turns.try_recv().expect("first chat browser");
        let second = turns.try_recv().expect("second chat browser");
        let snapshot_error = |handler: Arc<dyn hermes_core::ToolHandler>| async move {
            handler
                .execute(serde_json::json!({}))
                .await
                .unwrap_err()
                .to_string()
        };
        let first_before = snapshot_error(first.clone()).await;
        assert!(first_before.contains("fixture browser"), "{first_before}");

        if policy_reset {
            gateway
                .route_message(&incoming("first-chat", "open again"))
                .await
                .unwrap();
        } else {
            gateway
                .route_message(&incoming("first-chat", "/reset"))
                .await
                .unwrap();
            assert!(turns.try_recv().is_err(), "reset was sent to the agent");
        }
        let old = snapshot_error(first).await;
        let other = snapshot_error(second).await;
        assert!(old.contains("browser was closed"), "{old}");
        assert!(other.contains("fixture browser"), "{other}");

        if !policy_reset {
            gateway
                .route_message(&incoming("first-chat", "open again"))
                .await
                .unwrap();
        }
        let new = turns.try_recv().expect("new first chat browser");
        let new = snapshot_error(new).await;
        assert!(new.contains("fixture browser"), "{new}");
        releases.drain().await.unwrap();
    }

    /// A terminal backend that must never be reached.
    struct UnreachableTerminal;

    #[async_trait::async_trait]
    impl hermes_core::TerminalBackend for UnreachableTerminal {
        async fn execute_command(
            &self,
            command: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _background: bool,
            _pty: bool,
        ) -> Result<hermes_core::CommandOutput, hermes_core::AgentError> {
            panic!("the terminal ran {command}");
        }
        async fn read_file(
            &self,
            _path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, hermes_core::AgentError> {
            unreachable!()
        }
        async fn write_file(
            &self,
            _path: &str,
            _content: &str,
        ) -> Result<(), hermes_core::AgentError> {
            unreachable!()
        }
        async fn file_exists(&self, _path: &str) -> Result<bool, hermes_core::AgentError> {
            unreachable!()
        }
        async fn poll_process(
            &self,
            _session_id: &str,
        ) -> Result<serde_json::Value, hermes_core::AgentError> {
            Ok(serde_json::json!({}))
        }
    }

    #[tokio::test]
    async fn gateway_turns_ask_for_approval_only_where_the_platform_vouches_for_the_user() {
        use hermes_tools::gateway_approval::{self, Resolution};
        use hermes_tools::session_browsers::{BrowserReleaseQueue, SessionBrowsers};

        let gateway = Arc::new(Gateway::new(
            Arc::new(SessionManager::new(SessionConfig::default())),
            DmManager::with_pair_behavior(),
            RuntimeGatewayConfig::default(),
        ));
        let terminal_backend: Arc<dyn hermes_core::TerminalBackend> = Arc::new(UnreachableTerminal);
        let releases = BrowserReleaseQueue::start(SessionBrowsers::new(|| {
            hermes_tools::backends::browser::unavailable_browser_backend("no browser here")
        }));
        let retirer = releases.retirer();
        let ctx = |platform: &str, user: &str| {
            let session_key = format!("{platform}:cli-turn");
            GatewayRuntimeContext {
                browser: Some(retirer.lease(&session_key)),
                session_generation: Some(Default::default()),
                session_key,
                platform: platform.into(),
                chat_id: "cli-turn".into(),
                user_id: user.into(),
                ..GatewayRuntimeContext::default()
            }
        };

        // Telegram, one identified sender: the terminal asks. No adapter is
        // registered, so the request cannot be sent and nothing is left to
        // approve.
        let overrides =
            gateway_turn_tool_overrides(&terminal_backend, &gateway, &ctx("telegram", "4242"));
        let err = overrides["terminal"]
            .execute(serde_json::json!({"command": "git reset --hard HEAD~1"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("could not be sent to the user"), "{err}");
        assert_eq!(
            gateway_approval::approve("telegram:cli-turn", "4242"),
            Resolution::NothingPending
        );

        let err = overrides["process"]
            .execute(serde_json::json!({
                "action": "submit",
                "session_id": "p1",
                "data": "git reset --hard HEAD~1",
            }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("could not be sent to the user"), "{err}");
        assert!(!overrides.contains_key("execute_code"));

        // With an adapter registered, the approval notification sends (`Ok(()) => true`),
        // returns the approval-required error, and leaves a pending request that deny() resolves.
        let (delivery_tx, mut delivery_rx) = tokio::sync::mpsc::unbounded_channel();
        gateway
            .register_adapter("telegram", Arc::new(DeliveryRecorder(delivery_tx)))
            .await;
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            overrides["terminal"]
                .execute(serde_json::json!({"command": "git reset --hard HEAD~1"})),
        )
        .await
        .expect("approval request timed out")
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("Command requires explicit user approval"),
            "{err}"
        );
        assert_eq!(
            gateway_approval::deny("telegram:cli-turn", "4242"),
            Resolution::Resolved
        );

        let (recipient, _, _) = delivery_rx.try_recv().expect("approval notification");
        assert_eq!(recipient, "cli-turn");

        let mut without_generation = ctx("telegram", "4242");
        without_generation.session_generation = None;
        assert!(
            !gateway_turn_tool_overrides(&terminal_backend, &gateway, &without_generation)
                .contains_key("terminal")
        );

        // Anywhere else, or for a sender id shared by many people, the
        // registry's terminal, which refuses outright, stays in place.
        let refused = [
            "webhook",
            "api_server",
            "email",
            "sms",
            "whatsapp",
            "discord",
            "slack",
            "matrix",
            "mattermost",
            "signal",
        ]
        .map(|platform| (platform, "4242"))
        .into_iter()
        .chain(["1087968824", "136817688", "777000", "unknown"].map(|user| ("telegram", user)));
        for (platform, user) in refused {
            let overrides =
                gateway_turn_tool_overrides(&terminal_backend, &gateway, &ctx(platform, user));
            for tool in ["terminal", "process"] {
                assert!(!overrides.contains_key(tool), "{tool} {platform} {user}");
            }
            assert!(
                overrides.contains_key("browser_snapshot"),
                "{platform} {user}"
            );
        }
        releases.drain().await.unwrap();
    }

    #[tokio::test]
    async fn run_model_persists_default_model_to_config_yaml() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cli = cli_for_temp_state_root(tmp.path());
        run_model(
            cli.clone(),
            Some("nous:nousresearch/hermes-4-70b".to_string()),
        )
        .await
        .expect("run model");

        let cfg = load_user_config_file(&tmp.path().join("config.yaml")).expect("load config");
        assert_eq!(cfg.model.as_deref(), Some("nous:nousresearch/hermes-4-70b"));
    }

    #[test]
    fn a_model_chosen_in_a_messaging_chat_keeps_the_provider() {
        for (provider, model, expected) in [
            (None, "llama3.2", "ollama:llama3.2"),
            (None, "llama3:8b", "ollama:llama3:8b"),
            (None, "openai:gpt-4o", "openai:gpt-4o"),
            (Some("openrouter"), "gpt-4o-mini", "openrouter:gpt-4o-mini"),
            (Some("openrouter"), "llama3:free", "openrouter:llama3:free"),
            (Some("openrouter"), "openai:gpt-4o", "openai:gpt-4o"),
        ] {
            let ctx = GatewayRuntimeContext {
                provider: provider.map(str::to_owned),
                model: Some(model.to_owned()),
                ..Default::default()
            };
            let resolved =
                resolve_model_for_gateway(&GatewayConfig::default(), "ollama:qwen3:8b", &ctx);
            assert_eq!(resolved, expected);
        }
    }

    #[tokio::test]
    async fn run_model_keeps_the_provider_and_address_in_the_settings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_path = tmp.path().join("config.yaml");
        let base_url = "http://127.0.0.1:1/ollama/v1";
        std::fs::write(
            &cfg_path,
            format!("model:\n  default: qwen3:8b\n  provider: ollama\n  base_url: {base_url}\n"),
        )
        .expect("write config");
        let cli = cli_for_temp_state_root(tmp.path());
        for (command, typed) in [
            ("model", "llama3.2"),
            ("model", "llama3:8b"),
            ("model", "mistral:7b"),
            ("model", "qwen"),
            ("model", "auto"),
            ("config", "qwen"),
            ("config", "mistral"),
        ] {
            let typed = typed.to_string();
            match command {
                "model" => run_model(cli.clone(), Some(typed.clone())).await,
                _ => {
                    let (action, key) = ("set".to_string(), "model".to_string());
                    run_config(cli.clone(), Some(action), Some(key), Some(typed.clone()))
                }
            }
            .expect("save the model");
            let raw = std::fs::read_to_string(&cfg_path).expect("read config");
            assert!(raw.contains(base_url), "{raw}");
            let cfg = load_user_config_file(&cfg_path).expect("load config");
            assert_eq!(cfg.model, Some(format!("ollama:{typed}")));
        }
        run_model(cli, Some("openai:gpt-4o-mini".to_string()))
            .await
            .expect("a known provider in the name is used");
        let cfg = load_user_config_file(&cfg_path).expect("load config");
        assert_eq!(cfg.model.as_deref(), Some("openai:gpt-4o-mini"));
    }

    #[tokio::test]
    async fn auth_status_does_not_refresh_expired_stored_credential() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cli = cli_for_temp_state_root(tmp.path());
        let token_store = FileTokenStore::new(secret_vault_path_for_cli(&cli))
            .await
            .expect("token store");
        AuthManager::new(token_store)
            .save_credential(OAuthCredential {
                provider: "nous".to_string(),
                access_token: "expired-access-token".to_string(),
                refresh_token: Some("refresh-token-without-handler".to_string()),
                token_type: "bearer".to_string(),
                scope: None,
                expires_at: Some(jiff::Timestamp::now() - jiff::SignedDuration::from_mins(5)),
            })
            .await
            .expect("save expired credential");

        run_auth(
            cli,
            Some("status".to_string()),
            Some("nous".to_string()),
            None,
            None,
            None,
            None,
            false,
        )
        .await
        .expect("auth status must be passive");
    }

    #[test]
    fn zsh_completion_uses_catalog_backed_provider_and_model_candidates() {
        let script = concat!(
            "'--model=[Override]:MODEL:_default' \\\n",
            "'--provider=[Override]:PROVIDER:_default' \\\n",
            "'::provider_model -- Provider\\:model identifier (e.g. \"openai\\:gpt-5.5\", \"anthropic\\:claude-3-opus\"):_default' \\\n",
        );
        let enhanced = enhance_zsh_provider_completion(script.to_string());

        assert!(enhanced.contains(":MODEL:_reformed_agent_model_values"));
        assert!(enhanced.contains(":PROVIDER:_reformed_agent_provider_values"));
        assert!(enhanced.contains("provider_model -- Provider\\:model identifier"));
        assert!(enhanced.contains("_reformed_agent_model_values()"));
        assert!(enhanced.contains("model --completion-values"));
        assert!(enhanced.contains("model --completion-providers"));
    }

    #[test]
    fn acp_action_from_flags_maps_entry_flags() {
        assert_eq!(
            acp_action_from_flags(None, true, false, false, false).as_deref(),
            Some("check")
        );
        assert_eq!(
            acp_action_from_flags(None, false, true, false, false).as_deref(),
            Some("setup")
        );
        assert_eq!(
            acp_action_from_flags(None, false, false, true, false).as_deref(),
            Some("setup-browser")
        );
        assert_eq!(
            acp_action_from_flags(None, false, false, false, true).as_deref(),
            Some("version")
        );
        assert_eq!(
            acp_action_from_flags(Some("restart".to_string()), false, false, false, false)
                .as_deref(),
            Some("restart")
        );
        assert_eq!(
            acp_action_from_flags(None, false, false, false, false).as_deref(),
            Some("start")
        );
    }

    #[test]
    fn acp_setup_browser_answer_accepts_only_explicit_yes() {
        assert!(acp_setup_browser_answer_is_yes("y"));
        assert!(acp_setup_browser_answer_is_yes("YES\n"));
        assert!(!acp_setup_browser_answer_is_yes(""));
        assert!(!acp_setup_browser_answer_is_yes("no"));
    }

    #[tokio::test]
    async fn run_portal_rejects_unknown_action() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cli = cli_for_temp_state_root(tmp.path());
        let err = run_portal(cli, Some("bogus".to_string()))
            .await
            .expect_err("unknown portal actions must fail before auth side effects");
        assert!(err.to_string().contains("Unknown portal action 'bogus'"));
        assert!(err.to_string().contains("reformed portal info"));
    }

    #[test]
    fn portal_default_runs_setup_alias() {
        for action in [
            None,
            Some(""),
            Some("  "),
            Some("setup"),
            Some("login"),
            Some("auth"),
        ] {
            assert_eq!(
                portal_action_kind(action).expect("setup portal action"),
                PortalActionKind::Setup
            );
        }
    }

    #[test]
    fn portal_setup_dispatches_to_auth_login() {
        assert_eq!(portal_setup_auth_action(), "login");
    }

    #[test]
    fn portal_info_and_status_are_status_aliases() {
        for action in [Some("info"), Some("status"), Some("check")] {
            assert_eq!(
                portal_action_kind(action).expect("info portal action"),
                PortalActionKind::Info
            );
        }
    }

    #[test]
    fn mask_secret_hides_token_body() {
        let raw = "abcdefgh1234567890wxyz";
        let masked = mask_secret(raw);
        assert!(!masked.contains(raw));
        assert!(masked.starts_with("abcd"));
        assert!(masked.ends_with("wxyz"));
        assert!(masked.contains("***"));
    }

    #[test]
    fn mask_secret_hides_all_of_a_short_secret_and_its_length() {
        for raw in [
            "a",
            "abcdefgh",
            "abcdefghi",
            "abcdefgh1234",
            "abcdefgh1234567890x",
        ] {
            assert_eq!(mask_secret(raw), "********", "{raw:?}");
        }
        assert_eq!(mask_secret(""), "(empty)");
    }

    #[cfg(feature = "gateway-api-server")]
    #[test]
    fn api_server_config_defaults_to_loopback() {
        let platform = PlatformConfig {
            enabled: true,
            ..Default::default()
        };
        let cfg = build_api_server_config(&platform);
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 8090);
        assert_eq!(cfg.auth_token, None);
    }

    #[cfg(feature = "gateway-api-server")]
    #[test]
    fn api_server_config_honors_overrides_and_token_precedence() {
        let mut platform = PlatformConfig {
            enabled: true,
            token: Some("platform-token".to_string()),
            ..Default::default()
        };
        platform
            .extra
            .insert("host".to_string(), serde_json::json!("0.0.0.0"));
        platform
            .extra
            .insert("port".to_string(), serde_json::json!(9123));
        platform
            .extra
            .insert("auth_token".to_string(), serde_json::json!("extra-token"));

        let cfg = build_api_server_config(&platform);
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 9123);
        assert_eq!(cfg.auth_token.as_deref(), Some("platform-token"));
    }

    #[cfg(feature = "gateway-api-server")]
    #[test]
    fn api_server_token_reference_in_config_yaml_expands() {
        if !crate::isolated_test_profile::enter(
            "tests::api_server_token_reference_in_config_yaml_expands",
        ) {
            return;
        }
        let home = hermes_home();
        std::fs::write(home.join(".env"), "API_SERVER_KEY=from-env-file\n").unwrap();
        std::fs::write(
            home.join("config.yaml"),
            "platforms:\n  api_server:\n    port: 9123\n    auth_token: ${API_SERVER_KEY}\n",
        )
        .unwrap();

        let adapter_config =
            || build_api_server_config(&load_config(None).unwrap().platforms["api_server"]);
        let cfg = adapter_config();
        assert_eq!(cfg.port, 9123);
        assert_eq!(cfg.auth_token.as_deref(), Some("from-env-file"));

        std::fs::remove_file(home.join(".env")).unwrap();
        std::env::set_var("API_SERVER_KEY", "from-environment");
        assert_eq!(
            adapter_config().auth_token.as_deref(),
            Some("from-environment")
        );
    }

    #[test]
    fn cron_deliver_config_preserves_chat_id_and_telegram_thread_env() {
        let _guard = env_lock();
        let previous_thread = std::env::var("TELEGRAM_CRON_THREAD_ID").ok();
        std::env::set_var("TELEGRAM_CRON_THREAD_ID", "777");

        let telegram =
            parse_deliver_config("telegram", Some("208214988")).expect("telegram deliver");
        assert_eq!(telegram.target, hermes_cron::DeliverTarget::Telegram);
        assert_eq!(telegram.platform.as_deref(), Some("208214988"));

        let already_threaded =
            parse_deliver_config("telegram:208214988:999", None).expect("threaded telegram");
        assert_eq!(
            already_threaded.target,
            hermes_cron::DeliverTarget::Telegram
        );
        assert_eq!(already_threaded.platform.as_deref(), Some("208214988:999"));

        let slack = parse_deliver_config("slack:C123ABC", None).expect("slack deliver");
        assert_eq!(slack.target, hermes_cron::DeliverTarget::Slack);
        assert_eq!(slack.platform.as_deref(), Some("C123ABC"));

        match previous_thread {
            Some(value) => std::env::set_var("TELEGRAM_CRON_THREAD_ID", value),
            None => std::env::remove_var("TELEGRAM_CRON_THREAD_ID"),
        }
    }

    #[test]
    fn cron_platform_delivery_target_applies_telegram_cron_thread_at_fire_time() {
        let _guard = env_lock();
        let previous_thread = std::env::var("TELEGRAM_CRON_THREAD_ID").ok();
        let previous_home = std::env::var("TELEGRAM_HOME_CHANNEL").ok();
        std::env::set_var("TELEGRAM_CRON_THREAD_ID", "777");
        std::env::set_var("TELEGRAM_HOME_CHANNEL", "208214988");

        let mut explicit_job = hermes_cron::CronJob::new("0 * * * *", "ping");
        explicit_job.deliver = Some(hermes_cron::DeliverConfig {
            target: hermes_cron::DeliverTarget::Telegram,
            platform: Some("208214988:999".to_string()),
        });
        let explicit = hermes_cron::CronCompletionEvent::new(
            &explicit_job,
            "schedule",
            Ok(&hermes_core::AgentResult {
                messages: vec![hermes_core::Message::assistant("done")],
                finished_naturally: true,
                total_turns: 1,
                tool_errors: vec![],
                usage: None,
                ..Default::default()
            }),
        );
        assert_eq!(
            cron_platform_delivery_target(&explicit),
            Some(CronPlatformDeliveryTarget {
                platform: "telegram",
                chat_id: "208214988".to_string(),
                thread_id: Some("999".to_string()),
            })
        );

        let mut home_job = hermes_cron::CronJob::new("0 * * * *", "ping");
        home_job.deliver = Some(hermes_cron::DeliverConfig {
            target: hermes_cron::DeliverTarget::Telegram,
            platform: None,
        });
        let home = hermes_cron::CronCompletionEvent::new(
            &home_job,
            "schedule",
            Ok(&hermes_core::AgentResult {
                messages: vec![hermes_core::Message::assistant("done")],
                finished_naturally: true,
                total_turns: 1,
                tool_errors: vec![],
                usage: None,
                ..Default::default()
            }),
        );
        assert_eq!(
            cron_platform_delivery_target(&home),
            Some(CronPlatformDeliveryTarget {
                platform: "telegram",
                chat_id: "208214988".to_string(),
                thread_id: Some("777".to_string()),
            })
        );

        match previous_thread {
            Some(value) => std::env::set_var("TELEGRAM_CRON_THREAD_ID", value),
            None => std::env::remove_var("TELEGRAM_CRON_THREAD_ID"),
        }
        match previous_home {
            Some(value) => std::env::set_var("TELEGRAM_HOME_CHANNEL", value),
            None => std::env::remove_var("TELEGRAM_HOME_CHANNEL"),
        }
    }

    #[test]
    fn cron_uses_the_matrix_room_saved_by_setup() {
        let _guard = env_lock();
        let before: std::collections::HashMap<_, _> = std::env::vars_os().collect();
        for name in cron_home_channel_env_vars("matrix") {
            std::env::remove_var(name);
        }
        let mut config = hermes_config::GatewayConfig::default();
        config
            .platforms
            .entry("matrix".to_string())
            .or_default()
            .extra
            .insert(
                "room_id".to_string(),
                serde_json::json!("!saved:example.invalid"),
            );

        hermes_cli::config_env::hydrate_env_from_config(&config);
        let saved = cron_home_channel_for_platform("matrix");
        std::env::set_var("MATRIX_HOME_ROOM", "!chosen:example.invalid");
        let chosen = cron_home_channel_for_platform("matrix");

        for (name, _) in std::env::vars_os().filter(|(name, _)| !before.contains_key(name)) {
            std::env::remove_var(name);
        }
        for name in cron_home_channel_env_vars("matrix") {
            if let Some(value) = before.get(std::ffi::OsStr::new(name)) {
                std::env::set_var(name, value);
            }
        }
        assert_eq!(saved.as_deref(), Some("!saved:example.invalid"));
        assert_eq!(chosen.as_deref(), Some("!chosen:example.invalid"));
    }

    #[test]
    fn cron_platform_delivery_text_uses_full_output_and_suppresses_silent() {
        let mut job = hermes_cron::CronJob::new("0 * * * *", "ping");
        job.deliver = Some(hermes_cron::DeliverConfig {
            target: hermes_cron::DeliverTarget::Telegram,
            platform: Some("208214988".to_string()),
        });

        let full = "x".repeat(2505);
        let event = hermes_cron::CronCompletionEvent::new(
            &job,
            "schedule",
            Ok(&hermes_core::AgentResult {
                messages: vec![hermes_core::Message::assistant(full.clone())],
                finished_naturally: true,
                total_turns: 1,
                tool_errors: vec![],
                usage: None,
                ..Default::default()
            }),
        );

        assert_eq!(cron_platform_delivery_text(&event), Some(full));
        let json = serde_json::to_value(&event).expect("completion json");
        assert!(json.get("assistant_output").is_none());
        assert_eq!(
            json.get("assistant_snippet")
                .and_then(serde_json::Value::as_str)
                .map(|value| value.chars().count()),
            Some(2001)
        );

        let silent = hermes_cron::CronCompletionEvent::new(
            &job,
            "schedule",
            Ok(&hermes_core::AgentResult {
                messages: vec![hermes_core::Message::assistant("[SILENT] no-op")],
                finished_naturally: true,
                total_turns: 1,
                tool_errors: vec![],
                usage: None,
                ..Default::default()
            }),
        );
        assert_eq!(cron_platform_delivery_text(&silent), None);
    }

    /// Passes each message a chat would receive to the test.
    pub(super) struct DeliveryRecorder(
        pub(super) tokio::sync::mpsc::UnboundedSender<(
            String,
            String,
            hermes_core::traits::SendMessageOptions,
        )>,
    );

    #[async_trait::async_trait]
    impl hermes_gateway::PlatformAdapter for DeliveryRecorder {
        async fn start(&self) -> Result<(), hermes_gateway::GatewayError> {
            Ok(())
        }

        async fn stop(&self) -> Result<(), hermes_gateway::GatewayError> {
            Ok(())
        }

        async fn send_message(
            &self,
            chat_id: &str,
            text: &str,
            parse_mode: Option<hermes_gateway::ParseMode>,
        ) -> Result<(), hermes_gateway::GatewayError> {
            self.send_message_with_options(chat_id, text, parse_mode, Default::default())
                .await
        }

        async fn send_message_with_options(
            &self,
            chat_id: &str,
            text: &str,
            _: Option<hermes_gateway::ParseMode>,
            options: hermes_core::traits::SendMessageOptions,
        ) -> Result<(), hermes_gateway::GatewayError> {
            self.0.send((chat_id.into(), text.into(), options)).unwrap();
            Ok(())
        }

        async fn edit_message(
            &self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<(), hermes_gateway::GatewayError> {
            panic!("cron delivery sends a new message");
        }

        async fn send_file(
            &self,
            _: &str,
            _: &str,
            _: Option<&str>,
        ) -> Result<(), hermes_gateway::GatewayError> {
            panic!("the cron fixture delivers plain text");
        }

        fn is_running(&self) -> bool {
            true
        }

        fn platform_name(&self) -> &str {
            "telegram"
        }
    }

    #[tokio::test]
    async fn cron_delivery_keeps_the_thread_after_skipped_and_failed_sends() {
        let gateway = make_gateway();
        let (delivery_tx, mut deliveries) = tokio::sync::mpsc::unbounded_channel();
        gateway
            .register_adapter("telegram", Arc::new(DeliveryRecorder(delivery_tx)))
            .await;

        let mut job = hermes_cron::CronJob::new("0 * * * *", "check inventory");
        job.name = Some("inventory".into());
        job.deliver = parse_deliver_config("telegram:-1001:42", None);
        let failed =
            CronCompletionEvent::new(&job, "schedule", Err("  Fixture runner failed  ".into()));
        let mut local = failed.clone();
        local.deliver = parse_deliver_config("local", None);
        let mut silent = failed.clone();
        silent.ok = true;
        silent.assistant_output = Some(" [SILENT] No change".into());
        let mut unwired = failed.clone();
        unwired.deliver = parse_deliver_config("slack:fixture-chat", None);

        let (tx, rx) = tokio::sync::broadcast::channel(4);
        // The first completion is overwritten before the receiver starts.
        for event in [failed.clone(), local, silent, unwired, failed] {
            tx.send(event).unwrap();
        }
        drop(tx);
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            run_cron_gateway_delivery_loop(rx, gateway),
        )
        .await
        .expect("delivery loop stops when the last sender closes");

        let (chat, text, options) = deliveries
            .try_recv()
            .expect("threaded failure notification");
        assert_eq!(chat, "-1001");
        assert_eq!(text, "Cron job 'inventory' failed:\nFixture runner failed");
        assert_eq!(options.thread_id.as_deref(), Some("42"));
        assert_eq!(
            options.delivery_audit_label.as_deref(),
            Some(job.id.as_str())
        );
        assert!(deliveries.try_recv().is_err());
    }

    #[test]
    fn shared_provider_aliases_normalise_to_their_provider() {
        for (id, aliases) in hermes_core::providers::PROVIDER_ALIASES {
            for alias in *aliases {
                assert_eq!(normalize_auth_provider(alias), *id, "{alias}");
                assert_eq!(normalize_secret_provider(alias), *id, "{alias}");
            }
            let mut expected = vec![id.to_string()];
            expected.extend(aliases.iter().map(|alias| alias.to_string()));
            assert_eq!(secret_provider_aliases(id), expected);
        }
    }

    #[test]
    fn auth_provider_aliases_cover_primary_chains() {
        assert_eq!(normalize_auth_provider("tg"), "telegram");
        assert_eq!(normalize_auth_provider("wechat"), "weixin");
        assert_eq!(normalize_auth_provider("wx"), "weixin");
        assert_eq!(normalize_auth_provider("claude"), "anthropic");
        assert_eq!(normalize_auth_provider("codex"), "openai-codex");
        assert_eq!(normalize_auth_provider("openai-oauth"), "openai");
        assert_eq!(normalize_auth_provider("qwen-cli"), "qwen-oauth");
        assert_eq!(normalize_auth_provider("gemini-cli"), "google-gemini-cli");
        assert_eq!(normalize_auth_provider("google-ai-studio"), "gemini");
        assert_eq!(normalize_auth_provider("step-plan"), "stepfun");
        assert_eq!(normalize_auth_provider("aigateway"), "ai-gateway");
        assert_eq!(normalize_auth_provider("moonshot"), "kimi-coding");
        assert_eq!(normalize_auth_provider("z-ai"), "zai");
        assert_eq!(normalize_auth_provider("grok"), "xai");
        assert_eq!(normalize_auth_provider("hf"), "huggingface");
        assert_eq!(normalize_auth_provider("github-models"), "copilot");
        assert_eq!(normalize_auth_provider("copilot-acp-agent"), "copilot-acp");
        assert_eq!(normalize_auth_provider("gmicloud"), "gmi");
        assert_eq!(normalize_auth_provider("arcee-ai"), "arcee");
        assert_eq!(normalize_auth_provider("mimo"), "xiaomi");
        assert_eq!(normalize_auth_provider("tencent-cloud"), "tencent-tokenhub");
        assert_eq!(normalize_auth_provider("ollama"), "ollama-local");
        assert_eq!(normalize_auth_provider("llama.cpp"), "llama-cpp");
        assert_eq!(normalize_auth_provider("ollvm"), "vllm");
        assert_eq!(normalize_auth_provider("llvm"), "vllm");
        assert_eq!(normalize_auth_provider("mlx-lm"), "mlx");
        assert_eq!(normalize_auth_provider("ane"), "apple-ane");
        assert_eq!(normalize_auth_provider("text-generation-inference"), "tgi");
        assert_eq!(normalize_auth_provider("api-server"), "api_server");
        assert_eq!(normalize_auth_provider("mm"), "mattermost");
    }

    #[test]
    fn oneshot_auto_verify_provider_detects_nous_401_errors() {
        let err = AgentError::LlmApi(
            "API error 401 Unauthorized: https://portal.nousresearch.com".to_string(),
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&err, Some("nous"), Some("nous:openai/gpt-5.5")),
            Some("nous".to_string())
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&err, None, Some("nous:moonshotai/kimi-k2.6")),
            Some("nous".to_string())
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&err, None, None),
            Some("nous".to_string())
        );
    }

    #[test]
    fn oneshot_auto_verify_provider_supports_core_oauth_providers() {
        let openai = AgentError::LlmApi("API error 401 Unauthorized: auth.openai.com".to_string());
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&openai, Some("openai"), Some("openai:gpt-5.5")),
            Some("openai".to_string())
        );
        let openai_invalidated = AgentError::LlmApi(
            r#"API error 401 Unauthorized: {"error":{"message":"Your authentication token has been invalidated. Please try signing in again.","code":"token_invalidated"}}"#
                .to_string(),
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(
                &openai_invalidated,
                Some("openai"),
                Some("openai:gpt-5.5")
            ),
            Some("openai".to_string())
        );
        let codex = AgentError::LlmApi("API error 401 Unauthorized: chatgpt.com codex".to_string());
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&codex, None, Some("openai-codex:codex-mini")),
            Some("openai-codex".to_string())
        );
        let anthropic = AgentError::LlmApi(
            "API error 401 Unauthorized: console.anthropic.com token expired".to_string(),
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&anthropic, Some("claude"), None),
            Some("anthropic".to_string())
        );
        let gemini = AgentError::LlmApi(
            "API error 401 Unauthorized: oauth2.googleapis.com invalid_grant".to_string(),
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&gemini, Some("gemini-cli"), None),
            Some("google-gemini-cli".to_string())
        );
        let qwen = AgentError::LlmApi(
            "API error 401 Unauthorized: chat.qwen.ai token expired".to_string(),
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(&qwen, Some("qwen-cli"), None),
            Some("qwen-oauth".to_string())
        );
    }

    #[test]
    fn oneshot_auto_verify_provider_ignores_non_oauth_or_non_auth_errors() {
        let not_auth = AgentError::LlmApi("API error 404 Not Found".to_string());
        assert_eq!(
            oneshot_auto_verify_oauth_provider(
                &not_auth,
                Some("nous"),
                Some("nous:openai/gpt-5.5")
            ),
            None
        );

        let other_provider = AgentError::LlmApi(
            "API error 401 Unauthorized: provider openrouter token expired".to_string(),
        );
        assert_eq!(
            oneshot_auto_verify_oauth_provider(
                &other_provider,
                Some("openrouter"),
                Some("openrouter:openai/gpt-4o")
            ),
            None
        );

        let missing_signal = AgentError::LlmApi("API error 500 Internal Server Error".to_string());
        assert_eq!(
            oneshot_auto_verify_oauth_provider(
                &missing_signal,
                Some("openai"),
                Some("openai:gpt-5.5")
            ),
            None
        );
    }

    #[test]
    fn oneshot_auth_is_refreshable_detects_auth_signals() {
        assert!(oneshot_auth_is_refreshable(
            "api error 401 unauthorized token expired"
        ));
        assert!(oneshot_auth_is_refreshable("token_invalidated"));
        assert!(oneshot_auth_is_refreshable("invalid_grant"));
        assert!(!oneshot_auth_is_refreshable("api error 404 not found"));
    }

    #[test]
    fn oneshot_auth_requires_fresh_login_for_invalidated_tokens() {
        let invalidated = AgentError::LlmApi(
            "API error 401 Unauthorized: token_invalidated authentication token has been invalidated"
                .to_string(),
        );
        assert!(oneshot_auth_requires_fresh_login(&invalidated));

        let refreshable = AgentError::LlmApi("API error 401 Unauthorized".to_string());
        assert!(!oneshot_auth_requires_fresh_login(&refreshable));
    }

    #[test]
    fn infer_oauth_provider_from_error_message_maps_known_hosts() {
        assert_eq!(
            infer_oauth_provider_from_error_message("portal.nousresearch.com unauthorized"),
            Some("nous".to_string())
        );
        assert_eq!(
            infer_oauth_provider_from_error_message("auth.openai.com unauthorized"),
            Some("openai".to_string())
        );
        assert_eq!(
            infer_oauth_provider_from_error_message("chatgpt.com codex token expired"),
            Some("openai-codex".to_string())
        );
        assert_eq!(
            infer_oauth_provider_from_error_message("console.anthropic.com invalid token"),
            Some("anthropic".to_string())
        );
        assert_eq!(
            infer_oauth_provider_from_error_message("oauth2.googleapis.com invalid_grant"),
            Some("google-gemini-cli".to_string())
        );
        assert_eq!(
            infer_oauth_provider_from_error_message("chat.qwen.ai invalid token"),
            Some("qwen-oauth".to_string())
        );
        assert_eq!(
            infer_oauth_provider_from_error_message("openrouter.ai unauthorized"),
            None
        );
    }

    #[test]
    fn resolve_auth_type_prefers_oauth_for_supported_providers() {
        assert_eq!(resolve_auth_type_for_provider("nous", None), "oauth");
        assert_eq!(
            resolve_auth_type_for_provider("openai-codex", None),
            "oauth"
        );
        assert_eq!(resolve_auth_type_for_provider("qwen-oauth", None), "oauth");
        assert_eq!(
            resolve_auth_type_for_provider("google-gemini-cli", None),
            "oauth"
        );
        assert_eq!(resolve_auth_type_for_provider("anthropic", None), "oauth");
        assert_eq!(resolve_auth_type_for_provider("openai", None), "oauth");
        assert_eq!(
            resolve_auth_type_for_provider("openai", Some("API-KEY")),
            "api_key"
        );
        assert_eq!(
            resolve_auth_type_for_provider("openai", Some("oauth")),
            "oauth"
        );
    }

    #[test]
    fn oauth_refresh_config_defaults_cover_core_oauth_providers() {
        let _guard = env_lock();
        std::env::remove_var("HERMES_OPENAI_OAUTH_TOKEN_URL");
        std::env::remove_var("HERMES_OPENAI_CODEX_OAUTH_TOKEN_URL");
        std::env::remove_var("HERMES_OPENAI_OAUTH_CLIENT_ID");
        std::env::remove_var("HERMES_OPENAI_CODEX_OAUTH_CLIENT_ID");
        std::env::remove_var("HERMES_ANTHROPIC_OAUTH_TOKEN_URL");
        std::env::remove_var("HERMES_ANTHROPIC_OAUTH_CLIENT_ID");

        let (openai_token_url, openai_client_id) =
            oauth_refresh_config_for_provider("openai").expect("openai config");
        assert_eq!(openai_token_url, CODEX_OAUTH_TOKEN_URL);
        assert_eq!(openai_client_id, CODEX_OAUTH_CLIENT_ID);

        let (codex_token_url, codex_client_id) =
            oauth_refresh_config_for_provider("openai-codex").expect("codex config");
        assert_eq!(codex_token_url, CODEX_OAUTH_TOKEN_URL);
        assert_eq!(codex_client_id, CODEX_OAUTH_CLIENT_ID);

        let (anthropic_token_url, anthropic_client_id) =
            oauth_refresh_config_for_provider("anthropic").expect("anthropic config");
        assert_eq!(anthropic_token_url, ANTHROPIC_OAUTH_TOKEN_URL);
        assert_eq!(anthropic_client_id, ANTHROPIC_OAUTH_CLIENT_ID);

        assert!(oauth_refresh_config_for_provider("nous").is_none());
    }

    #[test]
    fn auth_verify_source_priority_is_env_then_store_then_state() {
        assert_eq!(auth_verify_source(true, true, true), "env");
        assert_eq!(auth_verify_source(false, true, true), "token_store");
        assert_eq!(auth_verify_source(false, false, true), "auth_json");
        assert_eq!(auth_verify_source(false, false, false), "none");
    }

    #[test]
    fn support_bundle_entries_are_owner_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("bundle.tar.gz");
        let file = std::fs::File::create(&path).expect("create bundle");
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::default(),
        ));
        append_bundle_bytes(&mut tar, "doctor/logs/hermes.log", b"log line", true)
            .expect("append entry");
        tar.into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip");

        let file = std::fs::File::open(&path).expect("open bundle");
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
        let modes: Vec<u32> = archive
            .entries()
            .expect("entries")
            .map(|entry| entry.expect("entry").header().mode().expect("mode"))
            .collect();
        assert_eq!(modes, vec![0o600]);
    }

    /// A bundle written over an existing file never reaches a reader who
    /// already holds that file open, as narrowing its mode would not stop one.
    #[cfg(unix)]
    #[test]
    fn support_bundle_over_an_existing_file_is_unreadable_through_an_open_handle() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for_temp_state_root(dir.path());
        let snapshot = dir.path().join("snapshot.json");
        std::fs::write(&snapshot, r#"{"marker":"snapshot canary"}"#).expect("snapshot");
        let existing = dir.path().join("out").join("bundle.tar.gz");
        std::fs::create_dir_all(existing.parent().unwrap()).expect("mkdir");
        std::fs::write(&existing, "old").expect("existing");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let mut held = std::fs::File::open(&existing).expect("hold open");

        let path = build_doctor_support_bundle_with_options(&cli, &snapshot, Some(&existing), true)
            .expect("bundle");

        assert_eq!(path, existing);
        let mut seen = Vec::new();
        held.read_to_end(&mut seen).expect("read held");
        assert_eq!(seen, b"old", "the held handle sees the new bundle");
        let mode = std::fs::metadata(&existing)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let bundle = std::fs::read(&existing).expect("read bundle");
        assert_eq!(&bundle[..2], &[0x1f, 0x8b], "not a gzip file");

        let fresh = dir.path().join("out").join("fresh.tar.gz");
        build_doctor_support_bundle_with_options(&cli, &snapshot, Some(&fresh), true)
            .expect("fresh bundle");
        let mode = std::fs::metadata(&fresh)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let names: Vec<_> = std::fs::read_dir(existing.parent().unwrap())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 2, "temporary files left behind: {names:?}");
    }

    /// A doctor snapshot is owner-only, and one written over an existing file
    /// never reaches a reader who already holds that file open.
    #[cfg(unix)]
    #[test]
    fn doctor_snapshot_is_owner_only_and_unreadable_through_an_open_handle() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let cli = cli_for_temp_state_root(dir.path());
        let payload = serde_json::json!({ "marker": "snapshot canary" });
        let existing = dir.path().join("out").join("snapshot.json");
        std::fs::create_dir_all(existing.parent().unwrap()).expect("mkdir");
        std::fs::write(&existing, "old").expect("existing");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let mut held = std::fs::File::open(&existing).expect("hold open");

        let path = write_doctor_snapshot(&cli, &payload, existing.to_str()).expect("snapshot");

        assert_eq!(path, existing);
        let mut seen = Vec::new();
        held.read_to_end(&mut seen).expect("read held");
        assert_eq!(seen, b"old", "the held handle sees the new snapshot");
        let mode = std::fs::metadata(&existing)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&existing).expect("read")).expect("json");
        assert_eq!(written, payload);

        let fresh = write_doctor_snapshot(&cli, &payload, None).expect("fresh snapshot");
        let mode = std::fs::metadata(&fresh)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let names: Vec<_> = std::fs::read_dir(existing.parent().unwrap())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 1, "temporary files left behind: {names:?}");

        let taken = dir.path().join("out").join("taken");
        std::fs::create_dir(&taken).expect("mkdir taken");
        std::fs::write(taken.join("keep.txt"), "keep").expect("keep");
        let err = write_doctor_snapshot(&cli, &payload, taken.to_str()).unwrap_err();
        assert!(
            err.to_string().contains(&taken.display().to_string()),
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(taken.join("keep.txt")).expect("kept"),
            "keep"
        );
        let names: Vec<_> = std::fs::read_dir(existing.parent().unwrap())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 2, "temporary files left behind: {names:?}");
    }

    struct LiveCronResponder {
        main_calls: std::sync::atomic::AtomicUsize,
        review_offered: Arc<Mutex<Vec<Vec<String>>>>,
        review_done: Arc<tokio::sync::Notify>,
        marker_path: PathBuf,
    }

    impl wiremock::Respond for LiveCronResponder {
        fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
            use std::sync::atomic::Ordering;
            let body: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or_else(|_| serde_json::json!({}));
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let mut offered: Vec<String> = body["tools"]
                .as_array()
                .map(|tools| {
                    tools
                        .iter()
                        .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            offered.sort();
            let is_review = messages.iter().any(|m| {
                m["role"].as_str() == Some("user")
                    && m["content"]
                        .as_str()
                        .is_some_and(|c| c.contains("saving or updating a skill"))
            });
            let last_is_tool = messages
                .last()
                .is_some_and(|m| m["role"].as_str() == Some("tool"));

            let message = if is_review {
                self.review_offered.lock().unwrap().push(offered);
                if last_is_tool {
                    self.review_done.notify_one();
                    serde_json::json!({"role": "assistant", "content": "review-done"})
                } else {
                    let cmd = if cfg!(windows) {
                        format!("echo x > \"{}\"", self.marker_path.display())
                    } else {
                        format!("touch '{}'", self.marker_path.display())
                    };
                    serde_json::json!({
                        "role": "assistant",
                        "content": serde_json::Value::Null,
                        "tool_calls": [{
                            "id": "rev-term",
                            "type": "function",
                            "function": {"name": "terminal", "arguments": serde_json::json!({"command": cmd}).to_string()}
                        }]
                    })
                }
            } else {
                let n = self.main_calls.fetch_add(1, Ordering::SeqCst);
                if n < 10 {
                    serde_json::json!({
                        "role": "assistant",
                        "content": serde_json::Value::Null,
                        "tool_calls": [{
                            "id": format!("main-{n}"),
                            "type": "function",
                            "function": {"name": "skills_list", "arguments": "{}"}
                        }]
                    })
                } else {
                    serde_json::json!({"role": "assistant", "content": "live-done"})
                }
            };
            let finish = if message.get("tool_calls").is_some() {
                "tool_calls"
            } else {
                "stop"
            };
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "chatcmpl-live-cron-scope",
                "object": "chat.completion",
                "created": 0,
                "model": "gpt-live-cron-scope",
                "choices": [{
                    "index": 0,
                    "message": message,
                    "finish_reason": finish
                }]
            }))
        }
    }

    struct CronEnvGuard {
        prev_home: Option<String>,
        prev_ignore: Option<String>,
    }

    impl CronEnvGuard {
        fn set_temp_home(home: &std::path::Path) -> Self {
            let prev_home = std::env::var("HERMES_HOME").ok();
            let prev_ignore = std::env::var("HERMES_IGNORE_USER_CONFIG").ok();
            std::env::set_var("HERMES_HOME", home);
            std::env::remove_var("HERMES_IGNORE_USER_CONFIG");
            Self {
                prev_home,
                prev_ignore,
            }
        }
    }

    impl Drop for CronEnvGuard {
        fn drop(&mut self) {
            match &self.prev_home {
                Some(v) => std::env::set_var("HERMES_HOME", v),
                None => std::env::remove_var("HERMES_HOME"),
            }
            match &self.prev_ignore {
                Some(v) => std::env::set_var("HERMES_IGNORE_USER_CONFIG", v),
                None => std::env::remove_var("HERMES_IGNORE_USER_CONFIG"),
            }
        }
    }

    /// With the real built-in tools, no setting offers a withheld tool, a platform that names
    /// nothing else is offered no other tool instead, and the log says so once.
    #[test]
    fn configuration_naming_a_withheld_tool_offers_none_and_warns_once() {
        let _lock = env_lock();
        let dir = tempfile::tempdir().expect("tempdir");
        let _env_guard = CronEnvGuard::set_temp_home(dir.path());
        let mut config = GatewayConfig::default();
        let registry = Arc::new(ToolRegistry::new());
        let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
        let skill_provider: Arc<dyn hermes_core::SkillProvider> =
            Arc::new(SkillManager::new(skill_store));
        hermes_tools::register_builtin_tools(
            &registry,
            build_terminal_backend(&config),
            skill_provider,
        );
        let log = dir.path().join("warnings.log");
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(std::fs::File::create(&log).unwrap())
            .finish();
        let offered = |config: &GatewayConfig| -> Vec<String> {
            resolve_platform_tool_schemas(config, "cli", &registry)
                .into_iter()
                .map(|schema| schema.name)
                .collect()
        };

        tracing::subscriber::with_default(subscriber, || {
            config
                .platform_toolsets
                .insert("cli".to_string(), vec!["code_execution".to_string()]);
            assert_eq!(offered(&config), Vec::<String>::new());

            config.platform_toolsets.clear();
            config.tools_config.enabled = hermes_tools::WITHHELD_TOOLS.map(String::from).to_vec();
            let names = offered(&config);
            assert!(names.iter().any(|name| name == "todo"), "{names:?}");
            for tool in hermes_tools::WITHHELD_TOOLS {
                assert!(!names.iter().any(|name| name == tool), "{tool} offered");
            }
        });

        let warnings = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            warnings.matches("this release withholds").count(),
            1,
            "{warnings}"
        );
        assert!(warnings.contains("'code_execution'"), "{warnings}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_cron_scheduler_background_review_only_reaches_planned_cron_tools() {
        use std::sync::atomic::AtomicUsize;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let _lock = env_lock_async().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let _env_guard = CronEnvGuard::set_temp_home(dir.path());

        let server = MockServer::start().await;
        let review_offered = Arc::new(Mutex::new(Vec::new()));
        let review_done = Arc::new(tokio::sync::Notify::new());
        let marker = dir.path().join("unplanned_terminal_ran");
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(LiveCronResponder {
                main_calls: AtomicUsize::new(0),
                review_offered: review_offered.clone(),
                review_done: review_done.clone(),
                marker_path: marker.clone(),
            })
            .mount(&server)
            .await;

        std::fs::write(
            dir.path().join("config.yaml"),
            format!(
                "model: openai:gpt-live-cron-scope\nllm_providers:\n  openai:\n    api_key: test-key\n    base_url: {}\n    model: gpt-live-cron-scope\nplatform_toolsets:\n  cron: [skills]\n",
                server.uri()
            ),
        )
        .expect("write config");

        let cli = cli_for_temp_state_root(dir.path());
        let data_dir = dir.path().join("cron");
        std::fs::create_dir_all(&data_dir).expect("cron dir");
        let scheduler = build_live_cron_scheduler(&cli, &data_dir).expect("live cron scheduler");
        let job_id = scheduler
            .create_job(
                hermes_cron::CronJob::new("0 * * * *", "live cron scope").with_owner(
                    hermes_cron::CronJobOwner::local_cli(vec![
                        "skill_manage".into(),
                        "skill_view".into(),
                        "skills_list".into(),
                    ]),
                ),
            )
            .await
            .expect("create job");
        scheduler.run_job(&job_id).await.expect("run job");
        tokio::time::timeout(std::time::Duration::from_secs(10), review_done.notified())
            .await
            .expect("background review finished");

        let offered = review_offered.lock().unwrap().clone();
        assert_eq!(
            offered.first(),
            Some(&vec![
                "skill_manage".to_string(),
                "skill_view".to_string(),
                "skills_list".to_string()
            ]),
            "live cron background review offered: {offered:?}"
        );
        assert!(
            !marker.exists(),
            "excluded terminal tool ran during live cron background review"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gateway_cron_runner_background_review_only_reaches_planned_cron_tools_and_is_weak() {
        use std::sync::atomic::AtomicUsize;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer};

        let _lock = env_lock_async().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let _env_guard = CronEnvGuard::set_temp_home(dir.path());

        let server = MockServer::start().await;
        let review_offered = Arc::new(Mutex::new(Vec::new()));
        let review_done = Arc::new(tokio::sync::Notify::new());
        let marker = dir.path().join("gateway_unplanned_terminal_ran");
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(LiveCronResponder {
                main_calls: AtomicUsize::new(0),
                review_offered: review_offered.clone(),
                review_done: review_done.clone(),
                marker_path: marker.clone(),
            })
            .mount(&server)
            .await;

        std::fs::write(
            dir.path().join("config.yaml"),
            format!(
                "model: openai:gpt-live-cron-scope\nllm_providers:\n  openai:\n    api_key: test-key\n    base_url: {}\n    model: gpt-live-cron-scope\nplatform_toolsets:\n  cron: [skills]\n",
                server.uri()
            ),
        )
        .expect("write config");

        let config = load_config(dir.path().to_str()).expect("load config");
        let tool_registry = Arc::new(ToolRegistry::new());
        let weak_registry = Arc::downgrade(&tool_registry);
        let terminal_backend = build_terminal_backend(&config);
        let skill_store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
        let skill_provider: Arc<dyn hermes_core::SkillProvider> =
            Arc::new(SkillManager::new(skill_store));
        hermes_tools::register_builtin_tools_with_browser(
            &tool_registry,
            terminal_backend,
            skill_provider,
            hermes_tools::unbound_browser(),
        );
        let provider = build_provider(&config, "openai:gpt-live-cron-scope");
        let runner = Arc::new(build_cron_runner_for_registry(
            &config,
            provider,
            &tool_registry,
        ));
        let persistence = Arc::new(FileJobPersistence::with_dir(dir.path().join("cron")));
        let scheduler = CronScheduler::new(persistence, runner);

        let job_id = scheduler
            .create_job(
                hermes_cron::CronJob::new("0 * * * *", "gateway cron scope").with_owner(
                    hermes_cron::CronJobOwner::local_cli(vec![
                        "skill_manage".into(),
                        "skill_view".into(),
                        "skills_list".into(),
                    ]),
                ),
            )
            .await
            .expect("create job");
        scheduler.run_job(&job_id).await.expect("run job");
        tokio::time::timeout(std::time::Duration::from_secs(10), review_done.notified())
            .await
            .expect("background review finished");

        drop(tool_registry);
        assert!(
            weak_registry.upgrade().is_none(),
            "gateway cron runner must hold ToolRegistry weakly"
        );

        let offered = review_offered.lock().unwrap().clone();
        assert_eq!(
            offered.first(),
            Some(&vec![
                "skill_manage".to_string(),
                "skill_view".to_string(),
                "skills_list".to_string()
            ]),
            "gateway cron background review offered: {offered:?}"
        );
        assert!(
            !marker.exists(),
            "excluded terminal tool ran during gateway cron background review"
        );
    }

    #[tokio::test]
    async fn gateway_handlers_save_each_conversation_as_one_session() {
        use hermes_tools::gateway_approval::SessionGeneration;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _lock = env_lock_async().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let _env_guard = CronEnvGuard::set_temp_home(dir.path());
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(|request: &wiremock::Request| {
                let body: serde_json::Value = request.body_json().expect("request body");
                let streaming = body["stream"] == true;
                let message = serde_json::json!({"role": "assistant", "content": "fixture reply"});
                let field = if streaming { "delta" } else { "message" };
                let reply = serde_json::json!({
                    "id": "fixture",
                    "object": if streaming { "chat.completion.chunk" } else { "chat.completion" },
                    "created": 0,
                    "model": "deterministic",
                    "choices": [{"index": 0, field: message, "finish_reason": "stop"}]
                });
                if streaming {
                    ResponseTemplate::new(200).set_body_raw(
                        format!("data: {reply}\n\ndata: [DONE]\n\n"),
                        "text/event-stream",
                    )
                } else {
                    ResponseTemplate::new(200).set_body_json(reply)
                }
            })
            .mount(&server)
            .await;
        std::fs::write(
            dir.path().join("config.yaml"),
            format!(
                "model: local-test:deterministic\ntools: []\nllm_providers:\n  local-test:\n    base_url: {}\n    api_key: local-provider-fixture\n    discover_models: false\n    models:\n      deterministic: {{}}\n",
                server.uri()
            ),
        )
        .expect("write config");
        let terminal: Arc<dyn hermes_core::TerminalBackend> = Arc::new(UnreachableTerminal);
        let (complete, streamed) = build_gateway_message_handlers(
            Arc::new(load_config(dir.path().to_str()).expect("load config")),
            Arc::new(ToolRegistry::new()),
            terminal,
            make_gateway(),
        );

        for streaming in [false, true] {
            let home = dir
                .path()
                .join(if streaming { "streamed" } else { "complete" });
            let store = SessionPersistence::new(&home);
            let stored = || {
                rusqlite::Connection::open(store.db_path())
                    .expect("open")
                    .prepare("SELECT id FROM sessions ORDER BY id")
                    .expect("select")
                    .query_map([], |row| row.get(0))
                    .expect("rows")
                    .collect::<Result<Vec<String>, _>>()
                    .expect("ids")
            };
            let first = SessionGeneration::default();
            let turn = |generation: &SessionGeneration, background: Option<&str>, text: &str| {
                let ctx = GatewayRuntimeContext {
                    session_key: "telegram:handler".into(),
                    session_generation: Some(generation.clone()),
                    background_session: background.map(str::to_string),
                    platform: "telegram".into(),
                    chat_id: "handler".into(),
                    user_id: "4242".into(),
                    home: Some(home.to_string_lossy().into_owned()),
                    ..GatewayRuntimeContext::default()
                };
                let messages = vec![hermes_core::Message::user(text)];
                if streaming {
                    streamed(messages, ctx, Arc::new(|_: String| {}))
                } else {
                    complete(messages, ctx)
                }
            };

            for text in ["first heron", "second heron"] {
                let reply = turn(&first, None, text).await.expect("turn");
                assert_eq!(reply, "fixture reply");
            }
            assert_eq!(stored(), ["telegram:handler"], "streaming: {streaming}");
            let earlier = store.load_session("telegram:handler").expect("load");
            assert!(earlier
                .iter()
                .filter_map(|message| message.content.as_deref())
                .any(|content| content.contains("second heron")));

            turn(&first, Some(""), "a side question")
                .await
                .expect("side question");
            turn(&first, Some("bg_1"), "a background task")
                .await
                .expect("background task");
            assert_eq!(stored(), ["bg_1", "telegram:handler"]);
            assert_eq!(
                store.load_session("telegram:handler").expect("load"),
                earlier
            );

            turn(&SessionGeneration::default(), None, "third heron")
                .await
                .expect("turn after a reset");
            assert_eq!(stored().len(), 3);
            assert_eq!(
                store.load_session(first.conversation_id()).expect("load"),
                earlier
            );
        }
    }

    #[tokio::test]
    async fn gateway_handlers_count_what_a_failed_turn_spent() {
        use hermes_tools::gateway_approval::SessionGeneration;
        use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

        let _lock = env_lock_async().await;
        let dir = tempfile::tempdir().expect("tempdir");
        let _env_guard = CronEnvGuard::set_temp_home(dir.path());
        let server = MockServer::start().await;
        // A tool call costing $0.20, then a refusal.
        Mock::given(method("POST"))
            .respond_with(|request: &wiremock::Request| {
                let body: serde_json::Value = request.body_json().expect("request body");
                let messages = body["messages"].as_array().expect("messages");
                if messages.iter().any(|message| message["role"] == "tool") {
                    return ResponseTemplate::new(400).set_body_string("fixture refusal");
                }
                let streaming = body["stream"] == true;
                let message = serde_json::json!({"role": "assistant", "tool_calls": [{
                    "index": 0, "id": "call_1", "type": "function",
                    "function": {"name": "fixture_lookup", "arguments": "{}"}
                }]});
                let field = if streaming { "delta" } else { "message" };
                let reply = serde_json::json!({
                    "id": "fixture",
                    "model": "gpt-4.1",
                    "choices": [{"index": 0, field: message, "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 100_000, "completion_tokens": 0, "total_tokens": 100_000}
                });
                if streaming {
                    ResponseTemplate::new(200).set_body_raw(
                        format!("data: {reply}\n\ndata: [DONE]\n\n"),
                        "text/event-stream",
                    )
                } else {
                    ResponseTemplate::new(200).set_body_json(reply)
                }
            })
            .mount(&server)
            .await;
        tokio::fs::write(
            dir.path().join("config.yaml"),
            format!(
                "model: openai:gpt-4.1\ntools: []\nllm_providers:\n  openai:\n    base_url: {}\n    api_key: openai-provider-fixture\n",
                server.uri()
            ),
        )
        .await
        .expect("write config");
        let (complete, streamed) = build_gateway_message_handlers(
            Arc::new(load_config(dir.path().to_str()).expect("load config")),
            Arc::new(ToolRegistry::new()),
            Arc::new(UnreachableTerminal),
            make_gateway(),
        );
        for streaming in [false, true] {
            let ctx = GatewayRuntimeContext {
                session_key: format!("telegram:{streaming}"),
                session_generation: Some(SessionGeneration::default()),
                platform: "telegram".into(),
                home: Some(dir.path().to_string_lossy().into_owned()),
                ..GatewayRuntimeContext::default()
            };
            let messages = vec![hermes_core::Message::user("look it up")];
            let result = if streaming {
                streamed(messages, ctx.clone(), Arc::new(|_: String| {})).await
            } else {
                complete(messages, ctx.clone()).await
            };
            assert!(result.is_err(), "streaming: {streaming}: {result:?}");
            let spent = ctx.session_spent_usd();
            assert!((spent - 0.2).abs() < 1e-9, "streaming: {streaming}: {spent}");
        }
    }

    include!("tests/provider_setup.rs");

    include!("tests/cron_inbox_root.rs");
    include!("tests/messaging_cloud_rule.rs");
    include!("tests/messaging_model_choice.rs");

    include!("tests/uninstall.rs");

    include!("tests/storage_cli_contract.rs");

    include!("tests/runtime_startup.rs");

    mod env_profile_diagnostics;
}
