// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn sanitize_env_lines_splits_concatenated_assignments() {
    let raw = "TELEGRAM_BOT_TOKEN=12345ANTHROPIC_API_KEY=sk-ant-test\n";
    let sanitized = sanitize_env_lines(raw);
    assert_eq!(
        sanitized,
        "TELEGRAM_BOT_TOKEN=12345\nANTHROPIC_API_KEY=sk-ant-test\n"
    );
}

#[test]
fn sanitize_env_lines_preserves_unrecognised_lines() {
    let raw = "# Fixture environment\ninvalid assignment\n=empty-key\nEXAMPLE_URL=https://fixture.invalid/?X=1\n";
    assert_eq!(sanitize_env_lines(raw), raw);
}

#[test]
fn sanitize_env_lines_keeps_quoted_values_intact_and_splits_after_closing_quote() {
    let quoted_double = "API_TOKEN=\"value with EMBED_KEY=1 inside\"\n";
    assert_eq!(sanitize_env_lines(quoted_double), quoted_double);

    let quoted_single = "API_TOKEN='value with EMBED_KEY=1 inside'\n";
    assert_eq!(sanitize_env_lines(quoted_single), quoted_single);

    let concatenated = "FIRST_TOKEN=\"abc\"SECOND_TOKEN='def'\n";
    assert_eq!(
        sanitize_env_lines(concatenated),
        "FIRST_TOKEN=\"abc\"\nSECOND_TOKEN='def'\n"
    );
}

#[test]
fn load_dotenv_file_sanitizes_home_env_before_loading() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempdir().expect("home tempdir");
    let home_env = home.path().join(".env");

    std::fs::write(
        &home_env,
        "TELEGRAM_BOT_TOKEN=abc123ANTHROPIC_API_KEY=sk-ant-test\n",
    )
    .expect("write home env");

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("TELEGRAM_BOT_TOKEN", "stale");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }

    sanitize_env_file_if_needed(&home_env);
    load_dotenv_file(&home_env);

    assert_eq!(
        std::env::var("TELEGRAM_BOT_TOKEN").ok().as_deref(),
        Some("abc123")
    );
    assert_eq!(
        std::env::var("ANTHROPIC_API_KEY").ok().as_deref(),
        Some("sk-ant-test")
    );
    let rewritten = std::fs::read_to_string(&home_env).expect("read sanitized env");
    assert!(rewritten.contains("\nANTHROPIC_API_KEY="));

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("TELEGRAM_BOT_TOKEN");
        std::env::remove_var("ANTHROPIC_API_KEY");
    }
}

#[test]
fn load_dotenv_file_reads_export_lines() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().expect("tempdir");
    let env = dir.path().join(".env");
    std::fs::write(
        &env,
        "export FAKE_EXPORTED_KEY=fake-value\nexport\t FAKE_TABBED_KEY=\"fake-tab\"\nexported_fake_key=kept\n",
    )
    .expect("write env");
    let names = ["FAKE_EXPORTED_KEY", "FAKE_TABBED_KEY", "exported_fake_key"];
    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe { names.iter().for_each(|name| std::env::remove_var(name)) };

    load_dotenv_file(&env);

    let values = names.map(|name| std::env::var(name).ok());
    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe { names.iter().for_each(|name| std::env::remove_var(name)) };
    assert_eq!(
        values,
        [
            Some("fake-value".to_string()),
            Some("fake-tab".to_string()),
            Some("kept".to_string()),
        ]
    );
}

#[test]
fn save_env_key_value_replaces_an_export_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = dir.path().join(".env");
    std::fs::write(&env, "export GLM_API_KEY=fake-old\nOTHER=kept\n").expect("write env");

    save_env_key_value(&env, "GLM_API_KEY", "fake-new").expect("save env key");

    assert_eq!(
        std::fs::read_to_string(&env).expect("read env"),
        "GLM_API_KEY=fake-new\nOTHER=kept\n"
    );
}

#[cfg(unix)]
#[test]
fn save_env_key_value_refuses_a_link_whose_target_folder_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    // As a link into a file system that is not mounted leaves it.
    let missing = dir.path().join("unmounted");
    let env = dir.path().join(".env");
    std::os::unix::fs::symlink(missing.join(".env"), &env).expect("link");

    assert!(save_env_key_value(&env, "GLM_API_KEY", "fake-new").is_err());
    assert!(!missing.exists(), "the link's target folder was created");
}

#[test]
fn apply_env_overrides_ignores_empty_provider_keys() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("OPENROUTER_API_KEY", "");
        std::env::set_var("MINIMAX_API_KEY", "   ");
        std::env::remove_var("NOUS_API_KEY");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert!(
        !cfg.llm_providers.contains_key("openrouter"),
        "empty OPENROUTER_API_KEY should not create provider entry"
    );
    assert!(
        !cfg.llm_providers.contains_key("minimax"),
        "empty MINIMAX_API_KEY should not create provider entry"
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("OPENROUTER_API_KEY");
        std::env::remove_var("MINIMAX_API_KEY");
    }
}

#[test]
fn apply_env_overrides_supports_kanban_dispatch_gate() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("HERMES_KANBAN_DISPATCH_IN_GATEWAY", "false");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);
    assert!(!cfg.kanban.dispatch_in_gateway);

    unsafe {
        std::env::remove_var("HERMES_KANBAN_DISPATCH_IN_GATEWAY");
    }
}

