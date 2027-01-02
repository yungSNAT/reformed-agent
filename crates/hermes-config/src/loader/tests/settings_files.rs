// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What the settings files of one home give together.

use super::*;
use serde_json::{json, Value};

/// Hold [`ENV_LOCK`] to call this.
pub(crate) fn clear_env() {
    clear_managed_scope_test_env();
    clear_terminal_env_bridge_vars();
    clear_web_env_bridge_vars();
    clear_display_env_bridge_vars();
    remove_test_env("VERTEX_PROJECT_ID");
    remove_test_env("VERTEX_REGION");
}

fn home_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(home.path().join(name), text).unwrap();
    }
    home
}

/// `load_config` of a home with `files`, under a managed `config.yaml` when one is given.
pub(super) fn try_load(
    files: &[(&str, &str)],
    managed: Option<&str>,
) -> Result<GatewayConfig, ConfigError> {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_env();
    let home = home_with(files);
    let managed = managed.map(|text| home_with(&[("config.yaml", text)]));
    if let Some(managed) = &managed {
        set_test_env("HERMES_MANAGED_DIR", managed.path());
    }
    let config = load_config(home.path().to_str());
    if let Ok(config) = &config {
        // Commands run where this variable says.
        let backend = serde_json::to_value(config.terminal.backend).unwrap();
        let named = std::env::var("TERMINAL_ENV").unwrap_or_else(|_| "local".to_string());
        assert_eq!(named, backend);
    }
    clear_env();
    config.map(|config| GatewayConfig {
        home_dir: None,
        ..config
    })
}

pub(super) fn load(files: &[(&str, &str)]) -> GatewayConfig {
    try_load(files, None).unwrap()
}

