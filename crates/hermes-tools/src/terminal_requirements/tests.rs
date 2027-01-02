// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeMap;
use std::ffi::OsString;
#[cfg(unix)]
use std::process::Command;
use std::sync::{MutexGuard, PoisonError};

use super::*;
use crate::test_env::lock_env;

const SAMPLE_PROBE_ENV: &[(&str, &str)] = &[
    ("PATH", "/usr/bin"),
    ("HOME", "/home/probe"),
    ("USERPROFILE", "C:\\Users\\probe"),
    ("SYSTEMROOT", "C:\\Windows"),
    ("WINDIR", "C:\\Windows"),
    ("PATHEXT", ".COM;.EXE;.CMD"),
    ("TMP", "/tmp"),
    ("TEMP", "/tmp"),
    ("TMPDIR", "/tmp"),
    ("LANG", "C.UTF-8"),
    ("LC_ALL", "C.UTF-8"),
    ("LC_COLLATE", "C"),
    ("LC_MESSAGES", "C"),
    ("LC_MONETARY", "C"),
    ("LC_NUMERIC", "C"),
    ("LC_TIME", "C"),
    ("LC_PRIVATE_TOKEN", "synthetic"),
    ("LC_CTYPE", "C.UTF-8"),
    ("LC_", "empty-suffix-rejected"),
    ("XDG_RUNTIME_DIR", "/run/user/1000"),
    ("DOCKER_HOST", "unix:///var/run/docker.sock"),
    ("DOCKER_TLS", "1"),
    ("DOCKER_TLS_VERIFY", "1"),
    ("DOCKER_CERT_PATH", "/probe/certs"),
    ("DOCKER_CONFIG", "/probe/config"),
    ("DOCKER_CONTEXT", "default"),
    ("CONTAINER_HOST", "unix:///run/podman.sock"),
    ("SSH_AUTH_SOCK", "/tmp/ssh-agent.sock"),
    ("HTTP_PROXY", "http://127.0.0.1:8080"),
    ("http_proxy", "http://127.0.0.1:8081"),
    ("HTTPS_PROXY", "http://127.0.0.1:8443"),
    ("https_proxy", "http://127.0.0.1:8444"),
    ("NO_PROXY", "localhost,127.0.0.1"),
    ("no_proxy", "localhost,127.0.0.1"),
    ("Http_Proxy", "http://127.0.0.1:8082"),
    ("SystemRoot", "C:\\Windows"),
    ("Path", "C:\\Windows\\System32"),
    ("lc_messages", "C"),
    ("OPENAI_API_KEY", "synthetic-openai-value"),
    ("GH_TOKEN", "synthetic-gh-value"),
    ("ANTHROPIC_API_KEY", "synthetic-anthropic-value"),
    ("AWS_SECRET_ACCESS_KEY", "synthetic-aws-value"),
    ("MINIMAX_API_KEY", "synthetic-minimax-value"),
    ("TOOL_GATEWAY_USER_TOKEN", "synthetic-gateway-value"),
    ("MODAL_TOKEN_SECRET", "synthetic-modal-value"),
    ("DAYTONA_API_KEY", "synthetic-daytona-value"),
];

struct EnvGuard {
    key: &'static str,
    original: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let original = env::var(key).ok();
        env::set_var(key, value);
        Self { key, original }
    }

    fn remove(key: &'static str) -> Self {
        let original = env::var(key).ok();
        env::remove_var(key);
        Self { key, original }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.original {
            env::set_var(self.key, value);
        } else {
            env::remove_var(self.key);
        }
    }
}

struct CleanTerminalEnv {
    _guards: Vec<EnvGuard>,
    _url_env: MutexGuard<'static, ()>,
    _env: MutexGuard<'static, ()>,
    _gw: MutexGuard<'static, ()>,
}

impl CleanTerminalEnv {
    fn acquire() -> Self {
        let _gw = hermes_config::managed_gateway::test_lock::lock();
        let _env = lock_env();
        let _url_env = crate::tools::url_safety::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let _guards = clear_terminal_env();
        Self {
            _guards,
            _url_env,
            _env,
            _gw,
        }
    }
}