#[test]
fn apply_env_overrides_supports_agent_api_max_retries() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("HERMES_AGENT_API_MAX_RETRIES", "9");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);
    assert_eq!(cfg.agent.api_max_retries, Some(9));

    unsafe {
        std::env::remove_var("HERMES_AGENT_API_MAX_RETRIES");
    }
}

#[test]
fn apply_env_overrides_openai_falls_back_when_primary_env_is_empty() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("HERMES_OPENAI_API_KEY", "");
        std::env::set_var("OPENAI_API_KEY", "fallback-openai-key");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("openai")
            .and_then(|p| p.api_key.as_deref()),
        Some("fallback-openai-key")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("HERMES_OPENAI_API_KEY");
        std::env::remove_var("OPENAI_API_KEY");
    }
}

#[test]
fn apply_env_overrides_supports_codex_and_qwen_oauth_env_vars() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("HERMES_OPENAI_CODEX_API_KEY", "codex-token");
        std::env::set_var("HERMES_QWEN_OAUTH_API_KEY", "qwen-oauth-token");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("openai-codex")
            .and_then(|p| p.api_key.as_deref()),
        Some("codex-token")
    );
    assert_eq!(
        cfg.llm_providers
            .get("qwen-oauth")
            .and_then(|p| p.api_key.as_deref()),
        Some("qwen-oauth-token")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("HERMES_OPENAI_CODEX_API_KEY");
        std::env::remove_var("HERMES_QWEN_OAUTH_API_KEY");
    }
}

#[test]
fn apply_env_overrides_supports_copilot_env_var_precedence() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::set_var("COPILOT_GITHUB_TOKEN", "copilot-primary");
        std::env::set_var("GITHUB_COPILOT_TOKEN", "legacy-fallback");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("copilot")
            .and_then(|p| p.api_key.as_deref()),
        Some("copilot-primary")
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("COPILOT_GITHUB_TOKEN");
        std::env::remove_var("GITHUB_COPILOT_TOKEN");
    }
}

#[test]
fn apply_env_overrides_supports_direct_provider_env_vars() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("ARCEEAI_API_KEY", "arcee-token");
        std::env::set_var("XIAOMI_API_KEY", "xiaomi-token");
        std::env::set_var("TOKENHUB_API_KEY", "tokenhub-token");
        std::env::set_var("TOKENHUB_BASE_URL", "https://tokenhub.example/v1");
        std::env::set_var("LLAMA_CPP_API_KEY", "llama-cpp-token");
        std::env::set_var("LLAMA_CPP_BASE_URL", "http://127.0.0.1:8080/v1");
        std::env::set_var("LMSTUDIO_API_KEY", "lmstudio-token");
        std::env::set_var("LMSTUDIO_BASE_URL", "http://127.0.0.1:1234/v1");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert_eq!(
        cfg.llm_providers
            .get("arcee")
            .and_then(|p| p.api_key.as_deref()),
        Some("arcee-token")
    );
    assert_eq!(
        cfg.llm_providers
            .get("xiaomi")
            .and_then(|p| p.api_key.as_deref()),
        Some("xiaomi-token")
    );
    let tokenhub = cfg
        .llm_providers
        .get("tencent-tokenhub")
        .expect("tokenhub provider");
    assert_eq!(tokenhub.api_key.as_deref(), Some("tokenhub-token"));
    assert_eq!(
        tokenhub.base_url.as_deref(),
        Some("https://tokenhub.example/v1")
    );
    let llama_cpp = cfg
        .llm_providers
        .get("llama-cpp")
        .expect("llama-cpp provider");
    assert_eq!(llama_cpp.api_key.as_deref(), Some("llama-cpp-token"));
    assert_eq!(
        llama_cpp.base_url.as_deref(),
        Some("http://127.0.0.1:8080/v1")
    );
    let lmstudio = cfg
        .llm_providers
        .get("lmstudio")
        .expect("lmstudio provider");
    assert_eq!(lmstudio.api_key.as_deref(), Some("lmstudio-token"));
    assert_eq!(
        lmstudio.base_url.as_deref(),
        Some("http://127.0.0.1:1234/v1")
    );

    unsafe {
        std::env::remove_var("ARCEEAI_API_KEY");
        std::env::remove_var("XIAOMI_API_KEY");
        std::env::remove_var("TOKENHUB_API_KEY");
        std::env::remove_var("TOKENHUB_BASE_URL");
        std::env::remove_var("LLAMA_CPP_API_KEY");
        std::env::remove_var("LLAMA_CPP_BASE_URL");
        std::env::remove_var("LMSTUDIO_API_KEY");
        std::env::remove_var("LMSTUDIO_BASE_URL");
    }
}