/// A value that is not the default for every setting. It lists each field, so a new setting does
/// not compile until it has a value here and the tests below cover it.
fn every_setting() -> GatewayConfig {
    use crate::config::*;
    use crate::session::*;
    let text = |value: &str| Some(value.to_string());
    let list = |value: &str| vec![value.to_string()];
    let daily = SessionResetPolicy::Daily { at_hour: 5 };
    GatewayConfig {
        model: text("sample:model"),
        model_switch: ModelSwitchConfig {
            persist_switch_by_default: false,
        },
        personality: text("plain"),
        max_turns: 7,
        system_prompt: text("Be brief."),
        prefill_messages_file: text("prefill.json"),
        tools: list("read"),
        budget: hermes_core::BudgetConfig {
            max_result_size_chars: 11,
            max_aggregate_chars: 12,
        },
        tool_output: ToolOutputConfig {
            max_bytes: 13,
            max_lines: 14,
            max_line_length: 15,
        },
        platforms: HashMap::from([(
            "sample".to_string(),
            crate::PlatformConfig {
                enabled: true,
                token: text("made-up-platform-value-31"),
                webhook_url: text("https://hook.invalid"),
                require_mention: Some(true),
                unauthorized_dm_behavior: crate::UnauthorizedDmBehavior::Pair,
                group_sessions_per_user: true,
                typing_indicator: false,
                home_channel: text("home"),
                allowed_users: list("ann"),
                admin_users: list("bob"),
                extra: HashMap::from([("thread_mode".to_string(), json!("one"))]),
            },
        )]),
        platform_toolsets: HashMap::from([("cli".to_string(), list("web"))]),
        delegation: DelegationConfig {
            max_spawn_depth: Some(2),
            model: text("child"),
            provider: text("sample"),
            base_url: text("https://child.invalid"),
            api_key: text("made-up-child-value-32"),
            max_iterations: Some(3),
        },
        session: SessionConfig {
            reset_policy: daily.clone(),
            max_context_messages: Some(16),
            compression_enabled: true,
            platform_overrides: HashMap::from([("sample".to_string(), daily.clone())]),
            session_type_overrides: HashMap::from([(SessionType::Dm, daily)]),
        },
        sessions: SessionsMaintenanceConfig {
            auto_prune: true,
            retention_days: 17,
            vacuum_after_prune: false,
            min_interval_hours: 18,
        },
        context_policy: crate::ContextPolicyConfig {
            state_mode: crate::StateMode::FileBacked,
            compaction_policy: Some(crate::CompactionPolicy::Disclose),
        },
        streaming: crate::StreamingConfig {
            enabled: true,
            edit_interval_ms: 19,
            buffer_threshold: 20,
            max_message_length: 21,
        },
        display: DisplayConfig {
            tool_progress_command: true,
            timestamps: true,
            tool_progress: text("new"),
            busy_input_mode: text("queue"),
            busy_ack_enabled: Some(false),
            status_notices: Some(false),
            memory_notifications: Some(false),
            friendly_tool_labels: false,
            turn_resource_meter: true,
            platforms: [(
                "sample".to_string(),
                PlatformDisplayConfig {
                    tool_progress: text("off"),
                    status_notices: Some(true),
                },
            )]
            .into(),
        },
        harness: HarnessConfig {
            profile: HarnessPresentationProfile::Thin,
        },
        terminal: TerminalConfig {
            backend: TerminalBackendType::Docker,
            timeout: 22,
            max_output_size: 23,
            workdir: text("/work"),
            docker_container_id: text("box"),
            docker_image: text("image"),
            docker_mount_cwd_to_workspace: true,
            docker_run_as_host_user: true,
            container_cpu: Some(24),
            container_memory: Some(25),
            container_disk: Some(26),
            container_persistent: true,
            docker_env: text("A=b"),
            docker_forward_env: list("LANG"),
            docker_volumes: list("/a:/b"),
            vercel_runtime: text("runtime"),
            modal_mode: text("direct"),
            shell_init_files: list("init.sh"),
            auto_source_bashrc: false,
            home_mode: TerminalHomeMode::Real,
            env_passthrough: list("TERM"),
            ssh_host: text("host.invalid"),
            ssh_port: Some(27),
            ssh_user: text("user"),
            ssh_key_path: text("/key"),
        },
        web: WebConfig {
            backend: "one".to_string(),
            search_backend: "two".to_string(),
            extract_backend: "three".to_string(),
            crawl_backend: "four".to_string(),
        },
        vertex: VertexConfig {
            project_id: text("project"),
            region: text("region"),
        },
        llm_providers: HashMap::from([(
            "sample".to_string(),
            LlmProviderConfig {
                api_key: text("made-up-provider-value-33"),
                api_key_env: text("SAMPLE_KEY_NAME"),
                api_key_env_source: None,
                base_url: text("https://provider.invalid"),
                request_timeout_seconds: Some(28.0),
                command: text("run"),
                args: list("--fast"),
                model: text("base"),
                models: list("base"),
                model_context_windows: HashMap::from([("base".to_string(), 29)]),
                discover_models: false,
                api_mode: text("chat_completions"),
                max_tokens: Some(30),
                temperature: Some(0.5),
                extra_body: Some(json!({"seed": 31})),
                rate_limit: Some(32),
                credential_pool: list("pool"),
                oauth_token_url: text("https://oauth.invalid"),
                oauth_client_id: text("client"),
            },
        )]),
        // `config.yaml` reads both of these as one list.
        fallback_model: text("sample:spare"),
        fallback_models: list("sample:spare"),
        smart_model_routing: SmartModelRoutingConfig {
            enabled: true,
            max_simple_chars: 33,
            max_simple_words: 34,
            cheap_model: Some(CheapModelRouteConfig {
                provider: text("sample"),
                model: text("cheap"),
                base_url: text("https://cheap.invalid"),
                api_key_env: text("CHEAP_KEY_NAME"),
            }),
        },
        auxiliary: [(
            "vision".to_string(),
            AuxiliaryTaskConfig {
                provider: "sample".to_string(),
                model: "eyes".to_string(),
                base_url: "https://eyes.invalid".to_string(),
                api_key: "made-up-vision-value-34".to_string(),
                timeout: Some(35),
                extra_body: Some(json!({"detail": "low"})),
                download_timeout: Some(36),
                extra: [("later".to_string(), json!(37))].into(),
            },
        )]
        .into(),
        quick_commands: [(
            "sample".to_string(),
            QuickCommandConfig {
                kind: "alias".to_string(),
                command: text("true"),
                target: text("/help"),
                timeout_secs: Some(38),
                // The old name of `timeout_secs`.
                timeout: None,
            },
        )]
        .into(),
        kanban: KanbanConfig {
            dispatch_in_gateway: false,
        },
        tts: json!({"openai": {"voice": "calm"}}),
        proxy: Some(ProxyConfig {
            http_proxy: text("http://proxy.invalid"),
            socks_proxy: text("socks5://proxy.invalid"),
        }),
        approval: ApprovalConfig {
            enabled: true,
            dangerous_commands: list("rm"),
            require_approval: true,
            whitelist_commands: list("ls"),
        },
        security: SecurityConfig {
            allow_private_urls: true,
            website_blocklist: WebsiteBlocklistConfig {
                enabled: true,
                domains: list("blocked.invalid"),
                shared_files: list("blocked.txt"),
            },
            tool_guard: Some(ToolGuardConfig {
                command: "guard".to_string(),
                args: list("--strict"),
                timeout_secs: 39,
            }),
        },
        skills: SkillsSettings {
            enabled: list("on"),
            disabled: list("off"),
            index_desc_limit: Some(70),
        },
        tools_config: ToolsSettings {
            enabled: list("on"),
            disabled: list("off"),
            platform_overrides: std::collections::BTreeMap::from([(
                "telegram".into(),
                std::collections::BTreeMap::from([("todo".into(), false)]),
            )]),
            per_tool: HashMap::from([("read".to_string(), json!({"limit": 40}))]),
            hashline_edit: true,
            mcp_query_max_tools: Some(41),
            mcp_query_max_bytes: Some(42),
        },
        mcp_servers: vec![McpServerEntry {
            name: "sample".to_string(),
            ..McpServerEntry::default()
        }],
        mcp_tool_mode: McpToolMode::Gateway,
        profile: ProfileConfig {
            current: text("work"),
            available: list("work"),
        },
        agent: AgentLoopBehaviorConfig {
            memory_nudge_interval: 43,
            skill_creation_nudge_interval: 44,
            skip_context_files: true,
            coding_context: "off".to_string(),
            disabled_toolsets: list("web"),
            background_review_enabled: false,
            code_index_enabled: false,
            code_index_max_files: 45,
            code_index_max_symbols: 46,
            lsp_context_enabled: false,
            lsp_context_max_chars: 47,
            preflight_context_compress: false,
            service_tier: text("fast"),
            api_max_retries: Some(48),
            stream_max_lifetime: Some(49.0),
            max_session_cost_usd: Some(50.0),
            // No settings file sets this one.
            count_execute_code_turns: false,
            image_input_mode: text("native"),
            // The old place of the top-level setting.
            prefill_messages_file: None,
        },
        prompt: PromptConfig {
            profile: PromptProfile::Minimal,
        },
        worktree: true,
        prompt_caching: PromptCachingConfig {
            cache_ttl: PromptCacheTtl::OneHour,
            keep_alive: PromptCacheKeepAliveConfig {
                max_pings: 1,
                max_idle_minutes: 51,
            },
            compact_when_cold: true,
        },
        gateway: GatewayHostingConfig {
            multiplex_profiles: true,
            standalone: true,
            profile_routes: Some(serde_yaml::Value::Sequence(vec![])),
        },
        safety: serde_json::from_value(json!({"cloud_escalation": "never"})).unwrap(),
        // `load_config` sets it from the home it reads.
        home_dir: None,
    }
}

