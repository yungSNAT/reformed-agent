// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use hermes_config::managed_gateway::test_lock;

#[cfg(unix)]
#[tokio::test]
async fn signalled_command_reports_no_exit_code() {
    let mut cmd = TokioCommand::new("sh");
    cmd.args(["-c", "kill -KILL $$"]);
    let (exit_code, _, _) = run_code_command("sh", &mut cmd, None).await.unwrap();
    assert_eq!(exit_code, -1);
}

#[tokio::test]
async fn missing_language_does_not_default_to_python() {
    let backend = LocalCodeExecutionBackend::default();
    let err = backend
        .execute("print(1)", None, Some(1))
        .await
        .expect_err("missing language should fail");
    assert!(err
        .to_string()
        .contains("does not default to Python in the Rust-only runtime"));
}

#[tokio::test]
async fn python_execution_is_disabled() {
    let backend = LocalCodeExecutionBackend::default();
    let err = backend
        .execute("print(1)", Some("python"), Some(1))
        .await
        .expect_err("python should fail");
    assert!(err.to_string().contains("Python execution is disabled"));
}

#[test]
fn profile_home_mode_sets_home_for_shell_snippets() {
    let _global_env = test_lock::lock();
    let real = tempfile::tempdir().expect("real home");
    let hermes = tempfile::tempdir().expect("hermes home");
    let _home = EnvGuard::set("HOME", real.path().to_string_lossy().as_ref());
    let _real_home = EnvGuard::set("HERMES_REAL_HOME", real.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::set("HERMES_HOME", hermes.path().to_string_lossy().as_ref());
    let _mode_prev = EnvGuard::set("TERMINAL_HOME_MODE", "real");
    let _mode = EnvGuard::set("TERMINAL_HOME_MODE", "profile");
    let backend = LocalCodeExecutionBackend::default();

    let runtime = test_runtime();
    // An MSYS bash on Windows prints HOME in its POSIX form, so prove
    // which directory HOME names by writing a file through it.
    let raw = runtime.block_on(async {
        backend
            .execute(
                "printf home-probe > \"$HOME/home-probe\" && printf '%s' \"$HERMES_REAL_HOME\"",
                Some("bash"),
                Some(5),
            )
            .await
    });
    let raw = raw.expect("bash should run");
    let payload: serde_json::Value = serde_json::from_str(&raw).expect("json payload");
    assert_eq!(
        payload["stdout"].as_str().expect("stdout string"),
        real.path().display().to_string()
    );
    assert_eq!(
        std::fs::read_to_string(hermes.path().join("home").join("home-probe"))
            .expect("probe written through HOME"),
        "home-probe"
    );
}

/// Sets `OPENAI_API_KEY` to `canary` with no passthrough in force (an
/// empty `HERMES_HOME`, so no configured list), runs `setup`, then returns
/// what model code sees for it. Callers hold `test_lock`.
fn openai_key_seen_by_model_code(canary: &str, setup: impl FnOnce()) -> String {
    let home = tempfile::tempdir().expect("tempdir");
    let _home = EnvGuard::set("HERMES_HOME", home.path().to_str().expect("utf8 tempdir"));
    crate::tools::env_passthrough::reset_config_passthrough_cache_for_tests();
    let _key = EnvGuard::set("OPENAI_API_KEY", canary);
    let _force = EnvGuard::remove("_HERMES_FORCE_OPENAI_API_KEY");
    crate::tools::env_passthrough::clear_env_passthrough();
    let _pass = EnvGuard::remove("HERMES_SUBPROCESS_ENV_PASSTHROUGH");
    hermes_core::runtime_env::clear_override("HERMES_SUBPROCESS_ENV_PASSTHROUGH");
    setup();
    let runtime = test_runtime();
    let raw = runtime
        .block_on(LocalCodeExecutionBackend::default().execute(
            "printf '%s' \"${OPENAI_API_KEY:-absent}\"",
            Some("bash"),
            Some(5),
        ))
        .expect("bash should run");
    crate::tools::env_passthrough::clear_env_passthrough();
    let payload: serde_json::Value = serde_json::from_str(&raw).expect("json payload");
    payload["stdout"]
        .as_str()
        .expect("stdout string")
        .to_string()
}

#[test]
fn model_code_does_not_see_provider_credentials() {
    let _global_env = test_lock::lock();
    assert_eq!(openai_key_seen_by_model_code("sk-canary", || {}), "absent");
}

#[test]
fn model_code_sees_credentials_the_user_passed_through() {
    let _global_env = test_lock::lock();
    let seen = openai_key_seen_by_model_code("sk-canary", || {
        std::env::set_var("HERMES_SUBPROCESS_ENV_PASSTHROUGH", "OPENAI_API_KEY");
    });
    assert_eq!(seen, "sk-canary");
}

#[test]
fn model_code_sees_credentials_on_the_passthrough_list() {
    let _global_env = test_lock::lock();
    let seen = openai_key_seen_by_model_code("sk-canary", || {
        crate::tools::env_passthrough::register_env_passthrough(["OPENAI_API_KEY"]);
        // Only the list, not the variable it is mirrored to.
        std::env::remove_var("HERMES_SUBPROCESS_ENV_PASSTHROUGH");
    });
    assert_eq!(seen, "sk-canary");
}

fn sub(root: &std::path::Path, segs: &[&str]) -> std::path::PathBuf {
    segs.iter().fold(root.to_path_buf(), |p, s| p.join(s))
}

#[test]
fn subprocess_env_preserves_msix_git_rewrite_without_leaking_secrets() {
    let _global_env = test_lock::lock();
    let tmp = tempfile::tempdir().expect("tempdir");
    let pkg_cmd = sub(tmp.path(), &["WindowsApps", "Pkg", "git", "cmd"]);
    let copy_cmd = sub(tmp.path(), &["hermes", "tools", "git", "cmd"]);
    for dir in [&pkg_cmd, &copy_cmd] {
        std::fs::create_dir_all(dir).expect("mkdir");
        std::fs::write(dir.join("git.exe"), b"stub").expect("git");
    }
    let _oai = EnvGuard::set("OPENAI_API_KEY", "canary-oai");
    let _ant = EnvGuard::set("ANTHROPIC_API_KEY", "canary-ant");
    let _or = EnvGuard::set("OPENROUTER_API_KEY", "canary-or");
    let _gh = EnvGuard::set("GH_TOKEN", "canary-gh");
    let hermes = tmp.path().join("hermes");
    let _home = EnvGuard::set("HERMES_HOME", hermes.to_str().expect("utf8 hermes home"));
    let mut env = prepare_code_subprocess_env(&BTreeSet::new());
    for key in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENROUTER_API_KEY",
        "GH_TOKEN",
    ] {
        assert!(!env.keys().any(|k| k.eq_ignore_ascii_case(key)), "{key}");
    }
    env.insert("PATH".into(), pkg_cmd.display().to_string());
    apply_msix_git_path_in_env(
        &mut env,
        Some(';'),
        Some(&hermes),
        std::path::Path::is_file,
        std::path::Path::is_dir,
    );
    assert_eq!(env["PATH"], copy_cmd.display().to_string());
    assert_eq!(resolve_interpreter("node", "node", None, &env), "node");
}

