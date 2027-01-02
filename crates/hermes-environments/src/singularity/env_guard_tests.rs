// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, ReadBuf};

use super::{
    apply_scrubbed_env_from, filter_parent_env, is_allowed_env_key_for, is_inherited_env_key,
    read_bounded_stream, read_optional_pipe, run_bounded_output, STREAM_CHUNK_BYTES,
};
use crate::{launcher::ProgramLauncher, singularity::SingularityBackend, BackendManager};
use hermes_config::{TerminalBackendType, TerminalConfig};
use hermes_core::{
    subprocess::CommandNoWindowExt, subprocess_env::SUBPROCESS_ENV_PASSTHROUGH_VAR, AgentError,
    TerminalBackend,
};

struct ScopedEnvVar {
    key: &'static str,
    previous: Option<OsString>,
}

impl ScopedEnvVar {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for ScopedEnvVar {
    fn drop(&mut self) {
        match &self.previous {
            Some(prev) => std::env::set_var(self.key, prev),
            None => std::env::remove_var(self.key),
        }
    }
}

struct FailingReader;

impl AsyncRead for FailingReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("simulated pipe failure")))
    }
}

#[cfg(windows)]
fn create_stand_in_script() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("standin.cmd");
    let body = "@echo off\r\n\
if [%3]==[env.sif] goto do_env\r\n\
if [%3]==[flood.sif] goto do_flood\r\n\
if [%3]==[fail.sif] goto do_fail\r\n\
echo standin-ok\r\n\
exit /b 0\r\n\
:do_env\r\n\
set\r\n\
exit /b 0\r\n\
:do_flood\r\n\
set \"s=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\r\n\
set \"s=%s%%s%%s%%s%\"\r\n\
for /L %%i in (1,1,64) do echo %s%\r\n\
for /L %%i in (1,1,64) do echo %s% 1>&2\r\n\
exit /b 0\r\n\
:do_fail\r\n\
echo standin-failure 1>&2\r\n\
exit /b 1\r\n";
    std::fs::write(&script, body).expect("write windows stand-in");
    (dir, script)
}

#[cfg(not(windows))]
fn create_stand_in_script() -> (tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("standin.sh");
    let body = "#!/bin/sh\n\
case \"$3\" in\n\
    env.sif) env; exit 0 ;;\n\
    flood.sif)\n\
        s=\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\n\
        s=\"$s$s$s$s\"\n\
        i=0\n\
        while [ \"$i\" -lt 64 ]; do\n\
            printf '%s\\n' \"$s\"\n\
            printf '%s\\n' \"$s\" >&2\n\
            i=$((i + 1))\n\
        done\n\
        exit 0\n\
        ;;\n\
    fail.sif) printf 'standin-failure\\n' >&2; exit 1 ;;\n\
esac\n\
printf 'standin-ok\\n'\n\
exit 0\n";
    std::fs::write(&script, body).expect("write unix stand-in");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .expect("chmod stand-in");
    (dir, script)
}

#[cfg(windows)]
fn env_dump_command() -> ProgramLauncher {
    let mut cmd = ProgramLauncher::new("cmd");
    cmd.args(["/D", "/C", "set"]).suppress_windows_console();
    cmd
}

#[cfg(not(windows))]
fn env_dump_command() -> ProgramLauncher {
    let mut cmd = ProgramLauncher::new("sh");
    cmd.args(["-c", "env"]).suppress_windows_console();
    cmd
}

