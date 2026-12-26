// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io::{self, Read, Write};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use hermes_core::subprocess::CommandNoWindowExt;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::process::Command;

use super::exec_guard::{
    collect_streams_and_status, read_optional_stream, read_stream_bounded, reap_after_termination,
    resolve_timeout_result, run_bounded_command, run_bounded_command_with_limit,
    write_optional_stdin, BoundedCommandError, MAX_CAPTURED_STREAM_BYTES,
};

const FIXTURE_ENV: &str = "HERMES_EXEC_GUARD_FIXTURE";
const READY_ENV: &str = "HERMES_EXEC_GUARD_READY";
const LOCK_ENV: &str = "HERMES_EXEC_GUARD_LOCK";

struct FailingStream;

impl AsyncRead for FailingStream {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::other("injected read failure")))
    }
}

impl AsyncWrite for FailingStream {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "injected write failure",
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn child_command(mode: &str) -> Command {
    let exe = std::env::current_exe().expect("resolve current test binary");
    let mut cmd = Command::new(exe);
    cmd.args([
        "--exact",
        "hooks::exec_guard_tests::exec_guard_child",
        "--nocapture",
    ])
    .env(FIXTURE_ENV, mode);
    cmd.suppress_windows_console();
    cmd
}

fn emit_interleaved_oversize() {
    let out_chunk = [b'o'; 4096];
    let err_chunk = [b'e'; 4096];
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    for _ in 0..75 {
        stdout.write_all(&out_chunk).expect("write stdout chunk");
        stderr.write_all(&err_chunk).expect("write stderr chunk");
    }
    stdout.flush().expect("flush stdout");
    stderr.flush().expect("flush stderr");
}

#[test]
fn exec_guard_child() {
    let Ok(mode) = std::env::var(FIXTURE_ENV) else {
        return;
    };
    match mode.as_str() {
        "echo_stdin" => {
            let mut input = String::new();
            io::stdin()
                .read_to_string(&mut input)
                .expect("read fixture stdin");
            let mut out = io::stdout().lock();
            let mut err = io::stderr().lock();
            write!(out, "out:{input}").expect("write fixture stdout");
            write!(err, "err:{input}").expect("write fixture stderr");
            out.flush().expect("flush fixture stdout");
            err.flush().expect("flush fixture stderr");
        }
        "oversize_both" => emit_interleaved_oversize(),
        "sleep" => std::thread::sleep(Duration::from_secs(10)),
        "sleep_short" => std::thread::sleep(Duration::from_secs(8)),
        "detached_background" => {
            #[cfg(windows)]
            {
                use std::os::windows::io::AsRawHandle;
                use windows::Win32::Foundation::{
                    SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
                };
                for raw in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
                    // SAFETY: stdout and stderr handles remain valid for the process
                    // lifetime; clearing HANDLE_FLAG_INHERIT prevents the detached
                    // descendant from inheriting the parent's output pipes.
                    unsafe {
                        SetHandleInformation(HANDLE(raw), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                    }
                    .expect("clear inherit flag on stdio pipe");
                }
            }
            #[expect(
                clippy::zombie_processes,
                reason = "fixture intentionally spawns a detached background descendant that outlives the leader"
            )]
            let _detached = child_command("sleep_short")
                .into_std()
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn detached sleeper");
            let mut out = io::stdout().lock();
            write!(out, "leader-ok").expect("write leader stdout");
            out.flush().expect("flush leader stdout");
        }
        "probe_parent" => {
            child_command("drop_probe").into_std().status().unwrap();
        }
        "drop_probe" => {
            let ready = std::env::var(READY_ENV).expect("ready path env");
            let path = std::env::var_os(LOCK_ENV).expect("lock path env");
            let lock = std::fs::File::create(path).expect("create child lock");
            lock.try_lock().expect("lock child file");
            std::fs::write(ready, "ready").expect("write ready marker");
            std::thread::sleep(Duration::from_secs(10));
        }
        other => panic!("unknown exec_guard fixture {other}"),
    }
}

