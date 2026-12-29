// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The profile's `gateway.sock`, with the legacy desktop's owner and mode checks.

use std::net::SocketAddr;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use rustix::fs::FlockOperation;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::io::Errno;
use serde_json::Value;
use tokio::io::AsyncBufReadExt;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;
use tokio::net::UnixStream;

use crate::attach::CONTROL_TIMEOUT;
use crate::attach::PERMANENT;
use crate::attach::health;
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
        .ok_or("The app could not look for the shared gateway")?;
    let _entered = runtime.enter();
    let uid = current_uid()
        .ok()
        .ok_or("The app could not check which user is signed in")?;
    let (home, socket) = checked_socket(home, uid)?;
    let control = |payload: &Value| {
        runtime
            .block_on(async {
                tokio::time::timeout(CONTROL_TIMEOUT, query(&socket, uid, payload)).await
            })
            .map_err(|_| "The shared gateway did not answer: timed out")?
    };
    resolve_local(&home, control, |addr| {
        health::require_same_version(addr, CONTROL_TIMEOUT)
    })
}

/// Whether a gateway has claimed `home`, as it does before it is ready: it holds `gateway.lock`.
pub(crate) fn claimed(home: &Path) -> bool {
    // A link or a FIFO in place of the lock is neither followed nor waited for.
    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::NOFOLLOW)
        .union(OFlags::NONBLOCK)
        .union(OFlags::CLOEXEC);
    rustix::fs::open(home.join("gateway.lock"), FLAGS, Mode::empty()).is_ok_and(|lock| {
        rustix::fs::flock(&lock, FlockOperation::NonBlockingLockShared) == Err(Errno::WOULDBLOCK)
    })
}

/// Returns the canonical home and its socket once both belong to `uid` alone.
fn checked_socket(home: &Path, uid: u32) -> Result<(PathBuf, PathBuf), String> {
    let home = owned_home(home, uid)?;
    let socket = home.join("gateway.sock");
    let meta = std::fs::symlink_metadata(&socket)
        .map_err(|_| "No shared gateway was found for this profile".to_owned())?;
    if !meta.file_type().is_socket() {
        return Err(format!(
            "{PERMANENT}The file gateway.sock in the profile folder is not a gateway connection"
        ));
    }
    if !owned_by(&meta, uid, 0o077) {
        return Err(format!(
            "{PERMANENT}The file gateway.sock in the profile folder does not belong only to you, so the app did not connect"
        ));
    }
    Ok((home, socket))
}

/// Canonicalises `home` and requires a directory owned by `uid` that others cannot write.
fn owned_home(home: &Path, uid: u32) -> Result<PathBuf, String> {
    let (canonical, meta) = std::fs::canonicalize(home)
        .and_then(|home| std::fs::metadata(&home).map(|meta| (home, meta)))
        .map_err(|err| {
            format!(
                "The app could not open the profile folder {}: {err}",
                home.display()
            )
        })?;
    if !meta.is_dir() {
        return Err(format!(
            "{PERMANENT}The profile folder {} is not a folder",
            canonical.display()
        ));
    }
    if !owned_by(&meta, uid, 0o022) {
        return Err(format!(
            "{PERMANENT}Other users can change the profile folder, so the app did not connect"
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
        .map_err(|err| format!("The app could not connect to the shared gateway: {err}"))?;
    let peer = stream
        .peer_cred()
        .ok()
        .ok_or("The app could not check who runs the shared gateway")?;
    if peer.uid() != uid {
        return Err(format!(
            "{PERMANENT}Another user runs the shared gateway, so the app did not connect"
        ));
    }
    Ok(stream)
}

fn no_reply(err: std::io::Error) -> String {
    format!("The shared gateway did not answer: {err}")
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
    serde_json::from_slice(&raw)
        .map_err(|_| "The shared gateway sent an answer that this app cannot read".to_owned())
}

#[cfg(test)]
#[path = "unix_tests.rs"]
mod tests;