#[test]
fn apply_env_overrides_bridges_catalogue_plugin_provider_env_vars() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let vars = [
        ("COREWEAVE_API_KEY", "coreweave-token"),
        ("TOGETHER_API_KEY", "together-token"),
        ("TOGETHER_BASE_URL", "https://together.example/v1"),
        ("REKA_API_KEY", "reka-token"),
        ("REKA_BASE_URL", "https://reka.example/v1"),
        ("BF16_API_KEY", "  bf16-token  "),
        ("BF16_BASE_URL", "  https://bf16.example/v1  "),
        ("TRUSTEDROUTER_API_KEY", "trustedrouter-token"),
        ("TRUSTEDROUTER_BASE_URL", "https://trustedrouter.example/v1"),
        ("AIAPI_NETWORK_API_KEY", " aiapi-token "),
        ("AIAPI_NETWORK_BASE_URL", "https://aiapi.example/v1"),
    ];
    unsafe {
        for (name, value) in vars {
            std::env::set_var(name, value);
        }
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    unsafe {
        for (name, _) in vars {
            std::env::remove_var(name);
        }
    }
    let provider = |id: &str| cfg.llm_providers.get(id).expect(id);
    assert_eq!(
        provider("coreweave").api_key.as_deref(),
        Some("coreweave-token")
    );
    assert_eq!(
        provider("together").api_key.as_deref(),
        Some("together-token")
    );
    assert_eq!(
        provider("together").base_url.as_deref(),
        Some("https://together.example/v1")
    );
    assert_eq!(provider("reka").api_key.as_deref(), Some("reka-token"));
    assert_eq!(
        provider("reka").base_url.as_deref(),
        Some("https://reka.example/v1")
    );
    assert_eq!(provider("bf16").api_key.as_deref(), Some("bf16-token"));
    assert_eq!(
        provider("bf16").base_url.as_deref(),
        Some("https://bf16.example/v1")
    );
    assert_eq!(
        provider("trustedrouter").api_key.as_deref(),
        Some("trustedrouter-token")
    );
    assert_eq!(
        provider("trustedrouter").base_url.as_deref(),
        Some("https://trustedrouter.example/v1")
    );
    assert_eq!(
        provider("aiapi-network").api_key.as_deref(),
        Some("aiapi-token")
    );
    assert_eq!(
        provider("aiapi-network").base_url.as_deref(),
        Some("https://aiapi.example/v1")
    );
}

#[test]
fn apply_env_overrides_ignores_generic_github_tokens_for_copilot() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("COPILOT_GITHUB_TOKEN");
        std::env::remove_var("GITHUB_COPILOT_TOKEN");
        std::env::set_var("GH_TOKEN", "generic-gh-token");
        std::env::set_var("GITHUB_TOKEN", "generic-github-token");
    }

    let mut cfg = GatewayConfig::default();
    apply_env_overrides(&mut cfg);

    assert!(
        !cfg.llm_providers.contains_key("copilot"),
        "generic GitHub tokens should not auto-configure the Copilot provider"
    );

    // SAFETY: test process serializes env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var("GH_TOKEN");
        std::env::remove_var("GITHUB_TOKEN");
    }
}

#[test]
fn apply_env_overrides_slack_env_token_enables_platform_by_default() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("SLACK_BOT_TOKEN", "[REDACTED_SLACK_TOKEN]");
    }

    let mut cfg = GatewayConfig::default();
    let slack = cfg
        .platforms
        .entry("slack".to_string())
        .or_insert_with(crate::platform::PlatformConfig::default);
    slack.enabled = false;
    slack.extra.insert(
        "channel_prompts".to_string(),
        serde_json::json!({"C1":"ops"}),
    );

    apply_env_overrides(&mut cfg);

    let slack = cfg.platforms.get("slack").expect("slack config");
    assert!(slack.enabled, "env token should auto-enable slack");
    assert_eq!(slack.token.as_deref(), Some("[REDACTED_SLACK_TOKEN]"));

    unsafe {
        std::env::remove_var("SLACK_BOT_TOKEN");
    }
}

#[test]
fn apply_env_overrides_slack_env_token_respects_explicit_disable_marker() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        std::env::set_var("SLACK_BOT_TOKEN", "[REDACTED_SLACK_TOKEN]");
    }

    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.yaml");
    std::fs::write(&path, "platforms: {slack: {enabled: false}}\n").unwrap();
    let mut cfg = load_user_config_file(&path).unwrap();

    apply_env_overrides(&mut cfg);

    let slack = cfg.platforms.get("slack").expect("slack config");
    assert!(
        !slack.enabled,
        "explicitly disabled slack config must remain disabled"
    );
    assert_eq!(slack.token.as_deref(), Some("[REDACTED_SLACK_TOKEN]"));

    unsafe {
        std::env::remove_var("SLACK_BOT_TOKEN");
    }
}

#[test]
fn apply_env_overrides_respects_ignore_rules_flags() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        std::env::set_var("HERMES_IGNORE_RULES", "1");
    }
    let mut cfg = GatewayConfig::default();
    cfg.agent.skip_context_files = false;
    apply_env_overrides(&mut cfg);
    assert!(cfg.agent.skip_context_files);
    unsafe {
        std::env::remove_var("HERMES_IGNORE_RULES");
    }
}

#[test]
fn load_config_ignore_user_config_uses_defaults_when_files_exist() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempdir().expect("tempdir");
    let cfg_path = home.path().join("config.yaml");
    std::fs::write(&cfg_path, "max_turns: 777\n").expect("write config");
    unsafe {
        std::env::set_var("HERMES_IGNORE_USER_CONFIG", "1");
    }
    let cfg = load_config(Some(home.path().to_string_lossy().as_ref())).expect("load config");
    assert_eq!(cfg.max_turns, GatewayConfig::default().max_turns);
    unsafe {
        std::env::remove_var("HERMES_IGNORE_USER_CONFIG");
    }
}

