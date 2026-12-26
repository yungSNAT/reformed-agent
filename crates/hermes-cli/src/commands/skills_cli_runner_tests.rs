// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

const MODE_ENV: &str = "HERMES_TEST_SKILLS_BOUNDED_MODE";
const FLOOD_BYTES: usize = 1024 * 1024;

struct FailingAsyncReader;

impl tokio::io::AsyncRead for FailingAsyncReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("pipe failure")))
    }
}

/// A command that reruns `test` in this test binary with `mode` set.
fn child_command(test: &str, mode: &str) -> tokio::process::Command {
    let (_, test_name) = test.split_once("::").expect("test is in child module");
    let exe = std::env::current_exe().expect("current test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(["--exact", test_name, "--nocapture"])
        .env(MODE_ENV, mode);
    cmd
}

#[test]
fn only_read_only_actions_get_a_time_limit() {
    for action in [
        "list", "browse", "search", "inspect", "check", "audit", "quality",
    ] {
        assert_eq!(
            skills_cli_timeout(Some(action)),
            Some(SKILLS_CLI_READ_ONLY_TIMEOUT),
            "{action}"
        );
    }
    for action in [
        "install",
        "update",
        "sync",
        "publish",
        "subscribe",
        "tap",
        "uninstall",
        "remove",
        "reset",
        "snapshot",
        "config",
        "opt-in",
        "opt-out",
    ] {
        assert_eq!(skills_cli_timeout(Some(action)), None, "{action}");
    }
    assert_eq!(skills_cli_timeout(None), None);
}

#[tokio::test]
async fn read_capped_stream_handles_none_exact_truncation_and_error() {
    let empty = read_capped_stream(None::<&[u8]>, 32)
        .await
        .expect("none stream returns empty vec");
    assert!(empty.is_empty());

    let exact = read_capped_stream(Some(&b"hello"[..]), 5)
        .await
        .expect("exact-cap stream succeeds");
    assert_eq!(exact, b"hello");

    let oversized = [b'z'; 128];
    let capped = read_capped_stream(Some(&oversized[..]), 16)
        .await
        .expect("oversized stream truncates and drains");
    assert!(capped.starts_with(&[b'z'; 16]));
    assert!(capped.ends_with(b"\n...[output truncated]"));

    let err = read_capped_stream(Some(FailingAsyncReader), 16)
        .await
        .expect_err("failing reader must return error");
    assert!(err.to_string().contains("pipe failure"), "{err}");
}

#[tokio::test]
async fn bounded_skills_command_kills_on_timeout_and_drains_large_output() {
    if let Ok(mode) = std::env::var(MODE_ENV) {
        if mode == "sleep" {
            tokio::time::sleep(Duration::from_secs(10)).await;
        } else if mode == "flood" {
            let chunk = "a".repeat(FLOOD_BYTES);
            println!("{chunk}");
            eprintln!("{chunk}");
        }
        return;
    }
    let test = concat!(
        module_path!(),
        "::bounded_skills_command_kills_on_timeout_and_drains_large_output"
    );

    let started = Instant::now();
    let timeout_err = run_bounded_skills_command(
        child_command(test, "sleep"),
        Some(Duration::from_millis(500)),
        1024,
    )
    .await
    .expect_err("sleeping child should time out");
    assert!(
        timeout_err.to_string().contains("timed out after 500ms"),
        "{timeout_err}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "timed-out child must be killed, not awaited: {:?}",
        started.elapsed()
    );

    // 1 MiB per stream overflows any pipe buffer, so this only finishes if the
    // reader keeps draining past the cap.
    let started = Instant::now();
    let output = run_skills_cli(child_command(test, "flood"), Some("list"))
        .await
        .expect("flood child should succeed with truncated streams");
    let (stdout, stderr) = output.split_once("\n\nstderr:\n").expect("both streams");
    let marker = "\n...[output truncated]";
    assert!(stdout.ends_with(marker));
    assert!(stdout.len() <= 524_288 + marker.len());
    assert_eq!(
        stderr.strip_suffix(marker).expect("stderr capped").len(),
        524_288
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );

    let untimed = run_bounded_skills_command(child_command(test, "quiet"), None, 1024)
        .await
        .expect("a state-changing action runs without a time limit");
    assert!(!untimed.starts_with("(exit:"), "{untimed}");
}

#[tokio::test]
async fn bounded_skills_command_reports_spawn_error() {
    let missing_dir = tempfile::tempdir().expect("create tempdir");
    let bad_cmd = tokio::process::Command::new(missing_dir.path().join("no-such-skills-bin"));
    let spawn_err = run_skills_cli(bad_cmd, Some("install"))
        .await
        .expect_err("missing binary should fail to spawn");
    assert!(
        spawn_err
            .to_string()
            .contains("Failed to execute skills command"),
        "{spawn_err}"
    );
}