#[test]
fn env_allowlist_accepts_safe_keys_and_rejects_secrets() {
    for allowed in [
        "PATH",
        "HOME",
        "USER",
        "TMPDIR",
        "TEMP",
        "TMP",
        "TERM",
        "LANG",
        "XDG_RUNTIME_DIR",
        "SYSTEMROOT",
        "WINDIR",
        "LC_ALL",
        "LC_CTYPE",
        "SINGULARITY_CACHEDIR",
        "APPTAINER_TMPDIR",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        "SSL_CERT_FILE",
        "ssl_cert_file",
        "SSL_CERT_DIR",
        "ssl_cert_dir",
    ] {
        assert!(is_allowed_env_key_for(allowed, false), "unix {allowed}");
        assert!(is_allowed_env_key_for(allowed, true), "win {allowed}");
    }
    for blocked in [
        "",
        "LC_",
        "SINGULARITY_",
        "APPTAINER_",
        // `is_inherited_env_key` judges these 2 by their container name instead.
        "SINGULARITYENV_OPENAI_API_KEY",
        "APPTAINERENV_AWS_SECRET_ACCESS_KEY",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "MODAL_API_TOKEN",
        "é_NOT_ASCII",
    ] {
        assert!(!is_allowed_env_key_for(blocked, false), "unix {blocked}");
        assert!(!is_allowed_env_key_for(blocked, true), "win {blocked}");
    }
}

#[test]
fn env_allowlist_handles_case_rules_and_filters_pairs() {
    for mixed in [
        "Path",
        "SystemRoot",
        "lc_all",
        "singularity_bind",
        "apptainer_cachedir",
    ] {
        assert!(!is_allowed_env_key_for(mixed, false), "unix {mixed}");
        assert!(is_allowed_env_key_for(mixed, true), "win {mixed}");
    }

    let pairs = [
        ("PATH", "/usr/bin"),
        ("SINGULARITY_CACHEDIR", "/tmp/cache"),
        ("OPENAI_API_KEY", "dummy-openai"),
        ("GH_TOKEN", "dummy-gh"),
    ]
    .into_iter()
    .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    let filtered = filter_parent_env(pairs, &BTreeSet::new(), false);
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].0, OsString::from("PATH"));
    assert_eq!(filtered[1].0, OsString::from("SINGULARITY_CACHEDIR"));
}

#[test]
fn listed_and_container_variables_are_inherited_unless_the_helpers_refuse_them() {
    let passthrough: BTreeSet<String> = ["MY_CUSTOM_KEY", "SINGULARITYENV_GH_TOKEN"]
        .map(str::to_owned)
        .into();
    for (name, unix, windows) in [
        ("PATH", true, true),
        ("MY_CUSTOM_KEY", true, true),
        ("OTHER_CUSTOM_KEY", false, false),
        ("OPENAI_API_KEY", false, false),
        ("SINGULARITYENV_MY_VAR", true, true),
        ("APPTAINERENV_MY_VAR", true, true),
        ("SINGULARITYENV_OPENAI_API_KEY", true, true),
        ("singularityenv_my_var", false, true),
        ("SINGULARITYENV_GH_TOKEN", false, false),
        ("singularityenv_gh_token", false, false),
        ("APPTAINERENV_HERMES_KANBAN_TASK", false, false),
        ("APPTAINERENV_OP_SESSION_work", false, false),
        ("SINGULARITYENV_", false, false),
        ("APPTAINERENV_", false, false),
        ("SINGULARITYENV", false, false),
    ] {
        assert_eq!(
            is_inherited_env_key(name, &passthrough, false),
            unix,
            "unix {name}"
        );
        assert_eq!(
            is_inherited_env_key(name, &passthrough, true),
            windows,
            "win {name}"
        );
    }
}

#[test]
fn stream_and_output_byte_limits_match_the_backend_contract() {
    assert_eq!(STREAM_CHUNK_BYTES, 8192);
    assert_eq!(super::OUTPUT_TAIL_MARGIN_BYTES, 4096);
    assert_eq!(super::MAX_DIAG_OUTPUT_BYTES, 65_536);
    assert_eq!(super::MAX_READ_FILE_BYTES, 16_777_216);
}