#[test]
fn windows_shell_resolution_skips_system32_windowsapps_and_uses_git_siblings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let (sys32, apps, git) = (
        root.join("System32"),
        root.join("WindowsApps"),
        root.join("Git"),
    );
    for rel in [
        sys32.join("bash.exe"),
        apps.join("bash.exe"),
        sub(&git, &["cmd", "git.exe"]),
        sub(&git, &["usr", "bin", "bash.exe"]),
    ] {
        std::fs::create_dir_all(rel.parent().expect("fixture parent")).expect("mkdir");
        std::fs::write(rel, b"stub").expect("write");
    }
    let pick = |lang, env: &BTreeMap<String, String>, sep| {
        resolve_windows_shell_or_default(lang, "bash", env, sep, std::path::Path::is_file)
    };
    let mut env = BTreeMap::new();
    assert_eq!(pick("bash", &env, Some(';')), "bash");
    env.insert(
        "Path".into(),
        format!(
            ";rel;\\\\u\\s;{};{};\"{}\"",
            sys32.display(),
            apps.display(),
            git.join("cmd").display()
        ),
    );
    assert_eq!(pick("bash", &env, None), "bash");
    let usr_bash = sub(&git, &["usr", "bin", "bash.exe"]);
    assert_eq!(pick("bash", &env, Some(';')), usr_bash.to_string_lossy());
    assert_eq!(pick("sh", &env, Some(';')), usr_bash.to_string_lossy());
    let direct_sh = sub(&git, &["bin", "sh.exe"]);
    std::fs::create_dir_all(direct_sh.parent().expect("bin parent")).expect("bin");
    std::fs::write(&direct_sh, b"stub").expect("sh");
    env.insert(
        "Path".into(),
        format!("{};{}", sys32.display(), git.join("bin").display()),
    );
    assert_eq!(pick("sh", &env, Some(';')), direct_sh.to_string_lossy());
    env.insert("Path".into(), root.join("empty").display().to_string());
    assert_eq!(pick("bash", &env, Some(';')), "bash");
}

fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
}

#[test]
fn resolve_language_spec_maps_supported_and_rejects_unsupported() {
    for (input, expected) in [
        ("javascript", ("javascript", "node", "-e")),
        ("js", ("js", "node", "-e")),
        ("node", ("node", "node", "-e")),
        ("typescript", ("typescript", "npx", "")),
        ("ts", ("ts", "npx", "")),
        ("bash", ("bash", "bash", "-c")),
        ("sh", ("sh", "bash", "-c")),
    ] {
        assert_eq!(
            resolve_language_spec(Some(input)).expect("supported language"),
            expected
        );
    }
    assert!(resolve_language_spec(Some("python3")).is_err());
}

