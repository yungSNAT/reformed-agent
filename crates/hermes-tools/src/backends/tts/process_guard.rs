//! Timeout and bounded-stderr guards for local TTS subprocesses.

use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::time::timeout;

use hermes_core::subprocess::CommandNoWindowExt;
use hermes_core::ToolError;

pub(super) const DEFAULT_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const MAX_SUBPROCESS_STDERR_BYTES: usize = 64 * 1024;

const KILL_REAP_GRACE: Duration = Duration::from_millis(500);
const PIPE_READ_CHUNK_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy)]
pub(super) struct ProcessLimits {
    pub timeout: Duration,
    pub max_stderr_bytes: usize,
}

impl Default for ProcessLimits {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_SUBPROCESS_TIMEOUT,
            max_stderr_bytes: MAX_SUBPROCESS_STDERR_BYTES,
        }
    }
}

#[derive(Debug)]
pub(super) struct BoundedProcessOutput {
    pub status: ExitStatus,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
}

#[derive(Debug)]
pub(super) enum ProcessRunError {
    Spawn(std::io::Error),
    StdinWrite(std::io::Error),
    Wait(std::io::Error),
    TimedOut(Duration),
}

fn append_bounded_chunk(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize, truncated: &mut bool) {
    let remaining = max_bytes.saturating_sub(buf.len());
    if chunk.len() > remaining {
        buf.extend_from_slice(&chunk[..remaining]);
        *truncated = true;
    } else {
        buf.extend_from_slice(chunk);
    }
}

pub(super) async fn read_bounded_stream<R>(reader: Option<R>, max_bytes: usize) -> (Vec<u8>, bool)
where
    R: AsyncRead + Unpin,
{
    let Some(mut stream) = reader else {
        return (Vec::new(), false);
    };
    let mut buf = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => append_bounded_chunk(&mut buf, &chunk[..n], max_bytes, &mut truncated),
        }
    }
    (buf, truncated)
}

pub(super) async fn write_optional_stdin(
    stdin: Option<ChildStdin>,
    payload: Option<&[u8]>,
) -> std::io::Result<()> {
    let Some(bytes) = payload else {
        return Ok(());
    };
    let Some(mut pipe) = stdin else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "child stdin pipe unavailable",
        ));
    };
    pipe.write_all(bytes).await
}

pub(super) fn finalize_process_wait(
    stdin_res: std::io::Result<()>,
    stderr: (Vec<u8>, bool),
    wait_res: std::io::Result<ExitStatus>,
) -> Result<BoundedProcessOutput, ProcessRunError> {
    stdin_res.map_err(ProcessRunError::StdinWrite)?;
    let status = wait_res.map_err(ProcessRunError::Wait)?;
    Ok(BoundedProcessOutput {
        status,
        stderr: stderr.0,
        stderr_truncated: stderr.1,
    })
}

/// Terminates `child` and, on Unix, its process group.
/// Callers must spawn `child` with `process_group(0)` on Unix; after reaping,
/// `child.id()` is `None` and group signalling is skipped.
fn kill_child_tree(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(raw_pid) = child
        .id()
        .and_then(|pid| libc::pid_t::try_from(pid).ok())
        .filter(|&pid| hermes_core::subprocess::validate_signal_group(pid).is_ok())
    {
        // SAFETY: `validate_signal_group` rejects special IDs (<= 1) and our own group;
        // `raw_pid` is the unreaped process group leader created by `process_group(0)`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let _ = libc::kill(-raw_pid, libc::SIGKILL);
        }
    }
    let _ = child.start_kill();
}

#[cfg(windows)]
async fn taskkill_tree(pid: u32) {
    let exe = std::env::var_os("SystemRoot")
        .map(|r| std::path::PathBuf::from(r).join(r"System32\taskkill.exe"))
        .unwrap_or_else(|| std::path::PathBuf::from("taskkill.exe"));
    let mut kill_cmd = Command::new(exe);
    kill_cmd
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .suppress_windows_console();
    let _ = timeout(KILL_REAP_GRACE, kill_cmd.status()).await;
}

struct ChildTreeGuard {
    child: tokio::process::Child,
    armed: bool,
}

