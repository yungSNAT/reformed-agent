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
fn verify_env_allowlist_strips_secrets_trust_roots_and_unlisted_vars() {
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
        "GOOGLE_APPLICATION_CREDENTIALS",
        "LD_PRELOAD",
        "HERMES_TEST_UNRELATED",
    ] {
        assert!(!is_verify_env_allowed(blocked, false), "strip {blocked}");
        assert!(!is_verify_env_allowed(blocked, true), "strip {blocked}");
    }
}

#[test]
fn verify_env_allowlist_keeps_proxy_tls_and_case_rules() {
    for kept in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
        "ALL_PROXY",
        "all_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "PATH",
    ] {
        assert!(is_verify_env_allowed(kept, false), "keep {kept}");
    }
    assert!(is_verify_env_allowed("ssl_cert_file", true));
    assert!(!is_verify_env_allowed("ssl_cert_file", false));
    let filtered = verify_env_from(
        [
            (
                OsString::from("HTTPS_PROXY"),
                OsString::from("http://p:8080"),
            ),
            (OsString::from("HERMES_TEST_UNRELATED"), OsString::from("x")),
        ],
        false,
    );
    assert_eq!(
        filtered,
        vec![(
            OsString::from("HTTPS_PROXY"),
            OsString::from("http://p:8080")
        )]
    );
}

#[tokio::test]
async fn read_bounded_stream_handles_none_exact_fit_overflow_and_io_error() {
    let mut payload = vec![b'x'; 262_144];
    let captured = read_bounded_stream(Some(payload.as_slice()), MAX_PROBE_OUTPUT_BYTES, "stdout")
        .await
        .expect("a 256 KiB probe response fits");
    assert_eq!(captured.len(), payload.len());
    payload.push(b'x');
    assert!(
        read_bounded_stream(Some(payload.as_slice()), MAX_PROBE_OUTPUT_BYTES, "stdout")
            .await
            .is_err()
    );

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
        "test -z \"${OPENAI_API_KEY+x}\" || exit 1\ntest -z \"${GITHUB_TOKEN+x}\" || exit 1\ntest -z \"${COSIGN_TRUSTED_ROOT+x}\" || exit 1\necho 'GitVersion:    v3.1.6'",
        "if defined OPENAI_API_KEY exit /b 1\r\nif defined GITHUB_TOKEN exit /b 1\r\nif defined COSIGN_TRUSTED_ROOT exit /b 1\r\necho GitVersion:    v3.1.6",
    )
    .await;

    require_fixed_cosign(&script, Duration::from_secs(10))
        .await
        .expect("fixed cosign version probe passes");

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

    let (_dir, script) = make_script_async(
        "staged-reformed",
        "test -z \"${OPENAI_API_KEY+x}\" || exit 1\ntest -z \"${GITHUB_TOKEN+x}\" || exit 1\necho 'reformed 1.5.0'",
        "if defined OPENAI_API_KEY exit /b 1\r\nif defined GITHUB_TOKEN exit /b 1\r\necho reformed 1.5.0",
    )
    .await;

    super::super::install::reports_version(&script, "1.5.0", Duration::from_secs(10))
        .await
        .expect("matching staged binary version passes");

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
        "HTTPS_PROXY",
        "HERMES_TEST_UNRELATED",
    ]);
    std::env::set_var("OPENAI_API_KEY", "verify-scrub-sentinel-a");
    std::env::set_var("AWS_SECRET_ACCESS_KEY", "verify-scrub-sentinel-b");
    std::env::set_var("COSIGN_TRUSTED_ROOT", "/untrusted/root.json");
    std::env::set_var("TUF_ROOT", "/untrusted/cache");
    std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:8080");
    std::env::set_var("HERMES_TEST_UNRELATED", "must-be-stripped");

    let (dir, script) = make_script_async(
        "env-dump",
        "test -z \"${OPENAI_API_KEY+x}\" || exit 1\ntest -z \"${AWS_SECRET_ACCESS_KEY+x}\" || exit 1\ntest -z \"${COSIGN_TRUSTED_ROOT+x}\" || exit 1\ntest -z \"${HERMES_TEST_UNRELATED+x}\" || exit 1\necho \"TUF_ROOT=$TUF_ROOT\"\necho \"HTTPS_PROXY=$HTTPS_PROXY\"",
        "if defined OPENAI_API_KEY exit /b 1\r\nif defined AWS_SECRET_ACCESS_KEY exit /b 1\r\nif defined COSIGN_TRUSTED_ROOT exit /b 1\r\nif defined HERMES_TEST_UNRELATED exit /b 1\r\nsetlocal EnableDelayedExpansion\r\necho TUF_ROOT=!TUF_ROOT!\r\necho HTTPS_PROXY=!HTTPS_PROXY!",
    )
    .await;
    let cache_dir = dir.path().join("trust-cache");
    let mut command = tokio::process::Command::new(&script);
    confine(&mut command, &cache_dir);
    let output = run(command, Duration::from_secs(10))
        .await
        .expect("confined env dump succeeds");
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    let vars = parse_env_pairs(&stdout);
    assert!(
        vars.iter()
            .any(|(k, v)| k == "HTTPS_PROXY" && v == "http://127.0.0.1:8080"),
        "expected HTTPS_PROXY preserved"
    );
    let expected_cache = cache_dir.to_string_lossy().into_owned();
    assert!(
        vars.iter()
            .any(|(k, v)| k == "TUF_ROOT" && v == &expected_cache),
        "expected TUF_ROOT to match the test cache directory"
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

async fn bound_and_keep_child(
    program: &Path,
    limit: Duration,
    max_bytes: usize,
) -> (tokio::process::Child, Result<Output, String>) {
    let mut command = tokio::process::Command::new(program);
    command
        .suppress_windows_console()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().expect("spawn probe script");
    let deadline = tokio::time::Instant::now() + limit;
    let result = wait_with_bounded_output(&mut child, deadline, max_bytes, || {
        format!("did not finish within {} s", limit.as_secs())
    })
    .await;
    (child, result)
}

async fn spawn_and_bound(
    program: &Path,
    limit: Duration,
    max_bytes: usize,
) -> Result<Output, String> {
    bound_and_keep_child(program, limit, max_bytes).await.1
}

#[tokio::test]
async fn overflow_and_timeout_stop_the_child_before_returning() {
    let (_flood_dir, flood) = make_script_async(
        "flood-then-sleep",
        "echo '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'\n\
         exec sleep 30",
        "echo 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\r\n\
         ping -n 31 127.0.0.1 >nul",
    )
    .await;
    let (mut child, result) = bound_and_keep_child(&flood, Duration::from_secs(10), 64).await;
    let err = result.expect_err("flooding probe must exceed 64-byte bound");
    assert!(err.contains("stdout exceeded 64 byte limit"), "{err}");
    assert!(
        child.try_wait().expect("try_wait").is_some(),
        "overflowing probe must be killed and reaped before the error returns"
    );

    let (_slow_dir, slow) =
        make_script_async("slow-30s", "exec sleep 30", "ping -n 31 127.0.0.1 >nul").await;
    let (mut child, result) =
        bound_and_keep_child(&slow, Duration::from_millis(60), MAX_PROBE_OUTPUT_BYTES).await;
    let err = result.expect_err("slow probe must time out");
    assert!(err.contains("did not finish"), "{err}");
    assert!(
        child.try_wait().expect("try_wait").is_some(),
        "timed-out probe must be killed and reaped before the error returns"
    );
}
