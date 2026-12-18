use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};

use crate::test_env_lock::{lock_async, EnvGuard};

struct FailingAsyncRead;

impl AsyncRead for FailingAsyncRead {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("simulated pipe failure")))
    }
}

fn create_probe_script(
    name: &str,
    unix_body: &str,
    windows_body: &str,
) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    #[cfg(unix)]
    let path = {
        use std::os::unix::fs::PermissionsExt;
        let _ = windows_body;
        let script = dir.path().join(name);
        std::fs::write(&script, format!("#!/bin/sh\n{unix_body}\n")).expect("write unix script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
            .expect("chmod script");
        script
    };
    #[cfg(windows)]
    let path = {
        let _ = unix_body;
        let script = dir.path().join(format!("{name}.cmd"));
        std::fs::write(&script, format!("@echo off\r\n{windows_body}\r\n"))
            .expect("write windows script");
        script
    };
    (dir, path)
}

async fn make_script_async(
    name: &'static str,
    unix_body: &'static str,
    windows_body: &'static str,
) -> (tempfile::TempDir, PathBuf) {
    tokio::task::spawn_blocking(move || create_probe_script(name, unix_body, windows_body))
        .await
        .expect("spawn_blocking script creation")
}

fn parse_env_pairs(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().to_string()))
        .collect()
}

const SAMPLE_PROBE_ENV: &[(&str, &str)] = &[
    ("PATH", "/usr/bin"),
    ("Path", "C:\\Windows\\System32"),
    ("HOME", "/home/tester"),
    ("USERPROFILE", "C:\\Users\\tester"),
    ("SYSTEMROOT", "C:\\Windows"),
    ("SystemRoot", "C:\\Windows"),
    ("WINDIR", "C:\\Windows"),
    ("TEMP", "/tmp"),
    ("TMP", "/tmp"),
    ("LANG", "C.UTF-8"),
    ("LC_ALL", "C.UTF-8"),
    ("PATHEXT", ".COM;.EXE;.CMD"),
    ("pathext", ".EXE"),
    ("OPENAI_API_KEY", "probe-placeholder-a"),
    ("ANTHROPIC_API_KEY", "probe-placeholder-b"),
    ("GITHUB_TOKEN", "probe-placeholder-c"),
    ("GH_TOKEN", "probe-placeholder-d"),
    ("AWS_SECRET_ACCESS_KEY", "probe-placeholder-e"),
    ("COSIGN_TRUSTED_ROOT", "/untrusted/root.json"),
    ("TUF_ROOT", "/untrusted/tuf"),
    ("HERMES_TEST_UNRELATED", "unrelated"),
];

fn sample_probe_keys(is_windows: bool) -> Vec<String> {
    let vars = SAMPLE_PROBE_ENV
        .iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
    minimal_probe_env_from(vars, is_windows)
        .into_iter()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect()
}

#[test]
fn minimal_probe_env_allows_only_safe_system_vars() {
    assert_eq!(
        sample_probe_keys(false),
        vec![
            "PATH",
            "HOME",
            "USERPROFILE",
            "SYSTEMROOT",
            "WINDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
        ]
    );
    assert_eq!(
        sample_probe_keys(true),
        vec![
            "PATH",
            "Path",
            "HOME",
            "USERPROFILE",
            "SYSTEMROOT",
            "SystemRoot",
            "WINDIR",
            "TEMP",
            "TMP",
            "LANG",
            "LC_ALL",
            "PATHEXT",
            "pathext",
        ]
    );
}

#[test]
fn verify_env_filter_strips_trust_roots_and_credentials_but_keeps_proxy_and_tls() {
    for blocked in [
        "COSIGN_TRUSTED_ROOT",
        "cosign_experimental",
        "SIGSTORE_ROOT_FILE",
        "TUF_ROOT",
        "tuf_mirror",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GITHUB_TOKEN",
        "GH_TOKEN",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "OP_SESSION_WORK",
    ] {
        assert!(
            should_remove_from_verify_env(OsStr::new(blocked)),
            "expected {blocked} to be stripped"
        );
    }
    for kept in [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "PATH",
        "HERMES_TEST_UNRELATED",
    ] {
        assert!(
            !should_remove_from_verify_env(OsStr::new(kept)),
            "expected {kept} to be preserved"
        );
    }
}

