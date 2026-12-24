//! Bounded streaming stdout/stderr collection for `shell::output_with_stdin`.

use std::io;
use std::process::Output;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};

/// Maximum bytes retained per stream (`stdout` and `stderr`) from a helper
/// subprocess before excess bytes are drained without buffering.
pub(crate) const MAX_SHELL_STREAM_BYTES: usize = 1024 * 1024;

pub(super) fn take_pipe<T>(pipe: Option<T>, name: &str) -> io::Result<T> {
    pipe.ok_or_else(|| io::Error::other(format!("child process {name} pipe was not captured")))
}

fn take_child_pipes(child: &mut Child) -> io::Result<(ChildStdin, ChildStdout, ChildStderr)> {
    let stdin = take_pipe(child.stdin.take(), "stdin")?;
    let stdout = take_pipe(child.stdout.take(), "stdout")?;
    let stderr = take_pipe(child.stderr.take(), "stderr")?;
    Ok((stdin, stdout, stderr))
}

pub(super) async fn write_all_and_close<W: AsyncWrite + Unpin>(
    mut writer: W,
    content: &[u8],
) -> io::Result<()> {
    writer.write_all(content).await?;
    writer.flush().await?;
    drop(writer);
    Ok(())
}

pub(super) async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let mut captured = Vec::new();
    (&mut reader)
        .take(max_bytes as u64)
        .read_to_end(&mut captured)
        .await?;
    if captured.len() == max_bytes {
        tokio::io::copy(&mut reader, &mut tokio::io::sink()).await?;
    }
    Ok(captured)
}

pub(super) async fn collect_bounded_output(
    child: &mut Child,
    content: &[u8],
    max_stream_bytes: usize,
) -> io::Result<Output> {
    let (stdin, stdout, stderr) = take_child_pipes(child)?;
    let (written, stdout, stderr, status) = tokio::join!(
        write_all_and_close(stdin, content),
        read_bounded_stream(stdout, max_stream_bytes),
        read_bounded_stream(stderr, max_stream_bytes),
        child.wait(),
    );

    let status = status?;
    let stdout = stdout?;
    let stderr = stderr?;
    if status.success() {
        written?;
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}
