// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io;
use std::process::ExitStatus;

use super::exec_bounds::{format_quick_exec_output, map_quick_exec_result};
use super::Gateway;
use crate::hooks::exec_guard::{
    BoundedCommandError, BoundedCommandOutput, MAX_CAPTURED_STREAM_BYTES,
};

struct QuickShellCases {
    shell: &'static str,
    out_cmd: &'static str,
    err_cmd: &'static str,
    empty_cmd: &'static str,
    big_cmd: &'static str,
    sleep_cmd: &'static str,
}

#[cfg(unix)]
fn zero_exit_status() -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    ExitStatus::from_raw(0)
}

#[cfg(windows)]
fn zero_exit_status() -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(0)
}

#[cfg(unix)]
fn quick_shell_cases() -> QuickShellCases {
    QuickShellCases {
        shell: "sh",
        out_cmd: "printf 'hello-quick\\n'",
        err_cmd: "printf 'stderr-quick\\n' >&2",
        empty_cmd: "true",
        big_cmd: "awk 'BEGIN { for (i=0; i<300000; i++) printf \"a\" }'",
        sleep_cmd: "sleep 5",
    }
}

#[cfg(windows)]
fn quick_shell_cases() -> QuickShellCases {
    QuickShellCases {
        shell: "powershell.exe",
        out_cmd: "Write-Output 'hello-quick'",
        err_cmd: "[Console]::Error.WriteLine('stderr-quick')",
        empty_cmd: "exit 0",
        big_cmd: "[Console]::Out.Write('a' * 300000)",
        sleep_cmd: "Start-Sleep -Seconds 10",
    }
}

#[test]
fn map_quick_exec_result_handles_errors_and_output_precedence() {
    let spawn_err = map_quick_exec_result(
        "bad",
        5,
        Err(BoundedCommandError::Spawn(io::Error::other("missing"))),
    )
    .expect_err("spawn error should fail");
    assert!(spawn_err.to_string().contains("quick command `bad` failed"));

    let wait_err = map_quick_exec_result(
        "wait",
        5,
        Err(BoundedCommandError::Wait(io::Error::other("io"))),
    )
    .expect_err("wait error should fail");
    assert!(wait_err.to_string().contains("quick command `wait` failed"));

    let timeout_msg = map_quick_exec_result("slow", 3, Err(BoundedCommandError::TimedOut))
        .expect("timeout maps to user message");
    assert_eq!(timeout_msg, "Quick command `slow` timed out after 3s.");

    let stdout_wins = BoundedCommandOutput {
        status: zero_exit_status(),
        stdout: b"out-val\n".to_vec(),
        stderr: b"err-val\n".to_vec(),
        stdout_truncated: false,
        stderr_truncated: false,
    };
    assert_eq!(format_quick_exec_output(&stdout_wins), "out-val");

    let stdout_cut = BoundedCommandOutput {
        stdout: b"out-val\n".to_vec(),
        stdout_truncated: true,
        stderr_truncated: false,
        ..stdout_wins
    };
    assert_eq!(
        format_quick_exec_output(&stdout_cut),
        "out-val\n[output truncated]"
    );

    let stderr_cut = BoundedCommandOutput {
        status: zero_exit_status(),
        stdout: b"  \n".to_vec(),
        stderr: b"err-val\n".to_vec(),
        stdout_truncated: true,
        stderr_truncated: false,
    };
    assert_eq!(format_quick_exec_output(&stderr_cut), "err-val");
    let stderr_cut = BoundedCommandOutput {
        stderr_truncated: true,
        ..stderr_cut
    };
    assert_eq!(
        format_quick_exec_output(&stderr_cut),
        "err-val\n[output truncated]"
    );
    for stdout_truncated in [true, false] {
        let blank = BoundedCommandOutput {
            status: zero_exit_status(),
            stdout: b"  ".to_vec(),
            stderr: b"\n".to_vec(),
            stdout_truncated,
            stderr_truncated: !stdout_truncated,
        };
        assert_eq!(format_quick_exec_output(&blank), "[output truncated]");
    }
}

#[tokio::test]
async fn run_quick_exec_with_shell_captures_stdout_stderr_and_empty() {
    let cases = quick_shell_cases();

    let stdout = Gateway::run_quick_exec_with_shell(cases.shell, "out", cases.out_cmd, 15)
        .await
        .expect("stdout command should succeed");
    assert_eq!(stdout, "hello-quick");

    let stderr = Gateway::run_quick_exec_with_shell(cases.shell, "err", cases.err_cmd, 15)
        .await
        .expect("stderr command should succeed");
    assert!(
        stderr.contains("stderr-quick"),
        "expected stderr-quick, got: {stderr}"
    );

    let empty = Gateway::run_quick_exec_with_shell(cases.shell, "empty", cases.empty_cmd, 15)
        .await
        .expect("empty command should succeed");
    assert_eq!(empty, "Quick command completed with no output.");
}

#[tokio::test]
async fn run_quick_exec_with_shell_caps_oversize_output_and_times_out() {
    let cases = quick_shell_cases();

    let capped = Gateway::run_quick_exec_with_shell(cases.shell, "big", cases.big_cmd, 15)
        .await
        .expect("oversize command should succeed with bounded output");
    let body = capped
        .strip_suffix("\n[output truncated]")
        .expect("oversize output carries the truncation notice");
    assert_eq!(body.len(), MAX_CAPTURED_STREAM_BYTES);
    assert!(body.bytes().all(|b| b == b'a'));

    let timed_out = Gateway::run_quick_exec_with_shell(cases.shell, "slow", cases.sleep_cmd, 1)
        .await
        .expect("timeout should return message");
    assert_eq!(timed_out, "Quick command `slow` timed out after 1s.");
}