const CLEAR_ENV_KEYS: &str = "TERMINAL_ENV TERMINAL_BACKEND TERMINAL_MODAL_MODE \
    TERMINAL_SSH_HOST TERMINAL_SSH_USER DAYTONA_API_KEY MODAL_TOKEN_ID MODAL_TOKEN_SECRET \
    HOME USERPROFILE HERMES_ENABLE_NOUS_MANAGED_TOOLS TOOL_GATEWAY_USER_TOKEN \
    TOOL_GATEWAY_DOMAIN TOOL_GATEWAY_SCHEME MODAL_GATEWAY_URL";

fn clear_terminal_env() -> Vec<EnvGuard> {
    CLEAR_ENV_KEYS
        .split_ascii_whitespace()
        .map(EnvGuard::remove)
        .collect()
}

fn filtered_sample_map(case_insensitive: bool) -> BTreeMap<String, String> {
    let sample = SAMPLE_PROBE_ENV
        .iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    filter_probe_env(sample, case_insensitive)
        .into_iter()
        .map(|(k, v)| {
            (
                k.into_string().expect("utf8 key"),
                v.into_string().expect("utf8 value"),
            )
        })
        .collect()
}

struct SecretProbeEnv {
    // Restore probe variables before `_clean` releases the shared env locks.
    _guards: Vec<EnvGuard>,
    _clean: CleanTerminalEnv,
}

fn acquire_secret_probe_env(docker_host: &str) -> SecretProbeEnv {
    let _clean = CleanTerminalEnv::acquire();
    let _guards = vec![
        EnvGuard::set("OPENAI_API_KEY", "synthetic-openai-probe"),
        EnvGuard::set("GH_TOKEN", "synthetic-gh-probe"),
        EnvGuard::set("DOCKER_HOST", docker_host),
        EnvGuard::set("DOCKER_CONTEXT", "probe-ctx"),
        EnvGuard::set("LC_ALL", "C.UTF-8"),
        EnvGuard::set("HTTP_PROXY", "http://127.0.0.1:8080"),
        EnvGuard::set("HTTPS_PROXY", "http://127.0.0.1:8443"),
        EnvGuard::set("NO_PROXY", "localhost,127.0.0.1"),
        #[cfg(unix)]
        EnvGuard::set("http_proxy", "http://127.0.0.1:8081"),
    ];
    SecretProbeEnv { _guards, _clean }
}

#[cfg(unix)]
const EXPECTED_PROXY_VARS: &[&str] = &[
    "HTTP_PROXY=http://127.0.0.1:8080",
    "http_proxy=http://127.0.0.1:8081",
    "HTTPS_PROXY=http://127.0.0.1:8443",
    "NO_PROXY=localhost,127.0.0.1",
];
#[cfg(windows)]
const EXPECTED_PROXY_VARS: &[&str] = &[
    "HTTP_PROXY=HTTP://127.0.0.1:8080",
    "HTTPS_PROXY=HTTP://127.0.0.1:8443",
    "NO_PROXY=LOCALHOST,127.0.0.1",
];

fn assert_probe_env_scrubbed(captured: &str, docker_host: &str) {
    let upper = captured.to_ascii_uppercase();
    assert!(!upper.contains("OPENAI_API_KEY="), "{captured}");
    assert!(!upper.contains("GH_TOKEN="), "{captured}");
    assert!(!captured.contains("synthetic-openai-probe"), "{captured}");
    assert!(!captured.contains("synthetic-gh-probe"), "{captured}");
    assert!(
        captured.contains(&format!("DOCKER_HOST={docker_host}")),
        "{captured}"
    );
    assert!(captured.contains("DOCKER_CONTEXT=probe-ctx"), "{captured}");
    assert!(captured.contains("LC_ALL=C.UTF-8"), "{captured}");
    let proxy_hay = if cfg!(windows) {
        upper.as_str()
    } else {
        captured
    };
    for needle in EXPECTED_PROXY_VARS {
        assert!(proxy_hay.contains(needle), "missing {needle}: {captured}");
    }
}

fn assert_reason_contains(report: &TerminalRequirementReport, needle: &str) {
    assert!(!report.available, "expected unavailable: {report:?}");
    let reason = report.reason.as_deref().unwrap_or_default();
    assert!(reason.contains(needle), "expected '{needle}' in '{reason}'");
}