#[tokio::test]
async fn bounded_stream_caps_multi_chunk_reads_handles_none_and_errors() {
    let payload = vec![b'a'; STREAM_CHUNK_BYTES * 2 + 123];
    let exact = read_bounded_stream(&payload[..16], 16)
        .await
        .expect("exact read");
    assert_eq!(exact.len(), 16);

    let capped = read_bounded_stream(&payload[..], 128)
        .await
        .expect("capped read");
    assert_eq!(capped.len(), 128);

    let zero = read_bounded_stream(&payload[..], 0)
        .await
        .expect("zero cap read");
    assert!(zero.is_empty());

    let none_out = read_optional_pipe::<&[u8]>(None, 64)
        .await
        .expect("none pipe");
    assert!(none_out.is_empty());

    let err = read_bounded_stream(FailingReader, 64)
        .await
        .expect_err("reader error propagated");
    assert_eq!(err.kind(), io::ErrorKind::Other);
}

#[tokio::test]
async fn subprocess_scrubs_synthetic_secrets_and_reports_spawn_error() {
    let mut cmd = env_dump_command();
    let synthetic = std::env::vars_os().chain([
        (
            OsString::from("OPENAI_API_KEY"),
            OsString::from("dummy-openai"),
        ),
        (
            OsString::from("ANTHROPIC_API_KEY"),
            OsString::from("dummy-anthropic"),
        ),
        (
            OsString::from("AWS_SECRET_ACCESS_KEY"),
            OsString::from("dummy-aws"),
        ),
        (OsString::from("GH_TOKEN"), OsString::from("dummy-gh")),
        (
            OsString::from("SINGULARITY_CACHEDIR"),
            OsString::from("keep-singularity-cache"),
        ),
        (
            OsString::from("APPTAINER_TMPDIR"),
            OsString::from("keep-apptainer-tmp"),
        ),
        (OsString::from("LC_ALL"), OsString::from("C")),
    ]);
    apply_scrubbed_env_from(
        cmd.command_mut(),
        synthetic,
        &BTreeSet::new(),
        cfg!(windows),
    );

    let out = run_bounded_output(&mut cmd, 64 * 1024, 64 * 1024)
        .await
        .expect("run env dump");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    for secret in ["dummy-openai", "dummy-anthropic", "dummy-aws", "dummy-gh"] {
        assert!(
            !text.contains(secret),
            "a provider credential reached the child environment"
        );
    }
    assert!(text.contains("keep-singularity-cache"));
    assert!(text.contains("keep-apptainer-tmp"));
}

#[tokio::test]
async fn missing_runtime_reports_bounded_and_mkdir_spawn_errors() {
    let mut missing = ProgramLauncher::new("/nonexistent/hermes-singularity-guard-bin");
    missing.suppress_windows_console();
    assert!(run_bounded_output(&mut missing, 32, 32).await.is_err());

    let missing_backend = SingularityBackend::new(
        Some("ok.sif".into()),
        Some("/nonexistent/hermes-singularity-guard-bin".into()),
        10,
        64,
    );
    let spawn_mkdir_err = missing_backend
        .write_file("sub/empty.txt", "")
        .await
        .expect_err("missing runtime mkdir fail");
    assert!(matches!(
        spawn_mkdir_err,
        AgentError::Io(ref msg) if msg.starts_with("Failed to create parent dir via singularity:")
    ));
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn singularity_backend_scrubs_parent_env() {
    let (_dir, script) = tokio::task::spawn_blocking(create_stand_in_script)
        .await
        .expect("create stand-in");
    let binary = script.to_string_lossy().into_owned();

    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let _outer_secret =
        ScopedEnvVar::set("HERMES_SINGULARITY_TEST_SECRET_4821", "outer-secret-4821");
    let _secret = ScopedEnvVar::set("HERMES_SINGULARITY_TEST_SECRET_4821", "must-not-leak-4821");
    let _keep = ScopedEnvVar::set("SINGULARITY_HERMES_TEST_KEEP_4821", "must-remain-4821");
    let backend = SingularityBackend::new(Some("env.sif".into()), Some(binary), 10, 64 * 1024);
    let env_text = backend
        .execute_command("env", None, None, false, false)
        .await
        .expect("env command")
        .stdout;
    assert!(!env_text.contains("must-not-leak-4821"));
    assert!(env_text.contains("must-remain-4821"));
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn names_from_the_config_and_the_process_list_reach_the_runtime() {
    let (_dir, script) = tokio::task::spawn_blocking(create_stand_in_script)
        .await
        .expect("create stand-in");
    let binary = script.to_string_lossy().into_owned();

    let _lock = crate::local::tests::lock_env();
    let _binary = ScopedEnvVar::set("SINGULARITY_BINARY", &binary);
    let _image = ScopedEnvVar::set("SINGULARITY_IMAGE", "env.sif");
    let _configured = ScopedEnvVar::set("HERMES_TEST_CONFIGURED_4821", "configured");
    let _listed = ScopedEnvVar::set("HERMES_TEST_LISTED_4821", "listed");
    let _unlisted = ScopedEnvVar::set("HERMES_TEST_UNLISTED_4821", "unlisted");
    let _list = ScopedEnvVar::set(SUBPROCESS_ENV_PASSTHROUGH_VAR, "HERMES_TEST_LISTED_4821");
    let manager = BackendManager::new(TerminalConfig {
        backend: TerminalBackendType::Singularity,
        env_passthrough: vec!["HERMES_TEST_CONFIGURED_4821".into()],
        ..TerminalConfig::default()
    });
    let env_text = manager
        .execute_command("env", Some(10), None, false, false)
        .await
        .expect("env command")
        .stdout;
    let mut seen: Vec<&str> = env_text
        .lines()
        .filter(|line| line.starts_with("HERMES_TEST_"))
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            "HERMES_TEST_CONFIGURED_4821=configured",
            "HERMES_TEST_LISTED_4821=listed"
        ]
    );
}