/// A backend name this build does not know, given through TERMINAL_ENV or
/// TERMINAL_BACKEND, stops loading: the configured backend would otherwise
/// stay local, so the user's chosen isolation would run on this machine.
#[test]
fn an_unknown_terminal_backend_in_the_environment_stops_loading() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for key in ["TERMINAL_ENV", "TERMINAL_BACKEND"] {
        clear_terminal_env_bridge_vars();
        let dir = tempfile::tempdir().unwrap();
        set_test_env("HERMES_HOME", dir.path());
        set_test_env(key, "vercel_sandbox");
        let result = load_config(Some(dir.path().to_string_lossy().as_ref()));
        remove_test_env(key);
        remove_test_env("HERMES_HOME");
        // The loaded config is not printed: it can hold keys from the
        // environment.
        let Err(err) = result else {
            panic!("{key}: an unknown backend loaded as local");
        };
        let err = err.to_string();
        assert!(err.contains("`vercel_sandbox`"), "{key}: {err}");
    }
}

/// A configuration file that names a terminal backend other than local but
/// cannot be loaded stops loading: skipping it would leave the backend local,
/// so commands would run on this machine in place of the isolation chosen.
#[test]
fn a_config_file_naming_a_backend_that_cannot_load_stops_loading() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for (file, text, name) in [
        (
            "config.yaml",
            "terminal:\n  backend: vercel_sandbox\n",
            "vercel_sandbox",
        ),
        ("config.yaml", "terminal:\n  backend: Docker\n", "Docker"),
        (
            "config.yaml",
            "terminal:\n  backend: apptainer\n",
            "apptainer",
        ),
        (
            "config.yaml",
            "terminal:\n  env_type: vercel_sandbox\n",
            "vercel_sandbox",
        ),
        (
            "config.yaml",
            "terminal:\n  backend: docker\n  timeout: soon\n",
            "docker",
        ),
        (
            "config.yaml",
            "terminal:\n  backend: docker\nx: 1\nx: 2\n",
            "docker",
        ),
        (
            "cli-config.yaml",
            "terminal:\n  backend: vercel_sandbox\n",
            "vercel_sandbox",
        ),
        (
            "gateway.json",
            r#"{"terminal": {"backend": "vercel_sandbox"}}"#,
            "vercel_sandbox",
        ),
    ] {
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(file), text).unwrap();
        set_test_env("HERMES_HOME", dir.path());
        let result = load_config(Some(dir.path().to_string_lossy().as_ref()));
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        // The loaded config is not printed: it can hold keys from the
        // environment.
        let Err(err) = result else {
            panic!("{file} naming `{name}` loaded with the backend left local");
        };
        let err = err.to_string();
        assert!(err.contains(&format!("`{name}`")), "{file}: {err}");
    }
}

/// A configuration file that cannot be loaded and names no backend other
/// than local is still skipped with a warning.
#[test]
fn a_config_file_that_cannot_load_and_names_no_other_backend_is_skipped() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for text in [
        "terminal:\n  backend: local\n  timeout: soon\n",
        "max_turns: many\n",
        "terminal: [\n",
    ] {
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.yaml"), text).unwrap();
        set_test_env("HERMES_HOME", dir.path());
        let result = load_config(Some(dir.path().to_string_lossy().as_ref()));
        clear_managed_scope_test_env();
        clear_terminal_env_bridge_vars();
        assert!(
            result.is_ok_and(|config| config.terminal.backend == TerminalBackendType::Local),
            "{text:?} did not load as the local backend"
        );
    }
}

#[test]
fn load_config_reads_the_env_file_of_the_home_it_is_given() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let given = tempdir().expect("tempdir");
    let other = tempdir().expect("tempdir");
    std::fs::write(given.path().join(".env"), "R2952_DOTENV_PROBE=given\n").expect("write");
    std::fs::write(other.path().join(".env"), "R2952_DOTENV_PROBE=other\n").expect("write");
    remove_test_env("R2952_DOTENV_PROBE");
    set_test_env("HERMES_HOME", other.path());
    let loaded = load_config(Some(given.path().to_string_lossy().as_ref()));
    remove_test_env("HERMES_HOME");
    let probe = std::env::var("R2952_DOTENV_PROBE");
    remove_test_env("R2952_DOTENV_PROBE");
    loaded.expect("load config");
    assert_eq!(probe.as_deref(), Ok("given"));
}

/// Where variable names ignore case (Windows), the `.env` writer refuses a name that steers
/// the next process in any letter case, and compares names upper-cased.
#[test]
fn a_platform_whose_names_ignore_case_refuses_a_steering_name_in_any_case() {
    for name in ["path", "Ld_Preload", "git_config_key_0", "node_options"] {
        assert!(!env_name_writable_on(name, true), "{name}");
        assert!(env_name_writable_on(name, false), "{name}");
    }
    assert!(env_name_writable_on("openai_api_key", true));
    assert_eq!(env_name_key_on("Openai_Api_Key", true), "OPENAI_API_KEY");
    assert_eq!(env_name_key_on("Openai_Api_Key", false), "Openai_Api_Key");
    assert_eq!(env_name_key("PATH"), "PATH");
}