pub(super) fn verify_ssh_requires_host_and_user() {
    let _env = CleanTerminalEnv::acquire();
    let _term = EnvGuard::set("TERMINAL_ENV", "ssh");
    assert_reason_contains(
        &terminal_requirements_report(),
        "TERMINAL_SSH_HOST and TERMINAL_SSH_USER",
    );

    let _host = EnvGuard::set("TERMINAL_SSH_HOST", "example.invalid");
    let _user = EnvGuard::set("TERMINAL_SSH_USER", "hermes");
    assert!(terminal_requirements_report().available);
}

pub(super) fn verify_modal_managed_mode_requires_managed_gateway() {
    let _env = CleanTerminalEnv::acquire();
    let _term = EnvGuard::set("TERMINAL_ENV", "modal");
    let _mode = EnvGuard::set("TERMINAL_MODAL_MODE", "managed");
    assert_reason_contains(
        &terminal_requirements_report(),
        "access is not currently available",
    );

    let _enabled = EnvGuard::set("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
    assert_reason_contains(
        &terminal_requirements_report(),
        "managed tool gateway is unavailable",
    );

    let _token = EnvGuard::set("TOOL_GATEWAY_USER_TOKEN", "nous-token");
    let _domain = EnvGuard::set("TOOL_GATEWAY_DOMAIN", "tools.example.invalid");
    let available = terminal_requirements_report();
    assert!(available.available, "{available:?}");
}

#[test]
fn filter_probe_env_keeps_only_minimal_allowlist_and_strips_secrets() {
    let unix_env = filtered_sample_map(false);
    for expected in SAFE_PROBE_ENV_KEYS {
        assert!(unix_env.contains_key(*expected), "missing {expected}");
    }
    assert!(unix_env.contains_key("LC_ALL"));
    assert!(unix_env.contains_key("LC_CTYPE"));
    for blocked in [
        "LC_",
        "LC_PRIVATE_TOKEN",
        "SystemRoot",
        "Http_Proxy",
        "OPENAI_API_KEY",
        "GH_TOKEN",
        "ANTHROPIC_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "MINIMAX_API_KEY",
        "TOOL_GATEWAY_USER_TOKEN",
        "MODAL_TOKEN_SECRET",
        "DAYTONA_API_KEY",
    ] {
        assert!(!unix_env.contains_key(blocked), "leaked {blocked}");
    }

    let win_env = filtered_sample_map(true);
    for kept in ["SystemRoot", "Path", "lc_messages", "Http_Proxy"] {
        assert!(win_env.contains_key(kept), "missing {kept}");
    }
    for blocked in ["LC_", "LC_PRIVATE_TOKEN", "OPENAI_API_KEY", "GH_TOKEN"] {
        assert!(!win_env.contains_key(blocked), "leaked {blocked}");
    }
}

#[cfg(unix)]
fn write_unix_probe_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    std::fs::write(&path, body).expect("write probe script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 probe script");
    path
}

#[cfg(unix)]
#[test]
fn command_probe_distinguishes_success_failure_and_missing() {
    let root = tempfile::tempdir().expect("create tempdir");
    let runner = write_unix_probe_script(
        root.path(),
        "fixture-probe",
        "#!/bin/sh\ncase \"$1\" in\n  pass) exit 0 ;;\n  fail) exit 4 ;;\nesac\n",
    );
    let runner_name = runner.to_str().expect("runner path");
    let available = check_command_backend("fixture", &[runner_name], &["pass"], "missing");
    assert_eq!(available.backend, "fixture");
    assert!(available.available);
    assert!(available.reason.is_none());

    let failed = check_command_backend("fixture", &[runner_name], &["fail"], "missing");
    assert!(!failed.available);
    let reason = failed.reason.as_deref().expect("failure reason");
    assert!(reason.contains("requirement probe failed or timed out"));
    assert!(reason.ends_with("fixture-probe fail"));

    let missing = root.path().join("missing-probe");
    let unavailable = check_command_backend(
        "fixture",
        &[missing.to_str().expect("missing path")],
        &["pass"],
        "fixture probe unavailable",
    );
    assert_eq!(
        unavailable.reason.as_deref(),
        Some("fixture probe unavailable")
    );
    assert!(!command_success_with_timeout(
        &missing,
        &["pass"],
        Duration::from_millis(50),
    ));
}

