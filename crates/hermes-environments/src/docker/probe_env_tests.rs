use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::ffi::OsString;

use super::docker;
use super::probe_env::apply_docker_probe_env;
use super::probe_env::docker_probe_base_env;
use super::probe_env::docker_probe_env_from;
use super::probe_env::env_key_matches;
use super::probe_env::is_allowed_docker_probe_env_key;
use super::probe_env::DOCKER_CLIENT_ENV_KEYS;
use super::probe_env::PROBE_BASE_ENV_KEYS;
use hermes_core::subprocess::CommandNoWindowExt;
use tokio::process::Command as TokioCommand;

const CHILD_FLAG: &str = "HERMES_DOCKER_PROBE_ENV_TEST_CHILD";

const DOCKER_BLOCKED_KEYS: &str = "\
OPENAI_API_KEY \
ANTHROPIC_API_KEY \
GH_TOKEN \
GITHUB_TOKEN \
AWS_ACCESS_KEY_ID \
AWS_SECRET_ACCESS_KEY \
GOOGLE_APPLICATION_CREDENTIALS \
TELEGRAM_BOT_TOKEN \
HERMES_DASHBOARD_SESSION_TOKEN \
OP_SERVICE_ACCOUNT_TOKEN \
DOCKER_AUTH_CONFIG \
DOCKER_PASSWORD \
DOCKER_TOKEN \
DOCKER_CONTENT_TRUST_ROOT_PASSPHRASE \
DOCKER_CONTENT_TRUST_REPOSITORY_PASSPHRASE \
SSH_AUTH_SOCK \
HTTPS_PROXY \
LD_PRELOAD \
PM_PARENT_ONLY";

const CHILD_HOST_RUNTIME_KEYS: &str = "\
PATH HOME TMPDIR TMP TEMP SYSTEMROOT SYSTEMDRIVE WINDIR \
USERPROFILE APPDATA LOCALAPPDATA COMSPEC PATHEXT LLVM_PROFILE_FILE";

fn docker_blocked_entries() -> impl Iterator<Item = (&'static str, String)> {
    DOCKER_BLOCKED_KEYS
        .split_whitespace()
        .map(|key| (key, format!("docker-scrub-sentinel-{key}")))
}

fn expected_docker_child_vars() -> BTreeMap<&'static str, &'static str> {
    BTreeMap::from([
        ("DOCKER_HOST", "tcp://127.0.0.1:2375"),
        ("DOCKER_CONFIG", "/tmp/probe-docker-cfg"),
        ("DOCKER_CONTEXT", "probe-ctx"),
        ("DOCKER_TLS", "1"),
        ("DOCKER_TLS_VERIFY", "1"),
        ("DOCKER_CONTENT_TRUST", "1"),
        ("DOCKER_CONTENT_TRUST_SERVER", "https://trust.example.test"),
        ("DOCKER_CERT_PATH", "/tmp/probe-docker-certs"),
        ("XDG_RUNTIME_DIR", "/tmp/probe-xdg-run"),
    ])
}

#[cfg(windows)]
fn invalid_utf8_env_name() -> OsString {
    <OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[0xd800])
}

#[cfg(unix)]
fn invalid_utf8_env_name() -> OsString {
    <OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&[0xff]).to_os_string()
}

fn collect_uppercased_env_lines(raw_bytes: &[u8]) -> BTreeMap<String, String> {
    String::from_utf8_lossy(raw_bytes)
        .lines()
        .filter_map(|entry| entry.trim_end_matches('\r').split_once('='))
        .map(|(name, value)| (name.to_ascii_uppercase(), value.to_owned()))
        .collect()
}

fn spawnable_env_printer() -> TokioCommand {
    let (program, args) = if cfg!(windows) {
        ("cmd", ["/C", "set"])
    } else {
        ("sh", ["-c", "env"])
    };
    let mut cmd = TokioCommand::new(program);
    cmd.args(args).kill_on_drop(true).suppress_windows_console();
    cmd
}