/// The variables that choose what a launch runs (the `copilot-acp` command and its arguments,
/// the `hermes` wrapper's target, the tool, cron, SLO, doctor and Matrix commands) are refused, as upstream's launch denylist refuses an
/// external-process provider's command and argument variables.
#[test]
fn a_variable_that_chooses_what_a_launch_runs_is_never_written() {
    for name in [
        "HERMES_COPILOT_ACP_COMMAND",
        "COPILOT_CLI_PATH",
        "HERMES_COPILOT_ACP_ARGS",
        "REFORMED_AGENT_BIN",
        "HERMES_WRAPPER_BIN",
        "REFORMED_AGENT_HOME",
        "HERMES_AGENT_ULTRA_HOME",
        "HERMES_CUA_DRIVER_CMD",
        "PIPER_BINARY",
        "SINGULARITY_BINARY",
        "HERMES_CRON_SCRIPT_SHELL",
        "HERMES_CRON_PYTHON",
        "PYTHON",
        "HERMES_SLO_CHECK_CMD",
        "HERMES_SLO_ROLLBACK_CMD",
        "HERMES_ELITE_GATE_CMD",
        "HERMES_MATRIX_DECRYPT_FFI_COMMAND",
        "HERMES_MATRIX_DECRYPT_FFI_ARGS",
    ] {
        assert!(!env_name_writable_on(name, false), "{name}");
        assert!(
            !env_name_writable_on(&name.to_ascii_lowercase(), true),
            "{name}"
        );
    }
}

/// The start-up-only switch is matched as each platform compares names, and
/// the `.env` writer never writes it.
#[test]
fn the_start_up_only_switch_is_matched_in_any_case_where_names_ignore_it() {
    let key = "HERMES_REQUIRE_RECORDED_PLUGINS";
    for (name, windows, unix) in [
        (key, true, true),
        ("Hermes_Require_Recorded_Plugins", true, false),
        ("HERMES_REQUIRE_RECORDED_PLUGINS_X", false, false),
    ] {
        assert_eq!(startup_only_on(name, true), windows, "{name}");
        assert_eq!(startup_only_on(name, false), unix, "{name}");
        assert_eq!(env_name_writable_on(name, true), !windows, "{name}");
        assert_eq!(env_name_writable_on(name, false), !unix, "{name}");
    }
}

#[test]
fn dotenv_files_never_set_or_change_the_recorded_plugins_switch() {
    use tempfile::tempdir;

    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key = "HERMES_REQUIRE_RECORDED_PLUGINS";
    let neighbour = "FAKE_SWITCH_NEIGHBOUR";
    let home = tempdir().expect("home tempdir");
    let env = home.path().join(".env");
    // The exact name, and the same name in another letter case, which Windows
    // reads as the same variable.
    for spelling in [key, "Hermes_Require_Recorded_Plugins"] {
        let reset = |value: Option<&str>| {
            // SAFETY: test process serialises env mutation via ENV_LOCK.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
                std::env::remove_var(neighbour);
            }
        };
        // The home `.env` (through `load_dotenv_in`) and a file loaded over the
        // environment (home and managed `.env`), in each direction. The project
        // `.env` is covered in `tests/project_env.rs`.
        for (start, line) in [(Some("1"), "0"), (None, "1")] {
            std::fs::write(&env, format!("{spelling}={line}\n{neighbour}=set\n"))
                .expect("write env");
            reset(start);
            load_dotenv_in(home.path());
            assert_eq!(std::env::var(key).ok().as_deref(), start, "{spelling}");
            assert_eq!(std::env::var(neighbour).ok().as_deref(), Some("set"));
            reset(start);
            load_dotenv_file(&env);
            assert_eq!(std::env::var(key).ok().as_deref(), start, "{spelling}");
            reset(None);
            let values = dotenv_values_in(home.path());
            assert!(
                !values
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(key) && cfg!(windows) || name == key),
                "{spelling}: {values:?}"
            );
        }
    }
    // SAFETY: test process serialises env mutation via ENV_LOCK.
    unsafe {
        std::env::remove_var(key);
        std::env::remove_var(neighbour);
        std::env::remove_var("Hermes_Require_Recorded_Plugins");
    }
}

#[test]
fn an_env_file_saved_by_windows_powershell_keeps_every_key() {
    let _guard = ENV_LOCK.lock().expect("env lock poisoned");
    let text = "SAMPLE_FIRST=1\r\nSAMPLE_SECOND=zwei \u{e4}\r\n";
    let utf16 = |mark: u16, bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
        std::iter::once(mark)
            .chain(text.encode_utf16())
            .flat_map(bytes)
            .collect()
    };
    let expected = [("SAMPLE_FIRST", "1"), ("SAMPLE_SECOND", "zwei \u{e4}")];
    for saved in [
        text.as_bytes().to_vec(),
        format!("\u{feff}{text}").into_bytes(),
        utf16(0xfeff, u16::to_le_bytes),
        utf16(0xfeff, u16::to_be_bytes),
    ] {
        let home = tempfile::tempdir().unwrap();
        let env = home.path().join(".env");

        // Changing one key keeps the others.
        std::fs::write(&env, &saved).unwrap();
        assert!(set_env_file_value(&env, "SAMPLE_FIRST", Some("2")).unwrap());
        assert_eq!(
            std::fs::read_to_string(&env).unwrap(),
            "SAMPLE_FIRST=2\nSAMPLE_SECOND=zwei \u{e4}\n"
        );

        // Reading saves the file as UTF-8, for readers that know nothing else.
        std::fs::write(&env, &saved).unwrap();
        let values = dotenv_values_in(home.path());
        assert_eq!(
            std::fs::read_to_string(&env).unwrap(),
            "SAMPLE_FIRST=1\nSAMPLE_SECOND=zwei \u{e4}\n"
        );

        std::fs::write(&env, &saved).unwrap();
        load_dotenv_file(&env);
        for (key, value) in expected {
            assert_eq!(values.get(key).map(String::as_str), Some(value));
            assert_eq!(std::env::var(key).as_deref(), Ok(value));
            // SAFETY: test process serialises env mutation via ENV_LOCK.
            unsafe { std::env::remove_var(key) };
        }
    }
}

