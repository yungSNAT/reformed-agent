//! Bounded async subprocess execution with kill-on-drop and per-stream output caps.

use std::future::Future;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;

/// Maximum bytes retained per subprocess output stream (stdout and stderr).
pub(crate) const MAX_CAPTURED_STREAM_BYTES: usize = 256 * 1024;

const DRAIN_CHUNK_BYTES: usize = 8 * 1024;

#[derive(Debug)]
pub(crate) struct BoundedCommandOutput {
    pub(crate) status: ExitStatus,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) stdout_truncated: bool,
    pub(crate) stderr_truncated: bool,
}

#[derive(Debug)]
pub(crate) enum BoundedCommandError {
    Spawn(io::Error),
    Wait(io::Error),
    TimedOut,
}

pub(crate) async fn read_stream_bounded<R>(
    mut reader: R,
    max_bytes: usize,
) -> io::Result<(Vec<u8>, bool)>
where
    R: AsyncRead + Unpin,
{
    let mut captured = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; DRAIN_CHUNK_BYTES];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        let remaining = max_bytes.saturating_sub(captured.len());
        let keep = read.min(remaining);
        captured.extend_from_slice(&chunk[..keep]);
        if keep < read {
            truncated = true;
        }
    }
    Ok((captured, truncated))
}

pub(super) async fn read_optional_stream<R>(
    reader: Option<R>,
    max_bytes: usize,
) -> io::Result<(Vec<u8>, bool)>
where
    R: AsyncRead + Unpin,
{
    match reader {
        Some(stream) => read_stream_bounded(stream, max_bytes).await,
        None => Ok((Vec::new(), false)),
    }
}

pub(super) async fn write_optional_stdin<W>(stdin: Option<W>, payload: Option<&[u8]>)
where
    W: AsyncWrite + Unpin,
{
    let (Some(mut writer), Some(bytes)) = (stdin, payload) else {
        return;
    };
    if let Err(error) = writer.write_all(bytes).await {
        tracing::trace!(%error, "Failed to write subprocess stdin");
    }
    drop(writer);
}

pub(super) async fn collect_streams_and_status<W, ROut, RErr, FWait>(
    stdin: Option<W>,
    stdin_payload: Option<&[u8]>,
    stdout: Option<ROut>,
    stderr: Option<RErr>,
    wait_fut: FWait,
    max_bytes: usize,
) -> io::Result<BoundedCommandOutput>
where
    W: AsyncWrite + Unpin,
    ROut: AsyncRead + Unpin,
    RErr: AsyncRead + Unpin,
    FWait: Future<Output = io::Result<ExitStatus>>,
{
    let stdin_fut = async {
        write_optional_stdin(stdin, stdin_payload).await;
        Ok::<(), io::Error>(())
    };
    let ((), (stdout, stdout_truncated), (stderr, stderr_truncated)) = tokio::try_join!(
        stdin_fut,
        read_optional_stream(stdout, max_bytes),
        read_optional_stream(stderr, max_bytes),
    )?;
    // Keep the leader unreaped until inherited pipes close, so its group ID
    // cannot be reused during cleanup if a descendant holds a pipe open.
    let status = wait_fut.await?;
    Ok(BoundedCommandOutput {
        status,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

pub(super) async fn resolve_timeout_result<FKill>(
    timed: Result<io::Result<BoundedCommandOutput>, tokio::time::error::Elapsed>,
    kill_child: FKill,
) -> Result<BoundedCommandOutput, BoundedCommandError>
where
    FKill: Future<Output = ()>,
{
    match timed {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => {
            kill_child.await;
            Err(BoundedCommandError::Wait(error))
        }
        Err(_) => {
            kill_child.await;
            Err(BoundedCommandError::TimedOut)
        }
    }
}

/// Spawn `command` with `kill_on_drop(true)`, drain stdout and stderr
/// concurrently up to `MAX_CAPTURED_STREAM_BYTES` each, and explicitly kill
/// the child process if `timeout` elapses.
pub(crate) async fn run_bounded_command(
    command: Command,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
) -> Result<BoundedCommandOutput, BoundedCommandError> {
    run_bounded_command_with_limit(command, stdin_payload, timeout, MAX_CAPTURED_STREAM_BYTES).await
}

#[cfg(unix)]
struct CommandGroup(Option<rustix::process::Pid>);

#[cfg(unix)]
impl Drop for CommandGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

pub(crate) async fn run_bounded_command_with_limit(
    mut command: Command,
    stdin_payload: Option<&[u8]>,
    timeout: Duration,
    max_bytes: usize,
) -> Result<BoundedCommandOutput, BoundedCommandError> {
    command
        .kill_on_drop(true)
        .stdin(if stdin_payload.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    let mut command = {
        use process_wrap::tokio::{CommandWrap, CreationFlags, JobObject, KillOnDrop};
        let mut wrapped = CommandWrap::from(command);
        wrapped.wrap(CreationFlags(
            windows::Win32::System::Threading::CREATE_NO_WINDOW,
        ));
        wrapped.wrap(JobObject);
        wrapped.wrap(KillOnDrop);
        wrapped
    };
    let mut child = command.spawn().map_err(BoundedCommandError::Spawn)?;
    #[cfg(unix)]
    let mut group = CommandGroup(
        child
            .id()
            .and_then(|id| rustix::process::Pid::from_raw(id as i32)),
    );
    #[cfg(not(windows))]
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    #[cfg(windows)]
    let (stdin, stdout, stderr) = (
        child.stdin().take(),
        child.stdout().take(),
        child.stderr().take(),
    );
    let timed = tokio::time::timeout(
        timeout,
        collect_streams_and_status(
            stdin,
            stdin_payload,
            stdout,
            stderr,
            child.wait(),
            max_bytes,
        ),
    )
    .await;
    #[cfg(unix)]
    if matches!(timed, Ok(Ok(_))) {
        group.0 = None;
    }
    resolve_timeout_result(timed, async {
        #[cfg(unix)]
        drop(group);
        let _ = child.start_kill();
        let _ = child.wait().await;
    })
    .await
}
