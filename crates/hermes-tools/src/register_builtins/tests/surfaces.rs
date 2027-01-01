// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::test_env::lock_env;

#[test]
fn local_backend_exposes_terminal_and_terminal_backed_file_tools() {
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "local");
    let _cua = EnvGuard::remove("HERMES_CUA_DRIVER_CMD");
    let _openai = EnvGuard::remove("OPENAI_API_KEY");
    let _hermes_openai = EnvGuard::remove("HERMES_OPENAI_API_KEY");
    let names = registered_names();

    for expected in [
        "terminal",
        "process",
        "process_registry",
        "read_file",
        "write_file",
        "patch",
        "search_files",
    ] {
        let msg = format!("local backend should expose {expected}");
        assert!(names.contains(&expected.to_string()), "{msg}");
    }
    assert!(!names.contains(&"computer_use".to_string()));
}

#[test]
fn invalid_backend_hides_terminal_backed_tools_but_keeps_local_file_tools() {
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "unknown-backend");
    let _ssh_host = EnvGuard::remove("TERMINAL_SSH_HOST");
    let _ssh_user = EnvGuard::remove("TERMINAL_SSH_USER");
    let names = registered_names();

    for hidden in [
        "terminal",
        "process",
        "process_registry",
        "read_file",
        "write_file",
        "patch",
        "search_files",
        "execute_code",
    ] {
        let msg = format!("invalid backend should hide {hidden}");
        assert!(!names.contains(&hidden.to_string()), "{msg}");
    }
    for kept in [
        "ultra-feature-1",
        "tool_policy_simulate",
        "auth_snapshot",
        "integrations_snapshot",
        "objective_snapshot",
        "mission_snapshot",
        "raw_trace_control",
        "replay_trace_control",
        "runbook_control",
        "telemetry_snapshot",
        "harness_cockpit",
        "ultra_autonomy",
        "ops_snapshot",
    ] {
        let msg = format!("invalid backend should keep {kept}");
        assert!(names.contains(&kept.to_string()), "{msg}");
    }
}

#[test]
fn builtin_registry_exposes_snapshot_surfaces_to_cli_list() {
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _terminal_env = EnvGuard::set("TERMINAL_ENV", "local");
    let registry = ToolRegistry::new();
    register_builtin_tools(
        &registry,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    let names: Vec<String> = registry.list_tools().into_iter().map(|t| t.name).collect();
    for expected in [
        "integrations_snapshot",
        "objective_snapshot",
        "mission_snapshot",
    ] {
        assert!(names.contains(&expected.to_string()), "missing {expected}");
    }
}

#[test]
fn builtin_registry_registers_terminal_tools_for_managed_modal_surface() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let hermes_home = tempfile::tempdir().expect("temp hermes home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::set("HERMES_HOME", hermes_home.path().to_string_lossy().as_ref());
    let registry = registry_with_data_dir(hermes_home.path().to_path_buf(), true);
    let names: Vec<String> = registry.list_tools().into_iter().map(|t| t.name).collect();
    for expected in ["terminal", "process", "execute_code", "session_search"] {
        assert!(names.contains(&expected.to_string()));
    }
    assert!(!hermes_home.path().join("sessions.db").exists());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let out = runtime.block_on(registry.dispatch_async("session_search", serde_json::json!({})));
    assert!(out.contains("\"mode\":\"recent\""));
    assert!(hermes_home.path().join("sessions.db").is_file());
    assert!(!home.path().join(".hermes").join("sessions.db").exists());
}

#[test]
fn builtin_registry_without_session_search_and_obstructed_db_path() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let desktop = tempfile::tempdir().expect("desktop data");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::set("HERMES_HOME", home.path().to_string_lossy().as_ref());

    let names = registered_all_names_with_data_dir(desktop.path().to_path_buf(), false);
    assert!(names.contains(&"terminal".to_string()));
    assert!(!names.contains(&"session_search".to_string()));
    assert!(!desktop.path().join("sessions.db").exists());

    std::fs::create_dir(desktop.path().join("sessions.db")).expect("create obstructing dir");
    let blocked = registered_all_names_with_data_dir(desktop.path().to_path_buf(), true);
    assert!(!blocked.contains(&"session_search".to_string()));
}