#[test]
fn an_env_file_that_is_not_text_is_left_alone() {
    let _guard = ENV_LOCK.lock().expect("env lock poisoned");
    for saved in [
        &b"SAMPLE_BAD=\xff\n"[..],
        &b"SAMPLE_BAD=\0\n"[..],
        &b"\xff\xfe\0\0"[..],
        &b"\xff\xfeS\0A"[..],
        &b"\xff\xfe\0\xd8"[..],
    ] {
        let home = tempfile::tempdir().unwrap();
        let env = home.path().join(".env");
        std::fs::write(&env, saved).unwrap();
        assert!(dotenv_values_in(home.path()).is_empty());
        assert!(load_dotenv_file(&env).is_empty());
        assert!(!should_report_unreadable_env_path(&env));
        let fresh = home.path().join(".env.other");
        assert!(should_report_unreadable_env_path(&fresh));
        assert!(!should_report_unreadable_env_path(&fresh));
        let error = set_env_file_value(&env, "SAMPLE_BAD", Some("1")).unwrap_err();
        assert!(error.to_string().contains("save it as UTF-8"), "{error}");
        assert_eq!(std::fs::read(&env).unwrap(), saved);
    }
}

#[test]
fn load_config_keeping_env_reads_the_home_without_loading_its_env_file() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let home = tempfile::tempdir().expect("home tempdir");
    std::fs::write(home.path().join(".env"), "KEEPING_ENV_TEST_KEY=from-file\n").expect("env");
    std::fs::write(
        home.path().join("config.yaml"),
        "model:\n  default: kept-model\n",
    )
    .expect("config");
    set_test_env("KEEPING_ENV_TEST_KEY", "from-host");

    let config = load_config_keeping_env(Some(home.path().to_str().unwrap())).expect("config");
    assert_eq!(config.model.as_deref(), Some("kept-model"));
    assert_eq!(
        std::env::var("KEEPING_ENV_TEST_KEY").as_deref(),
        Ok("from-host")
    );
    // `load_config` still loads it, the home's file overriding the shell's value.
    load_config(Some(home.path().to_str().unwrap())).expect("config");
    assert_eq!(
        std::env::var("KEEPING_ENV_TEST_KEY").as_deref(),
        Ok("from-file")
    );
    remove_test_env("KEEPING_ENV_TEST_KEY");
}

/// [`proxy_env_steps`] for these `.env` values and an environment that holds only `vars`.
fn proxy_steps(files: &[(&str, &str)], vars: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
    let files = files
        .iter()
        .map(|(name, value)| (env_name_key(name), value.to_string()))
        .collect();
    proxy_env_steps(&files, |name| {
        vars.iter()
            .find(|(var, _)| env_name_key(var) == env_name_key(name))
            .map(|(_, value)| value.to_string())
    })
}

/// The step that sets `name`.
fn set(name: &str, value: &str) -> (String, Option<String>) {
    (env_name_key(name), Some(value.to_string()))
}

/// The step that removes `name`.
fn remove(name: &str) -> (String, Option<String>) {
    (env_name_key(name), None)
}

#[test]
fn each_proxy_variable_puts_this_computer_in_the_no_proxy_list_in_use() {
    let hosts = THIS_COMPUTER;
    let proxy = ("HTTP_PROXY", "http://proxy.invalid:3128");
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        let steps = proxy_steps(&[], &[(name, proxy.1)]);
        assert_eq!(steps, [set("NO_PROXY", hosts)], "{name}");
    }

    let upper = ("NO_PROXY", "corp.invalid, 10.0.0.0/8");
    let lower = ("no_proxy", "lower.invalid");
    for (vars, name, kept) in [
        (vec![proxy, upper], "NO_PROXY", "corp.invalid, 10.0.0.0/8,"),
        (vec![proxy, lower], "no_proxy", "lower.invalid,"),
        (
            vec![proxy, upper, lower],
            "NO_PROXY",
            "corp.invalid, 10.0.0.0/8,",
        ),
        // Empty, it is still the list in use.
        (vec![proxy, ("NO_PROXY", ""), lower], "NO_PROXY", ""),
        (
            vec![proxy, ("no_proxy", "corp.invalid, *")],
            "no_proxy",
            "corp.invalid, *,",
        ),
    ] {
        let extended = format!("{kept}{hosts}");
        assert_eq!(proxy_steps(&[], &vars), [set(name, &extended)]);

        // The next load finds nothing to change.
        let mut next = vec![(name, extended.as_str())];
        next.extend(vars.into_iter().filter(|(var, _)| *var != name));
        assert!(proxy_steps(&[], &next).is_empty(), "{next:?}");
    }

    assert_eq!(
        proxy_steps(&[], &[proxy, ("NO_PROXY", "localhost, 127.0.0.0/8")]),
        [set(
            "NO_PROXY",
            "localhost, 127.0.0.0/8,127.0.0.1,::1,0.0.0.0,::,::ffff:127.0.0.1,::ffff:0.0.0.0,\
             localhost.",
        )]
    );
}

