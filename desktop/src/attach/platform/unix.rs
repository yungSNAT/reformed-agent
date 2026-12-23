//! The profile's `gateway.sock`, with the legacy desktop's owner and mode checks.

use std::net::SocketAddr;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::net::UnixStream;

use crate::attach::CONTROL_TIMEOUT;
use crate::attach::PERMANENT;
use crate::attach::resolve_local;
use crate::rpc::GatewayToken;

/// Largest control reply read, including its newline.
const MAX_LINE: u64 = 64 << 10;

/// Finds the gateway serving `home` over its control socket and mints a fresh one-use ticket.
pub fn resolve(home: &Path) -> Result<(SocketAddr, GatewayToken), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .ok()
        .ok_or("cannot start gateway discovery")?;
    let _entered = runtime.enter();
    let uid = current_uid()
        .ok()
        .ok_or("cannot read the current user ID")?;
    let (home, socket) = checked_socket(home, uid)?;
    resolve_local(&home, |payload| {
        runtime
            .block_on(async {
                tokio::time::timeout(CONTROL_TIMEOUT, query(&socket, uid, payload)).await
            })
            .map_err(|_| "the local gateway did not answer: timed out")?
    })
}

/// Returns the canonical home and its socket once both belong to `uid` alone.
fn checked_socket(home: &Path, uid: u32) -> Result<(PathBuf, PathBuf), String> {
    let home = owned_home(home, uid)?;
    let socket = home.join("gateway.sock");
    let meta = std::fs::symlink_metadata(&socket)
        .map_err(|_| "no running local gateway control socket found".to_owned())?;
    if !meta.file_type().is_socket() {
        return Err(format!(
            "{PERMANENT}gateway.sock is not a local Unix socket"
        ));
    }
    if !owned_by(&meta, uid, 0o077) {
        return Err(format!(
            "{PERMANENT}refusing shared gateway socket not owned exclusively by current user"
        ));
    }
    Ok((home, socket))
}

/// Canonicalises `home` and requires a directory owned by `uid` that others cannot write.
fn owned_home(home: &Path, uid: u32) -> Result<PathBuf, String> {
    let (canonical, meta) = std::fs::canonicalize(home)
        .and_then(|home| std::fs::metadata(&home).map(|meta| (home, meta)))
        .map_err(|err| format!("cannot resolve home {}: {err}", home.display()))?;
    if !meta.is_dir() {
        return Err(format!(
            "{PERMANENT}home {} is not a directory",
            canonical.display()
        ));
    }
    if !owned_by(&meta, uid, 0o022) {
        return Err(format!(
            "{PERMANENT}refusing shared gateway in a home writable by other users"
        ));
    }
    Ok(canonical)
}

/// Whether `meta` belongs to `uid` with none of the `forbidden` mode bits set.
fn owned_by(meta: &std::fs::Metadata, uid: u32, forbidden: u32) -> bool {
    meta.uid() == uid && meta.mode() & forbidden == 0
}

/// This process's effective user ID, read without `unsafe` as the peer credential of a local
/// socket pair.
fn current_uid() -> std::io::Result<u32> {
    let (ours, _theirs) = UnixStream::pair()?;
    Ok(ours.peer_cred()?.uid())
}

/// The path is checked before connecting, so check the peer after connecting.
async fn verified_connection(socket: &Path, uid: u32) -> Result<UnixStream, String> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|err| format!("cannot connect to gateway.sock: {err}"))?;
    let peer = stream
        .peer_cred()
        .ok()
        .ok_or("cannot verify gateway.sock")?;
    if peer.uid() != uid {
        return Err(format!("{PERMANENT}gateway.sock is served by another user"));
    }
    Ok(stream)
}

fn no_reply(err: std::io::Error) -> String {
    format!("the local gateway did not answer: {err}")
}

async fn write_request(stream: &mut UnixStream, payload: &Value) -> Result<(), String> {
    stream
        .write_all(format!("{payload}\n").as_bytes())
        .await
        .map_err(no_reply)
}

/// Send one newline-framed request and read at most `MAX_LINE` bytes.
async fn query(socket: &Path, uid: u32, payload: &Value) -> Result<Value, String> {
    let mut stream = verified_connection(socket, uid).await?;
    write_request(&mut stream, payload).await?;
    let mut raw = Vec::new();
    BufReader::new(stream.take(MAX_LINE))
        .read_until(b'\n', &mut raw)
        .await
        .map_err(no_reply)?;
    serde_json::from_slice(&raw).map_err(|_| "malformed control socket reply".to_owned())
}

#[cfg(test)]
#[path = "unix_tests.rs"]
mod tests;