impl Drop for ChildTreeGuard {
    fn drop(&mut self) {
        if self.armed {
            kill_child_tree(&mut self.child);
        }
    }
}

/// Runs `cmd` with its inherited environment. The child gets a stdin pipe only
/// when there is a payload to write; otherwise it gets no stdin, so it never
/// reads the agent's terminal or protocol stream.
pub(super) async fn run_bounded_process(
    mut cmd: Command,
    stdin_payload: Option<&[u8]>,
    limits: ProcessLimits,
) -> Result<BoundedProcessOutput, ProcessRunError> {
    let stdin_mode = if stdin_payload.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin_mode)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.suppress_windows_console();
    let child = cmd.spawn().map_err(ProcessRunError::Spawn)?;
    let mut guard = ChildTreeGuard { child, armed: true };
    let stdin = guard.child.stdin.take();
    let stderr = guard.child.stderr.take();

    let wait_result = timeout(limits.timeout, async {
        let (stdin_res, stderr_res) = tokio::join!(
            write_optional_stdin(stdin, stdin_payload),
            read_bounded_stream(stderr, limits.max_stderr_bytes),
        );
        let wait_res = guard.child.wait().await;
        (stdin_res, stderr_res, wait_res)
    })
    .await;

    match wait_result {
        Ok((stdin_res, stderr_res, wait_res)) => {
            guard.armed = false;
            finalize_process_wait(stdin_res, stderr_res, wait_res)
        }
        Err(_) => {
            #[cfg(windows)]
            if let Some(pid) = guard.child.id() {
                taskkill_tree(pid).await;
            }
            kill_child_tree(&mut guard.child);
            guard.armed = false;
            let _ = timeout(KILL_REAP_GRACE, guard.child.wait()).await;
            Err(ProcessRunError::TimedOut(limits.timeout))
        }
    }
}

pub(super) fn format_bounded_stderr(bytes: &[u8], truncated: bool) -> String {
    let text = String::from_utf8_lossy(bytes).trim().to_string();
    if !truncated {
        return text;
    }
    if text.is_empty() {
        "[truncated]".to_string()
    } else {
        format!("{text}...[truncated]")
    }
}

pub(super) fn map_piper_error(err: ProcessRunError, binary: &str) -> ToolError {
    match err {
        ProcessRunError::Spawn(e) => {
            ToolError::ExecutionFailed(format!("Failed to start piper binary '{binary}': {e}"))
        }
        ProcessRunError::StdinWrite(e) => {
            ToolError::ExecutionFailed(format!("Failed writing to piper stdin: {e}"))
        }
        ProcessRunError::Wait(e) => {
            ToolError::ExecutionFailed(format!("piper process failed: {e}"))
        }
        ProcessRunError::TimedOut(duration) => ToolError::ExecutionFailed(format!(
            "piper timed out after {:.1}s",
            duration.as_secs_f64()
        )),
    }
}

pub(super) fn map_command_error(err: ProcessRunError, provider_name: &str) -> ToolError {
    match err {
        ProcessRunError::Spawn(e) => ToolError::ExecutionFailed(format!(
            "TTS command provider '{provider_name}' failed to start: {e}"
        )),
        ProcessRunError::StdinWrite(e) | ProcessRunError::Wait(e) => ToolError::ExecutionFailed(
            format!("TTS command provider '{provider_name}' process failed: {e}"),
        ),
        ProcessRunError::TimedOut(duration) => ToolError::ExecutionFailed(format!(
            "TTS command provider '{provider_name}' timed out after {:.1}s",
            duration.as_secs_f64()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn kill_child_tree_handles_already_reaped_child() {
        #[cfg(unix)]
        let mut cmd = Command::new("true");
        #[cfg(windows)]
        let mut cmd = Command::new("cmd.exe");
        #[cfg(windows)]
        cmd.args(["/C", "exit 0"]);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .suppress_windows_console();
        let mut child = cmd.spawn().expect("spawn exited child");
        assert!(child.wait().await.expect("wait").success());
        assert!(child.id().is_none());
        kill_child_tree(&mut child);
    }
}