fn build_isolated_child_command(test_name: &str) -> TokioCommand {
    let exe = std::env::current_exe().expect("test executable"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut cmd = TokioCommand::new(exe);
    cmd.env_clear()
        .kill_on_drop(true)
        .suppress_windows_console();
    for key in CHILD_HOST_RUNTIME_KEYS.split_whitespace() {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.env(CHILD_FLAG, "1").env("Docker_Api_Version", "1.45");
    for (key, val) in expected_docker_child_vars() {
        cmd.env(key, val);
    }
    for (key, val) in docker_blocked_entries() {
        cmd.env(key, val);
    }
    cmd.args(["--exact", test_name, "--color", "never"]);
    cmd
}

#[test]
fn docker_probe_allowlist_preserves_os_and_docker_keys_and_strips_secrets() {
    let mut input: Vec<(OsString, OsString)> = Vec::new();
    for &key in PROBE_BASE_ENV_KEYS
        .iter()
        .chain(DOCKER_CLIENT_ENV_KEYS.iter())
    {
        input.push((OsString::from(key), OsString::from(format!("val-{key}"))));
    }
    for (key, val) in docker_blocked_entries() {
        input.push((OsString::from(key), OsString::from(val)));
    }
    input.push((invalid_utf8_env_name(), OsString::from("bad-key-value")));

    let kept: BTreeMap<OsString, OsString> =
        docker_probe_env_from(input, false).into_iter().collect();
    for &key in PROBE_BASE_ENV_KEYS
        .iter()
        .chain(DOCKER_CLIENT_ENV_KEYS.iter())
    {
        assert_eq!(
            kept.get(OsStr::new(key)),
            Some(&OsString::from(format!("val-{key}"))),
            "expected allowed key {key} to be preserved"
        );
    }
    for (key, _) in docker_blocked_entries() {
        assert!(
            !kept.contains_key(OsStr::new(key)),
            "secret key {key} must be excluded from Docker probe env"
        );
    }
    assert!(
        !kept.contains_key(&invalid_utf8_env_name()),
        "non-Unicode env keys must be excluded"
    );
}

#[test]
fn docker_probe_case_matching_respects_platform_case_flag() {
    assert!(env_key_matches("PATH", "PATH", false));
    assert!(!env_key_matches("Path", "PATH", false));
    assert!(env_key_matches("Path", "PATH", true));
    assert!(env_key_matches("SystemRoot", "SYSTEMROOT", true));
    assert!(!env_key_matches("openai_api_key", "PATH", true));

    assert!(is_allowed_docker_probe_env_key("DOCKER_HOST", false));
    assert!(!is_allowed_docker_probe_env_key("docker_host", false));
    assert!(is_allowed_docker_probe_env_key("docker_host", true));
    assert!(!is_allowed_docker_probe_env_key("OPENAI_API_KEY", true));

    let mixed = [
        ("Path", "C:\\Windows\\System32"),
        ("SystemRoot", "C:\\Windows"),
        ("docker_host", "npipe:////./pipe/docker_engine"),
        ("openai_api_key", "test-openai-placeholder"),
    ];
    let sensitive = docker_probe_env_from(mixed, false);
    assert!(
        sensitive.is_empty(),
        "case-sensitive mode rejects mixed case"
    );

    let insensitive: BTreeMap<OsString, OsString> =
        docker_probe_env_from(mixed, true).into_iter().collect();
    assert_eq!(insensitive.len(), 3);
    assert!(insensitive.contains_key(OsStr::new("Path")));
    assert!(insensitive.contains_key(OsStr::new("SystemRoot")));
    assert!(insensitive.contains_key(OsStr::new("docker_host")));
    assert!(!insensitive.contains_key(OsStr::new("openai_api_key")));
}

#[test]
fn docker_command_builder_applies_allowlisted_probe_env() {
    let cmd = docker(["--version"]);
    assert_eq!(cmd.as_std().get_program(), OsStr::new("docker"));
    let args: Vec<&OsStr> = cmd.as_std().get_args().collect();
    assert_eq!(args, [OsStr::new("--version")]);
    let configured_keys: Vec<String> = cmd
        .as_std()
        .get_envs()
        .filter_map(|(k, v)| v.map(|_| k.to_string_lossy().to_ascii_uppercase()))
        .collect();
    assert!(
        !configured_keys.is_empty(),
        "docker command must explicitly populate allowlisted env vars"
    );
    for (secret, _) in docker_blocked_entries() {
        assert!(
            !configured_keys.iter().any(|k| k == secret),
            "docker command must not pass secret {secret}"
        );
    }
}

fn verify_child_builder_envs() {
    let base: BTreeMap<String, String> = docker_probe_base_env()
        .into_iter()
        .map(|(k, v)| {
            (
                k.to_string_lossy().to_ascii_uppercase(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    for (key, val) in expected_docker_child_vars() {
        assert_eq!(base.get(key).map(String::as_str), Some(val));
    }
    let expected_mixed = cfg!(windows).then_some("1.45");
    assert_eq!(
        base.get("DOCKER_API_VERSION").map(String::as_str),
        expected_mixed
    );
    assert!(!base.contains_key("OPENAI_API_KEY"));
    assert!(!base.contains_key(CHILD_FLAG));

    let docker_cmd = docker(["inspect", "--format", "{{.Id}}", "--", "abc"]);
    let docker_envs: BTreeMap<String, Option<String>> = docker_cmd
        .as_std()
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().to_ascii_uppercase(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect();
    assert_eq!(
        docker_envs.get("DOCKER_HOST"),
        Some(&Some("tcp://127.0.0.1:2375".to_string()))
    );
    assert!(!docker_envs.contains_key("OPENAI_API_KEY"));
}

async fn verify_child_spawned_env() {
    let mut probe = spawnable_env_printer();
    apply_docker_probe_env(&mut probe);
    let output = probe.output().await.expect("spawn env dump child");
    assert!(output.status.success(), "env dump child failed");
    let child_env = collect_uppercased_env_lines(&output.stdout);

    for (key, val) in expected_docker_child_vars() {
        assert_eq!(child_env.get(key).map(String::as_str), Some(val));
    }
    assert!(child_env.contains_key("PATH"), "child must receive PATH");
    assert!(
        !child_env.contains_key(CHILD_FLAG),
        "test-only child marker must be cleared"
    );
    let raw_stdout = String::from_utf8_lossy(&output.stdout);
    for (secret_key, secret_val) in docker_blocked_entries() {
        assert!(
            !child_env.contains_key(secret_key),
            "spawned probe child leaked secret key {secret_key}"
        );
        assert!(
            !raw_stdout.contains(secret_val.as_str()),
            "spawned probe child leaked secret value for {secret_key}"
        );
    }
}

#[tokio::test]
async fn spawned_docker_probe_subprocess_strips_parent_secrets_and_keeps_docker_env() {
    if std::env::var_os(CHILD_FLAG).is_some() {
        verify_child_builder_envs();
        verify_child_spawned_env().await;
        return;
    }
    let (_, test_module) = module_path!().split_once("::").expect("nested test module");
    let test_name = format!(
        "{test_module}::spawned_docker_probe_subprocess_strips_parent_secrets_and_keeps_docker_env"
    );
    let output = build_isolated_child_command(&test_name)
        .output()
        .await
        .expect("run isolated child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed; 0 failed"),
        "isolated Docker probe test exited {}:\n{stdout}\n{stderr}",
        output.status
    );
}
