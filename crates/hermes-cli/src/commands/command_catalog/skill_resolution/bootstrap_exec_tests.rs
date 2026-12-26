// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[tokio::test]
async fn timing_out_after_the_shell_exits_stops_its_background_writer() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    let mut cmd = tokio::process::Command::new("/bin/sh");
    cmd.current_dir(dir.path())
        .env_clear()
        .arg("-c")
        .arg("(/bin/sleep 2; echo late > marker) & echo ready > started");
    let mut capture = Box::pin(run_bounded_command(&mut cmd, 128, StreamCaptureMode::Head));
    let started = dir.path().join("started");
    let wait_for_start = async {
        while !tokio::fs::try_exists(&started).await.expect("started") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = &mut capture => panic!("the capture ended before its background writer"),
        started = tokio::time::timeout(Duration::from_secs(30), wait_for_start) => {
            started.expect("the shell started");
        }
    }
    // Time for the shell to exit. Its writer still holds the output open.
    assert!(tokio::time::timeout(Duration::from_millis(100), &mut capture)
        .await
        .is_err());
    drop(capture);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(!tokio::fs::try_exists(dir.path().join("marker")).await.expect("late marker"));
}

/// Runs in a child copy of this test binary, so the PATH that is not UTF-8
/// never enters this process.
#[tokio::test]
async fn a_bootstrap_command_inherits_a_path_that_is_not_utf8() {
    use std::os::unix::ffi::OsStringExt as _;

    const CHILD: &str = "HERMES_TEST_BOOTSTRAP_PATH_CHILD";
    let mut path = std::env::var_os("PATH").expect("PATH").into_vec();
    if std::env::var_os(CHILD).is_none() {
        path.extend_from_slice(b":/odd\xff");
        let module = module_path!().split_once("::").expect("crate prefix").1;
        let output = tokio::process::Command::new(std::env::current_exe().expect("test binary"))
            .arg("--exact")
            .arg(format!(
                "{module}::a_bootstrap_command_inherits_a_path_that_is_not_utf8"
            ))
            .env(CHILD, "1")
            .env("PATH", std::ffi::OsString::from_vec(path))
            .output()
            .await
            .expect("child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
        return;
    }
    assert!(path.ends_with(b":/odd\xff"));
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    let script = "printf %s \"$PATH\" > value";
    let command = ParsedBootstrapCommand {
        display: script.into(),
        executable: "sh".into(),
        args: vec!["-c".into(), script.into()],
    };
    execute_bootstrap_command(dir.path(), &command)
        .await
        .expect("bootstrap");
    let value = tokio::fs::read(dir.path().join("value"))
        .await
        .expect("value");
    assert_eq!(value, path);
}

/// A backslash still marks the executable as a path inside the skill
/// directory, and a 4 KiB failure output, far under the cap, is kept whole.
#[tokio::test]
async fn bootstrap_exec_runs_backslash_paths_in_the_skill_dir_and_keeps_4_kib_output() {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join")
        .expect("tempdir");
    std::os::unix::fs::symlink("/bin/sh", dir.path().join("sh\\x")).expect("symlink");
    let command = ParsedBootstrapCommand {
        display: "sh\\x".into(),
        executable: "sh\\x".into(),
        args: vec![
            "-c".into(),
            "head -c 4096 /dev/zero | tr '\\0' a; exit 1".into(),
        ],
    };
    let msg = execute_bootstrap_command(dir.path(), &command)
        .await
        .expect_err("exit 1")
        .to_string();
    assert!(
        msg.contains("sh\\\\x") && msg.contains(&"a".repeat(4096)) && !msg.contains("[truncated]"),
        "{msg}"
    );
}

struct FailingAsyncReader;

impl tokio::io::AsyncRead for FailingAsyncReader {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Err(std::io::Error::other("pipe read failed")))
    }
}

#[tokio::test]
async fn read_bounded_output_pair_collects_streams_and_propagates_read_errors() {
    let (out, err) = read_bounded_output_pair(
        Some(&b"stdout-ok"[..]),
        Some(&b"stderr-ok"[..]),
        64,
        StreamCaptureMode::Head,
    )
    .await
    .expect("both streams");
    assert_eq!(out.bytes, b"stdout-ok");
    assert_eq!(err.bytes, b"stderr-ok");
    assert!(!out.truncated && !err.truncated);

    let err_out = read_bounded_output_pair(
        Some(FailingAsyncReader),
        Some(&b"ok"[..]),
        64,
        StreamCaptureMode::Head,
    )
    .await
    .expect_err("stdout error");
    assert!(err_out.to_string().contains("pipe read failed"));

    let err_err = read_bounded_output_pair(
        Some(&b"ok"[..]),
        Some(FailingAsyncReader),
        64,
        StreamCaptureMode::Head,
    )
    .await
    .expect_err("stderr error");
    assert!(err_err.to_string().contains("pipe read failed"));
}