#[cfg(windows)]
fn assert_write_after_mkdir_succeeded(result: Result<(), AgentError>) {
    assert!(matches!(
        result,
        Err(AgentError::Io(ref msg)) if msg.starts_with("Failed to write file via singularity:")
    ));
}

#[cfg(not(windows))]
fn assert_write_after_mkdir_succeeded(result: Result<(), AgentError>) {
    assert!(result.is_ok(), "{result:?}");
}

#[tokio::test]
async fn singularity_backend_bounds_exec_read_write_and_exists() {
    let (_dir, script) = tokio::task::spawn_blocking(create_stand_in_script)
        .await
        .expect("create stand-in");
    let binary = script.to_string_lossy().into_owned();

    let flood = SingularityBackend::new(Some("flood.sif".into()), Some(binary.clone()), 10, 64);
    let flooded = flood
        .execute_command("flood", None, None, true, false)
        .await
        .expect("flood command");
    assert_eq!(flooded.exit_code, 0);
    assert_eq!(flooded.stdout.len(), 64);
    assert_eq!(flooded.stderr.len(), 64);

    let ok_backend = SingularityBackend::new(Some("ok.sif".into()), Some(binary.clone()), 10, 64);
    let content = ok_backend
        .read_file("notes.txt", None, None)
        .await
        .expect("read_file ok");
    assert!(content.contains("standin-ok"));
    assert!(ok_backend
        .file_exists("notes.txt")
        .await
        .expect("exists ok"));
    assert_write_after_mkdir_succeeded(ok_backend.write_file("sub/empty.txt", "").await);

    let fail_backend = SingularityBackend::new(Some("fail.sif".into()), Some(binary), 10, 64);
    let read_err = fail_backend
        .read_file("notes.txt", None, None)
        .await
        .expect_err("read_file fail");
    assert!(matches!(read_err, AgentError::Io(ref m) if m.contains("standin-failure")));
    let mkdir_err = fail_backend
        .write_file("sub/empty.txt", "")
        .await
        .expect_err("write_file mkdir fail");
    assert!(matches!(mkdir_err, AgentError::Io(ref m) if m.contains("standin-failure")));
    assert!(!fail_backend
        .file_exists("notes.txt")
        .await
        .expect("exists false"));
}
