// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Short startup probes only. The supervisor owns the pipe, even if a
//! descendant outlives the command. Dropping the read cancels it in place.

use std::io;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;
use std::time::Instant;

use tokio::io::AsyncRead;
use tokio::io::AsyncReadExt;

use super::Event;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::pipe;

/// How long to read on after the command ends, as a process it left may hold its output open.
const DRAIN: Duration = Duration::from_millis(500);

pub(super) enum Reply {
    Output(Vec<u8>),
    /// The command failed, with what it wrote, or wrote too much, with nothing.
    Refused(Vec<u8>),
    Timeout,
    Stop,
}

#[cfg(unix)]
async fn pipe() -> io::Result<(impl AsyncRead + Unpin, Stdio)> {
    let (writer, reader) = tokio::net::unix::pipe::pipe()?;
    Ok((reader, writer.into_blocking_fd()?.into()))
}

fn stopping(inbox: &Receiver<Event>) -> bool {
    matches!(
        inbox.try_recv(),
        Ok(Event::Stop) | Err(TryRecvError::Disconnected)
    )
}

pub(super) fn run(
    mut command: Command,
    inbox: &Receiver<Event>,
    limit: u64,
    deadline: Duration,
) -> io::Result<Reply> {
    if stopping(inbox) {
        return Ok(Reply::Stop);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (reader, writer) = runtime.block_on(pipe())?;
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(writer)
        .spawn()?;
    drop(command);
    let result = runtime.block_on(collect(&mut child, reader, inbox, limit, deadline));
    let _ = child.kill();
    let _ = child.wait();
    result
}

async fn collect(
    child: &mut Child,
    reader: impl AsyncRead + Unpin,
    inbox: &Receiver<Event>,
    limit: u64,
    mut deadline: Duration,
) -> io::Result<Reply> {
    let start = Instant::now();
    let mut output = Vec::new();
    let mut reader = reader.take(limit + 1);
    let mut eof = false;
    loop {
        if stopping(inbox) {
            return Ok(Reply::Stop);
        }
        let remaining = deadline.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(Reply::Timeout);
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let rest = reader.read_to_end(&mut output);
                let _ = tokio::time::timeout(DRAIN, rest).await;
                return Ok(Reply::Refused(output));
            }
            if eof {
                return Ok(Reply::Output(output));
            }
            deadline = deadline.min(start.elapsed() + DRAIN);
        }
        tokio::select! {
            result = reader.read_buf(&mut output), if !eof => {
                eof = result? == 0;
                if output.len() as u64 > limit {
                    return Ok(Reply::Refused(Vec::new()));
                }
            }
            () = tokio::time::sleep(remaining.min(Duration::from_millis(20))) => {}
        }
    }
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