#[cfg(unix)]
#[test]
fn command_probe_kills_and_reaps_timed_out_child() {
    let root = tempfile::tempdir().expect("create tempdir");
    let runner = write_unix_probe_script(
        root.path(),
        "slow-probe",
        "#!/bin/sh\ntest -x /bin/sleep || exit 5\nprintf '%s\\n' \"$$\" > \"$1\" || exit 6\nexec /bin/sleep 2\n",
    );
    let pid_file = root.path().join("slow-probe.pid");
    assert!(!command_success_with_timeout(
        &runner,
        &[pid_file.to_str().expect("pid file path")],
        Duration::from_millis(250),
    ));
    let pid = std::fs::read_to_string(pid_file)
        .expect("slow probe started")
        .trim()
        .parse::<u32>()
        .expect("slow probe wrote its process ID");
    assert!(pid > 0);
    assert_eq!(
        Command::new("/bin/sh")
            .args([
                "-c",
                "kill -0 \"$1\" 2>/dev/null",
                "probe",
                &pid.to_string(),
            ])
            .status()
            .expect("run kill check")
            .code(),
        Some(1),
        "timed-out probe should be reaped"
    );
}

#[cfg(unix)]
#[test]
fn command_probe_strips_parent_secrets_and_keeps_allowlisted_vars() {
    let docker_host = "unix:///tmp/probe-docker.sock";
    let _guards = acquire_secret_probe_env(docker_host);
    let root = tempfile::tempdir().expect("create tempdir");
    let dump = root.path().join("probe-env.txt");
    let runner = write_unix_probe_script(root.path(), "env-probe", "#!/bin/sh\nenv > \"$1\"\n");

    let report = check_command_backend(
        "fixture",
        &[runner.to_str().expect("runner path")],
        &[dump.to_str().expect("dump path")],
        "missing",
    );
    assert!(report.available, "{report:?}");
    let captured = std::fs::read_to_string(&dump).expect("read captured env");
    assert_probe_env_scrubbed(&captured, docker_host);
}

#[cfg(windows)]
fn windows_cmd_exe() -> PathBuf {
    PathBuf::from(env::var("SYSTEMROOT").expect("SYSTEMROOT env var"))
        .join("System32")
        .join("cmd.exe")
}

#[cfg(windows)]
#[test]
fn windows_command_probe_strips_parent_secrets_and_keeps_allowlisted_vars() {
    let docker_host = "tcp://127.0.0.1:2375";
    let _guards = acquire_secret_probe_env(docker_host);
    let root = tempfile::tempdir().expect("create tempdir");
    let dump = root.path().join("probe-env.txt");
    let script = root.path().join("env-probe.cmd");
    std::fs::write(&script, "@echo off\r\nset > \"%~1\"\r\nexit /b 0\r\n")
        .expect("write probe cmd");

    let cmd_exe = windows_cmd_exe();
    let report = check_command_backend(
        "fixture",
        &[cmd_exe.to_str().expect("cmd exe path")],
        &[
            "/D",
            "/C",
            "call",
            script.to_str().expect("script path"),
            dump.to_str().expect("dump path"),
        ],
        "missing",
    );
    assert!(report.available, "{report:?}");
    let captured = std::fs::read_to_string(&dump).expect("read captured env");
    assert_probe_env_scrubbed(&captured, docker_host);
}