#[test]
fn a_no_proxy_star_removes_the_proxies_and_stays_as_it_is() {
    let star = ("NO_PROXY", " * ");
    let http = ("HTTP_PROXY", "http://a.invalid");
    let all = ("all_proxy", "http://b.invalid");
    // Sorted by name, which on Windows is in capitals.
    let mut removed = [remove("HTTP_PROXY"), remove("all_proxy")];
    removed.sort();
    assert_eq!(proxy_steps(&[], &[http, all, star]), removed);
    assert!(proxy_steps(&[], &[star]).is_empty());
}

#[test]
fn the_no_proxy_list_stays_as_it_is_without_a_proxy() {
    for vars in [
        vec![],
        vec![("NO_PROXY", "")],
        vec![("NO_PROXY", "corp.invalid")],
        vec![("HTTP_PROXY", ""), ("NO_PROXY", "corp.invalid")],
    ] {
        assert!(proxy_steps(&[], &vars).is_empty(), "{vars:?}");
    }
    assert_eq!(proxy_steps(&[("NO_PROXY", "")], &[]), [set("NO_PROXY", "")]);
}

/// Another thread may build a client between 2 steps, so none may leave a proxy without its list.
#[test]
fn a_file_never_sets_a_proxy_before_its_no_proxy_list() {
    let http = ("HTTP_PROXY", "http://a.invalid");
    let https = ("HTTPS_PROXY", "http://b.invalid");
    let extended = format!("corp.invalid,{THIS_COMPUTER}");
    assert_eq!(
        proxy_steps(&[http, ("NO_PROXY", "corp.invalid")], &[]),
        [set("NO_PROXY", &extended), set("HTTP_PROXY", http.1)]
    );
    // The proxy in the file is never set, and the one in use goes before the list changes.
    assert_eq!(
        proxy_steps(
            &[http, ("NO_PROXY", "*")],
            &[https, ("NO_PROXY", &extended)]
        ),
        [remove("HTTPS_PROXY"), set("NO_PROXY", "*")]
    );
}

#[test]
fn a_dotenv_file_hands_back_its_proxies_and_no_proxy_list_without_setting_them() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".env");
    let proxy = "http://held-back.invalid:3128";
    std::fs::write(
        &file,
        format!("HTTP_PROXY={proxy}\nno_proxy='corp.invalid'\n"),
    )
    .unwrap();
    let held = load_dotenv_file(&file);
    assert_eq!(held.len(), 2, "{held:?}");
    assert_eq!(held["HTTP_PROXY"], proxy);
    assert_eq!(held[&env_name_key("no_proxy")], "corp.invalid");
    assert_ne!(std::env::var("HTTP_PROXY").ok().as_deref(), Some(proxy));
}

/// [`proxy_env_steps`] says why. The lock file lists what any platform's build uses.
#[test]
fn reqwest_is_built_without_its_system_proxy_feature() {
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let lock = std::fs::read_to_string(lock).expect("read Cargo.lock");
    let hyper_util: Vec<&str> = lock
        .split("[[package]]")
        .filter(|package| package.contains("name = \"hyper-util\""))
        .collect();
    assert!(!hyper_util.is_empty(), "hyper-util is not in Cargo.lock");
    for package in hyper_util {
        assert!(!package.contains("windows-registry"), "{package}");
    }
}

#[test]
fn hermes_model_keeps_the_provider_in_the_settings() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let ollama = "model: ollama:qwen3:8b\n";
    let openai = "model: openai:gpt-5.5\n";
    let lab = "llm_providers: {lab: {base_url: 'https://lab.invalid/v1'}}\n";
    let private = "model: {default: 'qwen:30b', base_url: 'http://127.0.0.1:1/v1'}\n";
    for (user, managed, typed, expected) in [
        (ollama, "", "llama3.2", "ollama:llama3.2"),
        (ollama, "", "llama3:8b", "ollama:llama3:8b"),
        (ollama, "", "mistral:7b", "ollama:mistral:7b"),
        (ollama, "", "openai:gpt-4o", "openai:gpt-4o"),
        (openai, "", "llama4:scout", "openai:llama4:scout"),
        // A program that has already started passes the model on to later reads.
        (openai, "", "openai:gpt-5.5", "openai:gpt-5.5"),
        (openai, lab, "lab:nova", "lab:nova"),
        (openai, "", "lab:nova", "openai:lab:nova"),
        (private, "", "qwen:30b", "qwen:30b"),
        ("model: ft:x::y\n", "", "ft:x::y", "ft:x::y"),
        // With no provider in the settings the name stays as it was set.
        ("max_turns: 7\n", "", "gpt-4o", "gpt-4o"),
        ("model: gpt-5.5\n", "", "llama4:scout", "llama4:scout"),
        // A managed model is used in its place.
        (ollama, "model: gpt-4o\n", "gpt-4o", "gpt-4o"),
        (ollama, "model: anthropic:claude\n", "llama3.2", "anthropic:claude"),
        (ollama, "model: {provider: anthropic}\n", "claude-x", "anthropic:claude-x"),
    ] {
        clear_managed_scope_test_env();
        let home = tempfile::tempdir().unwrap();
        let policy = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.yaml"), user).unwrap();
        std::fs::write(policy.path().join("config.yaml"), managed).unwrap();
        set_test_env("HERMES_HOME", home.path());
        set_test_env("HERMES_MANAGED_DIR", policy.path());
        set_test_env("HERMES_MODEL", typed);
        let loaded = load_config(Some(home.path().to_string_lossy().as_ref()));
        clear_managed_scope_test_env();

        let model = loaded.unwrap().model;
        assert_eq!(model.as_deref(), Some(expected), "{user}{managed}{typed}");
    }
}

