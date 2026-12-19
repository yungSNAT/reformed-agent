//! The profile's `gateway.sock`, with the legacy desktop's owner and mode checks.

use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::net::SocketAddr;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Value;

use crate::attach::CONTROL_TIMEOUT;
use crate::attach::PERMANENT;
use crate::attach::resolve_local;
use crate::rpc::GatewayToken;

/// Largest control reply read, including its newline.
const MAX_LINE: u64 = 64 << 10;

/// Finds the gateway serving `home` over its control socket and mints a fresh one-use ticket.
pub fn resolve(home: &Path) -> Result<(SocketAddr, GatewayToken), String> {
    let uid = current_uid()
        .ok()
        .ok_or("cannot read the current user ID")?;
    let (home, socket) = checked_socket(home, uid)?;
    resolve_local(&home, |payload| query(&socket, uid, payload))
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
    peer_uid(&ours)
}

/// The effective user ID of the process at the other end of `stream`, which stays blocking.
fn peer_uid(stream: &UnixStream) -> std::io::Result<u32> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    let _entered = runtime.enter();
    let peer = stream.try_clone()?;
    peer.set_nonblocking(true)?;
    let uid = tokio::net::UnixStream::from_std(peer)?.peer_cred()?.uid();
    stream.set_nonblocking(false)?;
    Ok(uid)
}

/// One newline-framed request to a socket served by `uid`, and its reply, read up to
/// `MAX_LINE` bytes. The path is checked before connecting, so the peer is checked after.
fn query(socket: &Path, uid: u32, payload: &Value) -> Result<Value, String> {
    let stream = UnixStream::connect(socket)
        .map_err(|err| format!("cannot connect to gateway.sock: {err}"))?;
    let peer = peer_uid(&stream).ok().ok_or("cannot verify gateway.sock")?;
    if peer != uid {
        return Err(format!("{PERMANENT}gateway.sock is served by another user"));
    }
    let _ = stream.set_read_timeout(Some(CONTROL_TIMEOUT));
    let _ = stream.set_write_timeout(Some(CONTROL_TIMEOUT));
    let mut raw = Vec::new();
    (&stream)
        .write_all(format!("{payload}\n").as_bytes())
        .and_then(|()| BufReader::new((&stream).take(MAX_LINE)).read_until(b'\n', &mut raw))
        .map_err(|err| format!("the local gateway did not answer: {err}"))?;
    serde_json::from_slice(&raw).map_err(|_| "malformed control socket reply".to_owned())
}

#[cfg(test)]
#[path = "unix_tests.rs"]
mod tests;