#[cfg(windows)]
#[test]
fn windows_command_probe_handles_failure_missing_and_timeout() {
    let root = tempfile::tempdir().expect("create tempdir");
    let missing = root.path().join("missing-probe.exe");
    assert!(!command_success_with_timeout(
        &missing,
        &["--version"],
        Duration::from_millis(50),
    ));

    let cmd_exe = windows_cmd_exe();
    let failed = check_command_backend(
        "fixture",
        &[cmd_exe.to_str().expect("cmd exe path")],
        &["/D", "/C", "exit", "/b", "4"],
        "missing",
    );
    assert!(!failed.available);
    assert!(failed
        .reason
        .as_deref()
        .unwrap_or_default()
        .contains("requirement probe failed or timed out"));

    let ping_exe = PathBuf::from(env::var("SYSTEMROOT").expect("SYSTEMROOT env var"))
        .join("System32")
        .join("ping.exe");
    assert!(!command_success_with_timeout(
        &ping_exe,
        &["-n", "6", "127.0.0.1"],
        Duration::from_millis(150),
    ));
}

#[test]
fn local_unknown_vercel_and_non_local_backend_checks() {
    let _env = CleanTerminalEnv::acquire();
    assert!(check_terminal_requirements());
    assert_eq!(non_local_terminal_backend(), None);

    {
        let _alias = EnvGuard::set("TERMINAL_BACKEND", "docker");
        assert_eq!(non_local_terminal_backend().as_deref(), Some("docker"));
    }
    {
        let _term = EnvGuard::set("TERMINAL_ENV", "unknown-backend");
        assert_reason_contains(
            &terminal_requirements_report(),
            "Unknown TERMINAL_ENV 'unknown-backend'",
        );
    }
    {
        let _term = EnvGuard::set("TERMINAL_ENV", "vercel_sandbox");
        let report = terminal_requirements_report();
        assert_eq!(report.backend, "vercel_sandbox");
        assert_reason_contains(&report, "not available in the Rust terminal runtime");
    }
}

#[test]
fn modal_direct_and_auto_modes_cover_all_reasons() {
    let _env = CleanTerminalEnv::acquire();
    let _term = EnvGuard::set("TERMINAL_ENV", "modal");
    {
        let _mode = EnvGuard::set("TERMINAL_MODAL_MODE", "direct");
        assert!(!terminal_requirements_report().available);
        {
            let _managed = EnvGuard::set("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
            assert_reason_contains(&terminal_requirements_report(), "managed/auto");
        }
        let _id = EnvGuard::set("MODAL_TOKEN_ID", "tok-id");
        let _secret = EnvGuard::set("MODAL_TOKEN_SECRET", "tok-secret");
        assert!(terminal_requirements_report().available);
    }
    {
        assert_reason_contains(
            &terminal_requirements_report(),
            "no direct Modal credentials/config was found",
        );
        let _managed = EnvGuard::set("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
        assert_reason_contains(&terminal_requirements_report(), "managed tool gateway");
    }
}

#[test]
fn covers_docker_singularity_daytona_and_executable_lookup() {
    let _env = CleanTerminalEnv::acquire();
    let empty = tempfile::tempdir().expect("create tempdir");

    {
        let _term = EnvGuard::set("TERMINAL_ENV", "docker");
        let before = requirement_fingerprint();
        let _proxy = EnvGuard::set("HTTP_PROXY", "http://127.0.0.1:18080");
        assert_ne!(requirement_fingerprint(), before);
        assert_eq!(terminal_requirements_report().backend, "docker");
    }
    {
        let _term = EnvGuard::set("TERMINAL_ENV", "singularity");
        assert_eq!(terminal_requirements_report().backend, "singularity");
    }
    {
        let _term = EnvGuard::set("TERMINAL_ENV", "daytona");
        assert!(!terminal_requirements_report().available);
        let _key = EnvGuard::set("DAYTONA_API_KEY", "daytona-test-key");
        assert!(terminal_requirements_report().available);
    }

    let dummy = empty.path().join("fake-bin");
    std::fs::write(&dummy, "x").expect("write dummy executable");
    let mut paths = vec![empty.path().to_path_buf()];
    if let Some(existing) = env::var_os("PATH") {
        paths.extend(env::split_paths(&existing));
    }
    let joined = env::join_paths(paths).expect("join PATH");
    let _path = EnvGuard::set("PATH", joined.to_str().expect("utf8 PATH"));
    assert_eq!(find_executable(&["fake-bin"]), Some(dummy.clone()));
    assert_eq!(
        first_executable([empty.path().join("absent"), dummy.clone()]),
        Some(dummy)
    );
    assert!(!common_executable_locations("docker").is_empty());
}