/// Values a file must give whole, as a part of one does not load.
const WHOLE: &[&str] = &[
    "/budget",
    "/security/tool_guard",
    "/session/platform_overrides/sample",
    "/session/reset_policy",
    "/session/session_type_overrides/dm",
];

fn leaves(value: &Value, path: String, found: &mut Vec<String>) {
    match value.as_object() {
        Some(map) if !WHOLE.contains(&path.as_str()) => {
            for (key, value) in map {
                leaves(value, format!("{path}/{key}"), found);
            }
        }
        _ => found.push(path),
    }
}

/// Splits the setting at `path` from the rest of `all`, as 2 files.
fn split(all: &Value, path: &str) -> (String, String) {
    let one = path.rsplit('/').filter(|key| !key.is_empty()).fold(
        all.pointer(path).unwrap().clone(),
        |value, key| json!({ (key): value }),
    );
    let mut rest = all.clone();
    let (section, key) = path.rsplit_once('/').unwrap();
    let section = rest.pointer_mut(section).unwrap();
    section.as_object_mut().unwrap().remove(key).unwrap();
    (one.to_string(), rest.to_string())
}

#[test]
fn a_file_that_names_no_backend_keeps_the_one_below_it() {
    let docker = "terminal: {backend: docker}\nmax_turns: 7\n";
    let json = r#"{"terminal": {"backend": "docker"}, "max_turns": 7}"#;
    let model = "model: sample\n";
    for files in [
        [("config.yaml", docker), ("cli-config.yaml", model)],
        [("gateway.json", json), ("config.yaml", model)],
        [
            ("gateway.json", json),
            ("cli-config.yaml", "model: sample\nterminal: {timeout: 9}\n"),
        ],
    ] {
        let config = load(&files);
        assert_eq!(
            config.terminal.backend,
            TerminalBackendType::Docker,
            "{files:?}"
        );
        assert_eq!(config.max_turns, 7, "{files:?}");
        assert_eq!(config.model.as_deref(), Some("sample"), "{files:?}");
    }
}