#[tokio::test]
async fn read_stream_bounded_handles_exact_overflow_and_errors() {
    let (empty, trunc) = read_stream_bounded(&b""[..], 16)
        .await
        .expect("empty stream");
    assert!(empty.is_empty());
    assert!(!trunc);

    let (exact, trunc) = read_stream_bounded(&b"abcd"[..], 4)
        .await
        .expect("exact stream");
    assert_eq!(exact, b"abcd");
    assert!(!trunc);

    let big = [b'z'; 16 * 1024 + 99];
    let (capped, trunc) = read_stream_bounded(big.as_slice(), 1024)
        .await
        .expect("overflow stream");
    assert_eq!(capped.len(), 1024);
    assert!(trunc);

    let err = read_stream_bounded(FailingStream, 64)
        .await
        .expect_err("failing stream should error");
    assert!(err.to_string().contains("injected read failure"));
    assert_eq!(MAX_CAPTURED_STREAM_BYTES, 262_144);
}

#[tokio::test]
async fn optional_stream_and_stdin_helpers_cover_none_and_error_paths() {
    let (bytes, trunc) = read_optional_stream::<&[u8]>(None, 64)
        .await
        .expect("none stream");
    assert!(bytes.is_empty());
    assert!(!trunc);

    let (bytes, trunc) = read_optional_stream(Some(&b"ok"[..]), 64)
        .await
        .expect("some stream");
    assert_eq!(bytes, b"ok");
    assert!(!trunc);

    write_optional_stdin::<Vec<u8>>(None, None).await;
    write_optional_stdin(Some(FailingStream), Some(b"payload")).await;
    let mut sink = Vec::new();
    write_optional_stdin(Some(&mut sink), Some(b"hello")).await;
    assert_eq!(sink, b"hello");
}

#[tokio::test]
async fn collect_and_timeout_resolution_cover_wait_and_timeout_cleanup() {
    let stream_err = collect_streams_and_status(
        Option::<Vec<u8>>::None,
        None,
        Some(FailingStream),
        Option::<&[u8]>::None,
        async { Ok(zero_exit_status()) },
        64,
    )
    .await
    .expect_err("failing stdout stream should propagate from try_join");
    assert!(stream_err.to_string().contains("injected read failure"));

    let wait_err = collect_streams_and_status(
        Option::<Vec<u8>>::None,
        None,
        Some(&b"ok"[..]),
        Some(&b""[..]),
        async { Err(io::Error::other("synthetic wait failure")) },
        64,
    )
    .await;
    let killed = Arc::new(AtomicBool::new(false));
    let killed_wait = Arc::clone(&killed);
    let err = resolve_timeout_result(Ok(wait_err), async move {
        killed_wait.store(true, Ordering::SeqCst);
    })
    .await
    .expect_err("wait error should surface");
    assert!(matches!(err, BoundedCommandError::Wait(_)));
    assert!(killed.load(Ordering::SeqCst));

    let killed_timeout = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&killed_timeout);
    let elapsed = tokio::time::timeout(Duration::from_millis(1), std::future::pending::<()>())
        .await
        .expect_err("pending future should time out");
    let timeout_err = resolve_timeout_result(Err(elapsed), async move {
        flag.store(true, Ordering::SeqCst);
    })
    .await
    .expect_err("timeout should surface");
    assert!(matches!(timeout_err, BoundedCommandError::TimedOut));
    assert!(killed_timeout.load(Ordering::SeqCst));
}

#[tokio::test]
async fn run_bounded_command_captures_stdin_stdout_and_stderr() {
    let cmd = child_command("echo_stdin");
    let output = run_bounded_command(cmd, Some(b"ping-payload"), Duration::from_secs(10))
        .await
        .expect("echo_stdin child should succeed");
    assert!(output.status.success());
    assert!(!output.stdout_truncated);
    assert!(!output.stderr_truncated);
    assert!(String::from_utf8_lossy(&output.stdout).contains("out:ping-payload"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("err:ping-payload"));
}

#[tokio::test]
async fn run_bounded_command_caps_concurrent_oversize_stdout_and_stderr() {
    let cmd = child_command("oversize_both");
    let output = run_bounded_command(cmd, None, Duration::from_secs(15))
        .await
        .expect("oversize child should complete without deadlock");
    assert!(output.status.success());
    assert_eq!(output.stdout.len(), MAX_CAPTURED_STREAM_BYTES);
    assert_eq!(output.stderr.len(), MAX_CAPTURED_STREAM_BYTES);
    assert!(output.stdout_truncated);
    assert!(output.stderr_truncated);

    let small_cap = child_command("echo_stdin");
    let capped =
        run_bounded_command_with_limit(small_cap, Some(b"abcdef"), Duration::from_secs(10), 4)
            .await
            .expect("small cap child should succeed");
    assert_eq!(capped.stdout.len(), 4);
    assert!(capped.stdout_truncated);
}

#[tokio::test]
async fn run_bounded_command_kills_child_on_timeout_and_on_spawn_error() {
    let mut missing = Command::new("/definitely/missing/exec-guard-binary");
    missing.suppress_windows_console();
    let spawn_err = run_bounded_command(missing, None, Duration::from_secs(2))
        .await
        .expect_err("missing binary should fail to spawn");
    assert!(matches!(spawn_err, BoundedCommandError::Spawn(_)));

    let started = Instant::now();
    let sleeper = child_command("sleep");
    let err = run_bounded_command(sleeper, None, Duration::from_millis(200))
        .await
        .expect_err("sleeping child should time out");
    assert!(matches!(err, BoundedCommandError::TimedOut));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "timed-out child should be terminated promptly"
    );
}