#[test]
fn no_builtin_tool_or_toolset_offers_rl_training_or_env_passthrough() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let hermes_home = tempfile::tempdir().expect("temp hermes home");
    let _hermes_home = EnvGuard::set("HERMES_HOME", hermes_home.path().to_string_lossy().as_ref());
    let names = registered_all_names_with_data_dir(hermes_home.path().to_path_buf(), true);
    assert!(names
        .iter()
        .all(|n| !n.starts_with("rl_") && n != "env_passthrough"));

    let toolsets = crate::toolset::ToolsetManager::new(Arc::new(ToolRegistry::new()));
    assert!(toolsets.resolve_toolset_unfiltered("rl_training").is_err());
    for composite in ["hermes-cli", "hermes-api-server", "system", "hermes-cron"] {
        let tools = toolsets
            .resolve_toolset_unfiltered(composite)
            .expect("toolset");
        assert!(
            tools
                .iter()
                .all(|t| !t.starts_with("rl_") && t != "env_passthrough"),
            "{composite}"
        );
    }
}

#[test]
fn x_search_is_in_no_platform_toolset_and_needs_xai_credentials() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let hp = home.path().to_string_lossy();
    let _env = [
        EnvGuard::set("HOME", hp.as_ref()),
        EnvGuard::set("HERMES_HOME", hp.as_ref()),
        EnvGuard::remove("HERMES_AUTH_FILE"),
        EnvGuard::remove("HERMES_XAI_API_KEY"),
        EnvGuard::remove("XAI_API_KEY"),
    ];
    let available = || {
        let registry = Arc::new(ToolRegistry::new());
        register_builtin_tools(
            &registry,
            Arc::new(MockTerminalBackend),
            Arc::new(MockSkillProvider),
        );
        registry.is_available("x_search")
    };
    assert!(!available(), "x_search offered without xAI credentials");
    let _key = EnvGuard::set("XAI_API_KEY", "xai-fixture-key");
    assert!(available(), "x_search missing with xAI credentials");

    let toolsets = crate::toolset::ToolsetManager::new(Arc::new(ToolRegistry::new()));
    for composite in [
        "hermes-cli",
        "hermes-acp",
        "hermes-cron",
        "hermes-api-server",
    ] {
        let tools = toolsets.resolve_toolset_unfiltered(composite).unwrap();
        assert!(!tools.contains(&"x_search".to_string()), "{composite}");
    }
    for name in ["x_search", "all"] {
        let tools = toolsets.resolve_toolset_unfiltered(name).unwrap();
        assert!(tools.contains(&"x_search".to_string()), "{name}");
    }
}

#[test]
fn non_empty_env_distinguishes_unset_blank_and_populated() {
    let _lock = lock_env();
    const KEY: &str = "HERMES_TEST_NON_EMPTY_ENV_PROBE";
    let _unset = EnvGuard::remove(KEY);
    assert_eq!(non_empty_env(KEY), None);
    let _blank = EnvGuard::set(KEY, "  \t ");
    assert_eq!(non_empty_env(KEY), None);
    let _populated = EnvGuard::set(KEY, "expected-value");
    assert_eq!(non_empty_env(KEY).as_deref(), Some("expected-value"));
}

#[test]
fn computer_use_availability_requires_local_backend_and_available_driver() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let exe = std::env::current_exe().expect("current exe");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _alias = EnvGuard::remove("TERMINAL_BACKEND");
    let _cua = EnvGuard::set("HERMES_CUA_DRIVER_CMD", exe.to_string_lossy().as_ref());

    let _local = EnvGuard::set("TERMINAL_ENV", "local");
    let reg = ToolRegistry::new();
    register_builtin_tools(
        &reg,
        Arc::new(MockTerminalBackend),
        Arc::new(MockSkillProvider),
    );
    assert!(reg.is_available("computer_use"));

    let _docker = EnvGuard::set("TERMINAL_ENV", "docker");
    assert!(!reg.is_available("computer_use"));
}

#[test]
fn data_dir_defaults_to_the_own_home_not_upstreams() {
    let _global_env = hermes_config::managed_gateway::test_lock::lock();
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::remove("HERMES_HOME");
    let _ultra_home = EnvGuard::remove("REFORMED_AGENT_HOME");
    assert_eq!(hermes_data_dir(), home.path().join(".reformed-agent"));
    assert!(!home.path().join(".hermes").exists());
}