#[test]
fn hermes_model_can_share_its_name_with_a_provider() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let nous = "llm_providers: {nous: {model: hermes-4}}\n";
    for (settings, key, typed, expected) in [
        ("", None, "qwen", "ollama:qwen"),
        ("", None, "mistral", "ollama:mistral"),
        ("", None, "auto", "ollama:auto"),
        // At start-up a provider's name stands for the model in its entry.
        (nous, None, "nous", "nous:hermes-4"),
    ] {
        assert_env_model(settings, key, typed, expected);
    }
}

#[test]
fn an_entry_without_an_address_leaves_a_local_tag_with_the_settings() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let own = "llm_providers: {qwen: {base_url: 'https://qwen.invalid/v1'}}\n";
    let blank = "llm_providers: {qwen: {base_url: ' '}}\n";
    for (settings, key, typed, expected) in [
        // The key makes an entry in memory.
        ("", Some("made-up"), "qwen:7b", "ollama:qwen:7b"),
        ("", Some("made-up"), "qwen:latest", "ollama:qwen:latest"),
        ("", Some("made-up"), "qwen:qwen-max", "qwen:qwen-max"),
        (blank, None, "qwen:7b", "ollama:qwen:7b"),
        (own, None, "qwen:7b", "qwen:7b"),
        (own, Some("made-up"), "qwen:7b", "qwen:7b"),
    ] {
        assert_env_model(settings, key, typed, expected);
    }
}

#[test]
fn a_provider_is_local_or_custom_unless_a_catalogue_covers_it() {
    let entries = "llm_providers:
  anthropic: {base_url: 'http://127.0.0.1:1/v1'}
  qwen: {base_url: 'https://qwen.invalid/v1'}
";
    let config: GatewayConfig = serde_yaml::from_str(entries).unwrap();
    for (provider, expected) in [
        ("custom", true),
        ("my-lab", true),
        ("ollama", true),
        ("anthropic", true),
        ("qwen", false),
        ("openai", false),
    ] {
        let actual = config.is_local_or_custom_provider(provider);
        assert_eq!(actual, expected, "{provider}");
    }
}

#[test]
fn a_new_provider_replaces_the_one_in_the_model_name() {
    let own = "llm_providers: {qwen: {base_url: 'https://qwen.invalid/v1'}}\n";
    for (settings, provider, model, expected) in [
        ("{}", "openai", "ollama:qwen3:8b", "openai:qwen3:8b"),
        ("{}", "openai", "qwen:7b", "openai:7b"),
        // Ollama has models called `qwen`, unless that is a provider in the settings.
        ("{}", "ollama", "qwen:7b", "ollama:qwen:7b"),
        (own, "ollama", "qwen:7b", "ollama:7b"),
    ] {
        let config: GatewayConfig = serde_yaml::from_str(settings).unwrap();
        let actual = config.replace_provider(provider, model);
        assert_eq!(actual, expected, "{settings}{provider} {model}");
    }
}

#[test]
fn a_provider_entry_gives_its_model_only_when_it_has_one() {
    let entries = "llm_providers:
  nous: {model: hermes-4}
  other: {model: 'openai:gpt-5.5'}
  blank: {model: ' '}
  lab: {model: Lab}
";
    let config: GatewayConfig = serde_yaml::from_str(entries).unwrap();
    for (name, expected) in [
        ("nous", Some("nous:hermes-4")),
        (" NOUS ", Some("nous:hermes-4")),
        ("other", Some("openai:gpt-5.5")),
        ("blank", None),
        ("lab", None),
        ("missing", None),
    ] {
        let model = config.provider_default_model(name);
        assert_eq!(model.as_deref(), expected, "{name}");
    }
}

/// `HERMES_MODEL=typed` with Ollama and `settings` in the profile gives `expected`.
fn assert_env_model(settings: &str, key: Option<&str>, typed: &str, expected: &str) {
    let home = tempfile::tempdir().unwrap();
    let text = format!("model: ollama:qwen3:8b\n{settings}");
    std::fs::write(home.path().join("config.yaml"), text).unwrap();
    clear_managed_scope_test_env();
    set_test_env("HERMES_HOME", home.path());
    set_test_env("HERMES_MANAGED_DIR", home.path().join("no-policy"));
    set_test_env("HERMES_MODEL", typed);
    if let Some(key) = key {
        set_test_env("DASHSCOPE_API_KEY", key);
    }
    let loaded = load_config(Some(home.path().to_string_lossy().as_ref()));
    remove_test_env("DASHSCOPE_API_KEY");
    clear_managed_scope_test_env();

    let model = loaded.unwrap().model;
    assert_eq!(model.as_deref(), Some(expected), "{settings}{typed}");
}
