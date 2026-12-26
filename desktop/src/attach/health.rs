// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The version check on a shared gateway, read from its `GET /api/health` answer. That answer
//! needs no credential, so the request carries none.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use super::OTHER_VERSION;

/// Most bytes read from the answer.
const MAX_ANSWER: u64 = 64 << 10;
/// Most characters shown of a version: it is the gateway's own text.
const MAX_SHOWN: usize = 64;

/// Requires the gateway at `addr` to report this app's version within `limit`. Another version is
/// refused for good; a gateway that does not report one is an error that may pass.
pub(super) fn require_same_version(addr: SocketAddr, limit: Duration) -> Result<(), String> {
    let failed = |err: io::Error| {
        format!("The app could not check the version of the shared gateway: {err}")
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(failed)?;
    let answer = runtime
        .block_on(async { tokio::time::timeout(limit, ask(addr)).await })
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
        .map_err(failed)?;
    let theirs = version(&answer).ok_or("The shared gateway did not report its version")?;
    let ours = env!("CARGO_PKG_VERSION");
    if theirs == ours {
        return Ok(());
    }
    let [theirs, ours] = [&theirs, ours].map(|v| v.chars().take(MAX_SHOWN).collect::<String>());
    Err(format!(
        "{OTHER_VERSION}{theirs}, but this app is version {ours}. Install matching versions, run `reformed gateway restart`, then reopen the app."
    ))
}

async fn ask(addr: SocketAddr) -> io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!("GET /api/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut answer = Vec::new();
    stream.take(MAX_ANSWER).read_to_end(&mut answer).await?;
    Ok(answer)
}

/// The version in an HTTP 200 answer.
fn version(answer: &[u8]) -> Option<String> {
    let answer = String::from_utf8_lossy(answer);
    let (head, body) = answer.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 200 ") {
        return None;
    }
    let body: Value = serde_json::from_str(body).ok()?;
    body["version"].as_str().map(str::to_owned)
}

#[cfg(test)]
#[path = "health_tests.rs"]
pub(super) mod tests;