#[tokio::test]
async fn read_bounded_stream_handles_none_exact_fit_overflow_and_io_error() {
    let empty = read_bounded_stream(None::<&[u8]>, 8, "stdout")
        .await
        .expect("none returns empty");
    assert!(empty.is_empty());

    let exact = read_bounded_stream(Some(&b"12345678"[..]), 8, "stdout")
        .await
        .expect("exact cap succeeds");
    assert_eq!(exact, b"12345678");

    let over = read_bounded_stream(Some(&b"123456789"[..]), 8, "stdout")
        .await
        .expect_err("one byte over fails");
    assert!(over.contains("stdout exceeded 8 byte limit"), "{over}");

    let io_err = read_bounded_stream(Some(FailingAsyncRead), 8, "stderr")
        .await
        .expect_err("io error propagates");
    assert!(io_err.contains("could not read stderr"), "{io_err}");
}

#[tokio::test]
async fn require_fixed_cosign_scrubs_parent_secrets() {
    let _lock = lock_async().await;
    let _guard = EnvGuard::capture(&["OPENAI_API_KEY", "GITHUB_TOKEN", "COSIGN_TRUSTED_ROOT"]);
    std::env::set_var("OPENAI_API_KEY", "probe-scrub-sentinel-a");
    std::env::set_var("GITHUB_TOKEN", "probe-scrub-sentinel-b");
    std::env::set_var("COSIGN_TRUSTED_ROOT", "/untrusted/root.json");

    let (dir, script) = make_script_async(
        "fake-cosign",
        "env > \"$(dirname \"$0\")/captured.env\"\necho 'GitVersion:    v3.1.6'",
        "set > \"%~dp0captured.env\"\r\necho GitVersion:    v3.1.6",
    )
    .await;

    require_fixed_cosign(&script, Duration::from_secs(10))
        .await
        .expect("fixed cosign version probe passes");

    let captured = tokio::fs::read_to_string(dir.path().join("captured.env"))
        .await
        .expect("read captured env");
    let vars = parse_env_pairs(&captured);
    for forbidden in ["OPENAI_API_KEY", "GITHUB_TOKEN", "COSIGN_TRUSTED_ROOT"] {
        assert!(
            vars.iter().all(|(k, _)| k != forbidden),
            "{forbidden} leaked to cosign version probe"
        );
    }
    assert!(!captured.contains("probe-scrub-sentinel-a"));
    assert!(!captured.contains("probe-scrub-sentinel-b"));

    let missing_err = require_fixed_cosign(
        &dir.path().join("nonexistent-cosign"),
        Duration::from_secs(5),
    )
    .await
    .expect_err("missing cosign fails");
    assert!(
        missing_err.to_string().contains("could not run"),
        "{missing_err}"
    );
}

#[tokio::test]
async fn reports_version_scrubs_parent_secrets_and_checks_version() {
    let _lock = lock_async().await;
    let _guard = EnvGuard::capture(&["OPENAI_API_KEY", "GITHUB_TOKEN"]);
    std::env::set_var("OPENAI_API_KEY", "staged-probe-sentinel-a");
    std::env::set_var("GITHUB_TOKEN", "staged-probe-sentinel-b");

    let (dir, script) = make_script_async(
        "staged-reformed",
        "env > \"$(dirname \"$0\")/captured.env\"\necho 'reformed 1.5.0'",
        "set > \"%~dp0captured.env\"\r\necho reformed 1.5.0",
    )
    .await;

    super::super::install::reports_version(&script, "1.5.0", Duration::from_secs(10))
        .await
        .expect("matching staged binary version passes");

    let captured = tokio::fs::read_to_string(dir.path().join("captured.env"))
        .await
        .expect("read staged env");
    let vars = parse_env_pairs(&captured);
    for forbidden in ["OPENAI_API_KEY", "GITHUB_TOKEN"] {
        assert!(
            vars.iter().all(|(k, _)| k != forbidden),
            "{forbidden} leaked to staged binary probe"
        );
    }
    assert!(!captured.contains("staged-probe-sentinel-a"));
    assert!(!captured.contains("staged-probe-sentinel-b"));

    let mismatch =
        super::super::install::reports_version(&script, "9.9.9", Duration::from_secs(10))
            .await
            .expect_err("mismatched version fails");
    assert!(mismatch.contains("reformed 1.5.0"), "{mismatch}");
}

