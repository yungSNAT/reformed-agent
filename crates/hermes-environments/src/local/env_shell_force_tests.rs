use super::{
    is_forceable_subprocess_env, scrub_subprocess_env, should_strip_subprocess_env, TokioCommand,
};
use hermes_core::subprocess_env::{
    parse_subprocess_env_passthrough, SUBPROCESS_ENV_FORCE_TARGETS_VAR,
    SUBPROCESS_ENV_PASSTHROUGH_VAR,
};

#[test]
fn forceable_guard_blocks_onepassword_tier1_and_control_vars_while_keeping_tier2() {
    for blocked in [
        "",
        "OP_SESSION",
        "OP_SESSION_my",
        "OP_CONNECT_TOKEN",
        "OP_CONNECT_HOST",
        "OP_SERVICE_ACCOUNT_TOKEN",
        "TELEGRAM_BOT_TOKEN",
        "HERMES_KANBAN_TASK",
        "_HERMES_FORCE_OP_CONNECT_TOKEN",
        SUBPROCESS_ENV_PASSTHROUGH_VAR,
        SUBPROCESS_ENV_FORCE_TARGETS_VAR,
        "OP_SESSIONX",
    ] {
        assert!(
            !is_forceable_subprocess_env(blocked),
            "{blocked} must not be forceable"
        );
    }
    assert!(should_strip_subprocess_env("OP_SESSION_my"));
    assert!(should_strip_subprocess_env("OP_CONNECT_TOKEN"));
    assert!(should_strip_subprocess_env(SUBPROCESS_ENV_FORCE_TARGETS_VAR));
    assert!(!should_strip_subprocess_env("OP_SESSIONX"));
    assert!(is_forceable_subprocess_env("OPENAI_API_KEY"));

    let passthrough = parse_subprocess_env_passthrough(
        "OP_SESSION_my,OP_CONNECT_TOKEN,_HERMES_FORCE_OP_CONNECT_TOKEN,OP_SESSIONX",
    );
    assert!(!passthrough.contains("OP_SESSION_my"));
    assert!(!passthrough.contains("OP_CONNECT_TOKEN"));
    assert!(!passthrough.contains("_HERMES_FORCE_OP_CONNECT_TOKEN"));
    assert!(passthrough.contains("OP_SESSIONX"));
}

fn assert_scrubbed_control_sentinels() {
    let mut cmd = TokioCommand::new("true");
    scrub_subprocess_env(
        &mut cmd,
        &[
            "_HERMES_FORCE_OP_CONNECT_TOKEN".to_string(),
            SUBPROCESS_ENV_PASSTHROUGH_VAR.to_string(),
            SUBPROCESS_ENV_FORCE_TARGETS_VAR.to_string(),
        ],
    );
    let entries: Vec<(String, Option<String>)> = cmd
        .as_std()
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect();
    for removed in [
        "_HERMES_FORCE_OP_CONNECT_TOKEN",
        "_HERMES_FORCE__HERMES_FORCE_OP_CONNECT_TOKEN",
        SUBPROCESS_ENV_PASSTHROUGH_VAR,
        SUBPROCESS_ENV_FORCE_TARGETS_VAR,
    ] {
        assert!(
            entries.iter().any(|(k, v)| k == removed && v.is_none()),
            "{removed} must be removed: {entries:?}"
        );
    }
    assert!(entries.iter().all(|(_, v)| {
        !matches!(
            v.as_deref(),
            Some("sentinel-local-wrap" | "sentinel-local-doubled")
        )
    }));
}

#[test]
fn scrub_subprocess_env_blocks_passthrough_and_doubled_force_control_sentinels() {
    const CHILD_FLAG: &str = "HERMES_LOCAL_ENV_CONTROL_GUARD_CHILD";
    if std::env::var_os(CHILD_FLAG).is_none() {
        let profile = std::env::var_os("LLVM_PROFILE_FILE");
        let qualified = concat!(
            module_path!(),
            "::scrub_subprocess_env_blocks_passthrough_and_doubled_force_control_sentinels"
        );
        let (_, test_name) = qualified.split_once("::").expect("test name");
        let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", test_name, "--test-threads=1"])
            .envs(profile.iter().map(|file| ("LLVM_PROFILE_FILE", file)))
            .env(CHILD_FLAG, "1")
            .env("_HERMES_FORCE_OP_CONNECT_TOKEN", "sentinel-local-wrap")
            .env(
                "_HERMES_FORCE__HERMES_FORCE_OP_CONNECT_TOKEN",
                "sentinel-local-doubled",
            )
            .env(
                "_HERMES_FORCE_HERMES_SUBPROCESS_ENV_PASSTHROUGH",
                "OP_SESSION_work",
            )
            .env(
                "_HERMES_FORCE_HERMES_SUBPROCESS_FORCE_TARGETS",
                "OP_SESSION_work",
            )
            .env(
                SUBPROCESS_ENV_PASSTHROUGH_VAR,
                "_HERMES_FORCE_OP_CONNECT_TOKEN,HERMES_SUBPROCESS_FORCE_TARGETS",
            )
            .output()
            .expect("run child test");
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(child.status.success() && stdout.contains("1 passed"), "{stdout}");
        return;
    }
    assert_scrubbed_control_sentinels();
}

#[cfg(unix)]
#[test]
fn unix_shell_cleanup_unsets_tier1_and_kanban_despite_exemptions_while_keeping_tier2_and_scope() {
    use super::shell_env_cleanup_snippet;
    use hermes_core::subprocess_env::SUBPROCESS_ALWAYS_STRIP_KEYS;

    let snippet = shell_env_cleanup_snippet(&[
        "OPENAI_API_KEY".to_string(),
        "OP_SESSION_work".to_string(),
        "OP_CONNECT_TOKEN".to_string(),
    ]);
    for key in SUBPROCESS_ALWAYS_STRIP_KEYS {
        assert!(
            snippet.contains(&format!(" {key}")),
            "missing unconditional unset for Tier-1 key {key}"
        );
    }
    for exempt_var in [SUBPROCESS_ENV_PASSTHROUGH_VAR, SUBPROCESS_ENV_FORCE_TARGETS_VAR] {
        let script = format!(
            "export OP_SESSION_work=s1 OP_CONNECT_TOKEN=s2 GH_TOKEN=s3 \
             HERMES_KANBAN_TASK=t1 HERMES_KANBAN_WORKER_SCOPE=main/K-1 \
             OPENAI_API_KEY=tier2-ok _HERMES_FORCE_OP_CONNECT_TOKEN=s4 \
             {exempt_var}='OP_SESSION_work OP_CONNECT_TOKEN GH_TOKEN HERMES_KANBAN_TASK OPENAI_API_KEY _HERMES_FORCE_OP_CONNECT_TOKEN'; \
             {snippet} \
             printf '%s|%s|%s|%s|%s|%s|%s|%s' \
             \"${{OP_SESSION_work:-}}\" \"${{OP_CONNECT_TOKEN:-}}\" \"${{GH_TOKEN:-}}\" \
             \"${{HERMES_KANBAN_TASK:-}}\" \"${{_HERMES_FORCE_OP_CONNECT_TOKEN:-}}\" \
             \"${{HERMES_SUBPROCESS_FORCE_TARGETS:-}}\" \"${{OPENAI_API_KEY:-}}\" \
             \"${{HERMES_KANBAN_WORKER_SCOPE:-}}\""
        );
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .expect("run shell cleanup");
        assert!(out.status.success(), "{:?}", out.stderr);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "||||||tier2-ok|main/K-1",
            "exempt_var={exempt_var}"
        );
    }
}