#[tokio::test]
async fn run_bounded_command_kills_child_when_future_is_dropped() {
    assert_probe_released("drop_probe", false).await;
}

#[tokio::test]
async fn run_bounded_command_returns_when_leader_exits_with_detached_background_descendant() {
    let started = Instant::now();
    let output = run_bounded_command(
        child_command("detached_background"),
        None,
        Duration::from_secs(5),
    )
    .await
    .expect("leader exit should succeed despite detached background descendant");
    assert!(output.status.success());
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "runner should not wait for detached descendant"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("leader-ok"));
}

#[cfg(unix)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

#[cfg(windows)]
fn zero_exit_status() -> std::process::ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(0)
}

#[tokio::test]
async fn reap_after_termination_reaps_normally_and_bounds_failed_or_stuck_cleanup() {
    let ok_status = zero_exit_status();
    assert!(
        reap_after_termination(
            Ok(()),
            async move { Ok(ok_status) },
            Duration::from_secs(1),
            Duration::from_millis(20),
        )
        .await
    );

    let stuck_start = Instant::now();
    assert!(
        !reap_after_termination(
            Ok(()),
            std::future::pending(),
            Duration::from_millis(40),
            Duration::from_millis(10),
        )
        .await
    );
    assert!(stuck_start.elapsed() < Duration::from_secs(1));

    let failed_start = Instant::now();
    assert!(
        !reap_after_termination(
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "EPERM")),
            std::future::pending(),
            Duration::from_secs(5),
            Duration::from_millis(25),
        )
        .await
    );
    assert!(
        failed_start.elapsed() < Duration::from_secs(1),
        "failed kill must use the shorter cleanup bound"
    );

    assert!(
        reap_after_termination(
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "EPERM")),
            async move { Ok(ok_status) },
            Duration::from_secs(5),
            Duration::from_millis(200),
        )
        .await
    );
}

#[cfg(unix)]
#[test]
fn map_group_kill_result_treats_esrch_as_ok_and_surfaces_eperm() {
    use super::exec_guard::map_group_kill_result;
    assert!(map_group_kill_result(Ok(())).is_ok());
    assert!(map_group_kill_result(Err(rustix::io::Errno::SRCH)).is_ok());
    let err = map_group_kill_result(Err(rustix::io::Errno::PERM))
        .expect_err("EPERM must surface as a termination failure");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn hook_cancellation_and_timeout_terminate_descendants() {
    assert_probe_released("probe_parent", false).await;
    assert_probe_released("probe_parent", true).await;
}

async fn assert_probe_released(mode: &str, timeout: bool) {
    let tmp = TempDir::new().expect("temp dir");
    let ready_path = tmp.path().join("ready.txt");
    let lock_path = tmp.path().join("child.lock");
    let mut cmd = child_command(mode);
    cmd.env(READY_ENV, &ready_path).env(LOCK_ENV, &lock_path);

    let limit = Duration::from_secs(if timeout { 3 } else { 30 });
    let mut fut = Box::pin(run_bounded_command(cmd, None, limit));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if tokio::fs::try_exists(&ready_path)
            .await
            .expect("check ready marker")
        {
            break;
        }
        assert!(Instant::now() < deadline, "drop_probe did not become ready");
        tokio::select! {
            _ = &mut fut => panic!("drop_probe exited before being dropped"),
            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
    }
    let probe = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
        .await
        .unwrap()
        .into_std()
        .await;
    assert!(matches!(
        probe.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    if timeout {
        assert!(matches!(fut.await, Err(BoundedCommandError::TimedOut)));
    } else {
        drop(fut);
    }
    // The child holds this lock for 10 seconds unless dropping the future kills it.
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match probe.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => panic!("child lock was not released on drop: {error}"),
        }
    }
}