#[test]
fn the_real_home_follows_userprofile_when_home_is_empty() {
    let _global_env = test_lock::lock();
    let real = tempfile::tempdir().expect("real home");
    let _real_home = EnvGuard::remove("HERMES_REAL_HOME");
    let _mode = EnvGuard::set("TERMINAL_HOME_MODE", "real");
    let _home = EnvGuard::set("HOME", "");
    let _profile = EnvGuard::set("USERPROFILE", real.path().to_string_lossy().as_ref());
    assert_eq!(code_subprocess_home().as_deref(), Some(real.path()));
}

#[test]
fn profile_home_fallback_and_temp_write_errors() {
    let _global_env = test_lock::lock();
    let real = tempfile::tempdir().expect("real home");
    let hermes = tempfile::tempdir().expect("hermes home");
    let blocking_file = hermes.path().join("home");
    std::fs::write(&blocking_file, b"not a dir").expect("blocking file");
    let _real_home = EnvGuard::set("HERMES_REAL_HOME", real.path().to_string_lossy().as_ref());
    let _hermes_home = EnvGuard::set("HERMES_HOME", hermes.path().to_string_lossy().as_ref());
    let _mode = EnvGuard::set("TERMINAL_HOME_MODE", "profile");
    assert_eq!(code_subprocess_home(), Some(real.path().to_path_buf()));

    let runtime = test_runtime();
    let backend = LocalCodeExecutionBackend::default();
    let bad_tmp = blocking_file.join("nested");
    let err = runtime
        .block_on(backend.execute_in(
            "console.log(1)",
            Some("typescript"),
            Some(1),
            &bad_tmp,
            None,
        ))
        .expect_err("unwritable temp dir should fail");
    assert!(err.to_string().contains("Failed to write temp file"));
}

#[test]
fn spawn_unsupported_language_and_timeout_errors() {
    let _global_env = test_lock::lock();
    let real = tempfile::tempdir().expect("real home");
    let runtime = test_runtime();
    let backend = LocalCodeExecutionBackend::default();
    let missing = Some("/nonexistent/hermes-missing-interpreter");

    for (code, lang, timeout, interpreter, expected_substr) in [
        (
            "console.log(1)",
            "typescript",
            1,
            missing,
            "Failed to spawn",
        ),
        ("echo hi", "bash", 1, missing, "Failed to spawn"),
        ("x", "cobol", 1, None, "Unsupported language: cobol"),
    ] {
        let err = runtime
            .block_on(backend.execute_in(code, Some(lang), Some(timeout), real.path(), interpreter))
            .expect_err("invalid interpreter or language should fail");
        assert!(err.to_string().contains(expected_substr));
    }

    let zero_err = runtime
        .block_on(backend.execute_in("echo nope", Some("bash"), Some(0), real.path(), None))
        .expect_err("explicit timeout=0 must fail closed");
    assert!(matches!(zero_err, ToolError::InvalidParams(_)));

    let timeout_err = runtime
        .block_on(backend.execute_in("sleep 3", Some("bash"), Some(1), real.path(), None))
        .expect_err("1s timeout should expire on sleep 3");
    assert!(
        matches!(timeout_err, ToolError::Timeout(ref msg) if msg.contains("timed out after 1s"))
    );
}

#[test]
fn backend_builders_and_unbounded_default_timeout_behaviour() {
    let _global_env = test_lock::lock();
    let default_backend = LocalCodeExecutionBackend::default();
    assert_eq!(default_backend.default_timeout_secs(), 30);
    assert_eq!(default_backend.max_tool_calls(), None);

    let configured = LocalCodeExecutionBackend::new(45)
        .with_default_timeout_secs(0)
        .with_max_tool_calls(Some(12));
    assert_eq!(configured.default_timeout_secs(), 0);
    assert_eq!(configured.max_tool_calls(), Some(12));

    let cleared = configured.with_max_tool_calls(None);
    assert_eq!(cleared.max_tool_calls(), None);

    let runtime = test_runtime();
    let raw = runtime
        .block_on(cleared.execute("printf unbounded-ok", Some("bash"), None))
        .expect("default_timeout_secs=0 must run unbounded instead of timing out immediately");
    let payload: serde_json::Value = serde_json::from_str(&raw).expect("json payload");
    assert_eq!(payload["exit_code"], 0);
    assert_eq!(payload["stdout"], "unbounded-ok");
    assert_eq!(payload["stderr"], "");
    assert_eq!(payload["language"], "bash");

    let zero_err = runtime
        .block_on(cleared.execute("printf nope", Some("bash"), Some(0)))
        .expect_err("explicit timeout=0 must fail closed even on unbounded backend");
    assert!(matches!(zero_err, ToolError::InvalidParams(_)));
}

struct EnvGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let original = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, original }
    }

    fn remove(key: &'static str) -> Self {
        let original = std::env::var(key).ok();
        std::env::remove_var(key);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.original {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}