#[test]
fn data_dir_and_default_writers_use_the_own_home_not_upstreams() {
    use crate::tools::memory::MemoryBackend;
    use crate::tools::todo::TodoBackend;

    let home = tempfile::tempdir().expect("temp home");
    let upstream = home.path().join(".hermes");
    std::fs::create_dir_all(upstream.join("memories")).expect("upstream home");
    std::fs::write(upstream.join("memories").join("MEMORY.md"), "upstream\n").expect("upstream");
    let (data_dir, memory, todos, sessions) = {
        let _global_env = hermes_config::managed_gateway::test_lock::lock();
        let _lock = lock_env();
        let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
        let _hermes_home = EnvGuard::remove("HERMES_HOME");
        let _ultra_home = EnvGuard::remove("REFORMED_AGENT_HOME");
        (
            hermes_data_dir(),
            c::FileMemoryBackend::new(),
            c::FileTodoBackend::default_path(),
            c::SqliteSessionSearchBackend::default_path(),
        )
    };
    let own = home.path().join(".reformed-agent");
    assert_eq!(data_dir, own);
    sessions.expect("sessions database");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    runtime
        .block_on(memory.add("memory", "own note"))
        .expect("memory add");
    runtime
        .block_on(todos.create("own task", None, None))
        .expect("todo create");

    assert!(std::fs::read_to_string(own.join("memories/MEMORY.md"))
        .unwrap()
        .contains("own note"));
    assert_eq!(
        std::fs::read_to_string(upstream.join("memories/MEMORY.md")).unwrap(),
        "upstream\n"
    );
    assert!(own.join("todos.json").is_file() && !upstream.join("todos.json").exists());
    assert!(own.join("sessions.db").is_file() && !upstream.join("sessions.db").exists());
}

#[test]
fn browser_tool_surface_exposes_current_commands_without_legacy_close() {
    let _lock = lock_env();
    let home = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
    let names = registered_names();
    for expected in BROWSER_TOOLS {
        assert!(
            names.contains(&(*expected).to_string()),
            "missing {expected}"
        );
    }
    assert!(!names.contains(&"browser_close".to_string()));
}

#[tokio::test]
async fn configured_spotify_and_homeassistant_and_mock_backends_work() {
    {
        let _lock = lock_env();
        let home = tempfile::tempdir().expect("temp home");
        let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
        let _sp = EnvGuard::set("HERMES_SPOTIFY_ACCESS_TOKEN", "test-spotify-token");
        let _ha_url = EnvGuard::set("HASS_URL", "http://127.0.0.1:8123");
        let _ha_tok = EnvGuard::set("HASS_TOKEN", "test-ha-token");
        let _openai = EnvGuard::set("OPENAI_API_KEY", "test-openai-key");
        assert!(registered_names().iter().any(|n| n == "ha_list_entities"));
    }
    let term = MockTerminalBackend;
    assert_eq!(
        term.execute_command("echo", None, None, false, false)
            .await
            .unwrap()
            .exit_code,
        0
    );
    assert!(term.read_file("a", None, None).await.unwrap().is_empty());
    term.write_file("a", "b").await.unwrap();
    assert!(!term.file_exists("a").await.unwrap());
    assert_eq!(term.list_processes().await.unwrap(), serde_json::json!([]));

    let skills = MockSkillProvider;
    assert_eq!(
        skills
            .create_skill("s", "c", Some("cat"))
            .await
            .unwrap()
            .name,
        "s"
    );
    assert!(skills.get_skill("s").await.unwrap().is_none());
    assert!(skills.list_skills().await.unwrap().is_empty());
    assert_eq!(skills.update_skill("s", "c2").await.unwrap().content, "c2");
    skills.delete_skill("s").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtin_memory_tool_exercises_runtime_context_provider() {
    let home = tempfile::tempdir().expect("temp home");
    let reg = ToolRegistry::new();
    {
        let _global_env = hermes_config::managed_gateway::test_lock::lock();
        let _lock = lock_env();
        let _home = EnvGuard::set("HOME", home.path().to_string_lossy().as_ref());
        let _hermes_home = EnvGuard::remove("HERMES_HOME");
        let _ultra_home = EnvGuard::remove("REFORMED_AGENT_HOME");
        let _cwd = EnvGuard::set("TERMINAL_CWD", home.path().to_string_lossy().as_ref());
        let _sid = EnvGuard::set("HERMES_SESSION_ID", "sess-test-1");
        register_builtin_tools(
            &reg,
            Arc::new(MockTerminalBackend),
            Arc::new(MockSkillProvider),
        );
    }
    let out = reg.dispatch(
        "memory",
        serde_json::json!({
            "action": "add",
            "target": "memory",
            "scope": "personal",
            "content": "builtin runtime provenance note"
        }),
    );
    assert!(
        out.contains("entry_id") || out.contains("memory_id"),
        "{out}"
    );

    let provider = build_memory_context_provider("s1".into(), Some("ws1".into()));
    let c1 = provider().expect("first ctx");
    let c2 = provider().expect("second ctx");
    assert_eq!((c1.turn_index, c2.turn_index), (1, 2));
    assert_eq!(c1.session_id, "s1");
    assert_eq!(c1.workspace_id.as_deref(), Some("ws1"));
    assert!(c1.recorded_at_unix_ms > 0);
}