#[test]
fn no_file_resets_a_setting_that_only_another_file_names() {
    let all = serde_json::to_value(every_setting()).unwrap();
    let defaults = serde_json::to_value(GatewayConfig::default()).unwrap();
    let settings = load(&[("config.yaml", &all.to_string())]);
    let loaded = serde_json::to_value(&settings).unwrap();

    let mut paths = vec![];
    leaves(&all, String::new(), &mut paths);
    assert!(paths.contains(&"/terminal/backend".to_string()));
    let mut reset = vec![];
    for path in paths {
        assert_eq!(all.pointer(&path), loaded.pointer(&path), "{path}");
        assert_ne!(all.pointer(&path), defaults.pointer(&path), "{path}");
        let (one, rest) = split(&all, &path);
        // `settings_layers.rs` covers these 2, as a key or an address is only for its provider.
        if ["/auxiliary/vision/base_url", "/auxiliary/vision/provider"].contains(&path.as_str()) {
            continue;
        }
        for (below, above) in [(&one, &rest), (&rest, &one)] {
            for names in [
                ["gateway.json", "config.yaml"],
                ["config.yaml", "cli-config.yaml"],
            ] {
                if load(&[(names[0], below), (names[1], above)]) != settings {
                    reset.push(format!("{path} in {names:?}"));
                }
            }
        }
    }
    assert!(reset.is_empty(), "{} reset: {reset:#?}", reset.len());
}

#[test]
fn a_file_that_names_the_default_overrides_the_file_below_it() {
    let all = serde_json::to_string(&every_setting()).unwrap();
    let defaults = serde_json::to_value(GatewayConfig::default()).unwrap();
    let written = defaults.to_string();
    let merged = load(&[("config.yaml", &all), ("cli-config.yaml", &written)]);
    let merged = serde_json::to_value(merged).unwrap();
    let mut paths = vec![];
    leaves(&defaults, String::new(), &mut paths);
    for path in paths {
        assert_eq!(merged.pointer(&path), defaults.pointer(&path), "{path}");
    }

    // The defaults that a save leaves out.
    let config = load(&[
        ("config.yaml", &all),
        (
            "cli-config.yaml",
            "display: {friendly_tool_labels: true, turn_resource_meter: false}
mcp_tool_mode: direct
model_switch: {persist_switch_by_default: true}
terminal: {docker_run_as_host_user: false, docker_volumes: [], home_mode: auto}
",
        ),
    ]);
    assert!(config.display.friendly_tool_labels);
    assert!(!config.display.turn_resource_meter);
    assert_eq!(config.mcp_tool_mode, crate::config::McpToolMode::Direct);
    assert!(config.model_switch.persist_switch_by_default);
    assert!(!config.terminal.docker_run_as_host_user);
    assert!(config.terminal.docker_volumes.is_empty());
    assert_eq!(config.terminal.home_mode, TerminalHomeMode::Auto);
}

#[test]
fn the_highest_file_that_names_a_setting_wins() {
    let json = r#"{"max_turns": 3, "personality": "json", "terminal": {"timeout": 3}}"#;
    let config = load(&[
        ("gateway.json", json),
        ("config.yaml", "max_turns: 4\npersonality: yaml\n"),
        ("cli-config.yaml", "max_turns: 5\n"),
    ]);
    assert_eq!(config.max_turns, 5);
    assert_eq!(config.personality.as_deref(), Some("yaml"));
    assert_eq!(config.terminal.timeout, 3);
}

#[test]
fn a_broken_file_leaves_the_settings_of_the_others() {
    let docker = ("config.yaml", "terminal: {backend: docker}\n");
    let config = load(&[docker, ("cli-config.yaml", "max_turns: [\n")]);
    assert_eq!(config.terminal.backend, TerminalBackendType::Docker);
    let broken = "terminal: {backend: docker}\nmax_turns: many\n";
    let err = try_load(&[("cli-config.yaml", broken)], None).unwrap_err();
    assert!(err.to_string().contains("sets the terminal backend"));
}

#[test]
fn defaults_an_earlier_release_wrote_do_not_override_a_chosen_toolset() {
    let config = load(&[
        ("gateway.json", r#"{"platform_toolsets": {"cli": ["web"]}}"#),
        ("config.yaml", WRITTEN_DEFAULTS_YAML),
    ]);
    assert_eq!(
        config.platform_toolsets,
        HashMap::from([("cli".to_string(), vec!["web".to_string()])])
    );
}

#[test]
fn a_managed_setting_wins_under_either_name() {
    let user = "terminal: {backend: ssh, workdir: /user}
quick_commands: {sample: {command: 'true', timeout_secs: 1}}
platforms: {discord: {allowed_users: [user]}}
prefill_messages_file: user.json
";
    let managed = "terminal: {env_type: docker, cwd: /managed}
quick_commands: {sample: {timeout: 2}}
platforms: {discord: {allow_from: [managed]}}
agent: {prefill_messages_file: managed.json}
";
    let config = try_load(&[("config.yaml", user)], Some(managed)).unwrap();
    assert_eq!(config.terminal.backend, TerminalBackendType::Docker);
    assert_eq!(config.terminal.workdir.as_deref(), Some("/managed"));
    assert_eq!(config.quick_commands["sample"].timeout_secs(), 2);
    assert_eq!(config.platforms["discord"].allowed_users, ["managed"]);
    assert_eq!(
        config.prefill_messages_file.as_deref(),
        Some("managed.json")
    );
}