#[tokio::test]
async fn confine_removes_secrets_and_trust_vars_while_setting_tuf_root() {
    let _lock = lock_async().await;
    let _guard = EnvGuard::capture(&[
        "OPENAI_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "COSIGN_TRUSTED_ROOT",
        "TUF_ROOT",
        "HERMES_TEST_UNRELATED",
    ]);
    std::env::set_var("OPENAI_API_KEY", "verify-scrub-sentinel-a");
    std::env::set_var("AWS_SECRET_ACCESS_KEY", "verify-scrub-sentinel-b");
    std::env::set_var("COSIGN_TRUSTED_ROOT", "/untrusted/root.json");
    std::env::set_var("TUF_ROOT", "/untrusted/cache");
    std::env::set_var("HERMES_TEST_UNRELATED", "kept-for-verify");

    let (dir, script) = make_script_async("env-dump", "env", "set").await;
    let cache_dir = dir.path().join("trust-cache");
    let mut command = tokio::process::Command::new(&script);
    confine(&mut command, &cache_dir);
    let output = run(command, Duration::from_secs(10))
        .await
        .expect("confined env dump succeeds");
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    let vars = parse_env_pairs(&stdout);
    for blocked in [
        "OPENAI_API_KEY",
        "AWS_SECRET_ACCESS_KEY",
        "COSIGN_TRUSTED_ROOT",
    ] {
        assert!(
            vars.iter().all(|(k, _)| k != blocked),
            "{blocked} reached confined command"
        );
    }
    assert!(
        vars.iter()
            .any(|(k, v)| k == "HERMES_TEST_UNRELATED" && v == "kept-for-verify"),
        "expected unrelated var preserved: {vars:?}"
    );
    let expected_cache = cache_dir.to_string_lossy().into_owned();
    assert!(
        vars.iter()
            .any(|(k, v)| k == "TUF_ROOT" && v == &expected_cache),
        "expected TUF_ROOT={expected_cache}, got {vars:?}"
    );
}

#[tokio::test]
async fn wait_with_bounded_output_kills_overflowing_and_timed_out_probes() {
    let (_stdout_dir, noisy_stdout) = make_script_async(
        "noisy-stdout",
        "echo '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n\
         echo '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'",
        "echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\r\n\
         echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .await;
    let err = spawn_and_bound(&noisy_stdout, Duration::from_secs(10), 64)
        .await
        .expect_err("noisy stdout must exceed 64-byte bound");
    assert!(err.contains("stdout exceeded 64 byte limit"), "{err}");

    let (_stderr_dir, noisy_stderr) = make_script_async(
        "noisy-stderr",
        "echo '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef' >&2\n\
         echo '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef' >&2",
        "echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef 1>&2\r\n\
         echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef 1>&2",
    )
    .await;
    let err = spawn_and_bound(&noisy_stderr, Duration::from_secs(10), 64)
        .await
        .expect_err("noisy stderr must exceed 64-byte bound");
    assert!(err.contains("stderr exceeded 64 byte limit"), "{err}");

    let (_slow_dir, slow) =
        make_script_async("slow-probe", "exec sleep 5", "ping -n 4 127.0.0.1 >nul").await;
    let err = spawn_and_bound(&slow, Duration::from_millis(60), MAX_PROBE_OUTPUT_BYTES)
        .await
        .expect_err("slow probe must time out");
    assert!(err.contains("did not finish"), "{err}");
}

async fn spawn_and_bound(
    program: &Path,
    limit: Duration,
    max_bytes: usize,
) -> Result<Output, String> {
    let mut command = tokio::process::Command::new(program);
    command
        .suppress_windows_console()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(run_io_error)?;
    let deadline = tokio::time::Instant::now() + limit;
    wait_with_bounded_output(&mut child, deadline, max_bytes, || {
        format!("did not finish within {} s", limit.as_secs())
    })
    .await
}
