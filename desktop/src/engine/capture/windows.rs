// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The probe's stdout pipe on Windows. The mutation job runs on Linux, where this file is not
//! compiled, so `desktop/.cargo/mutants.toml` excludes it.

use std::io;
use std::process::Stdio;

use tokio::fs::OpenOptions;
use tokio::io::AsyncRead;
use tokio::net::windows::named_pipe::ServerOptions;

/// Ordinary Windows child stdout uses blocking reads. Only the supervisor's
/// end needs overlapped I/O. Connect both ends before spawning the child.
pub(super) async fn pipe() -> io::Result<(impl AsyncRead + Unpin, Stdio)> {
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(io::Error::other)?;
    let name = format!(
        r"\\.\pipe\reformed-probe-{:032x}",
        u128::from_ne_bytes(nonce)
    );
    let reader = ServerOptions::new()
        .first_pipe_instance(true)
        .max_instances(1)
        .reject_remote_clients(true)
        .access_outbound(false)
        .create(&name)?;
    let writer = OpenOptions::new().write(true).open(name).await?;
    reader.connect().await?;
    Ok((reader, writer.into_std().await.into()))
}
