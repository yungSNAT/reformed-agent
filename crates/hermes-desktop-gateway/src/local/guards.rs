// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bounded I/O, accept concurrency, and loopback origin guards for local mode.

#[cfg(unix)]
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::Arc;

#[cfg(unix)]
use serde_json::Value;
#[cfg(unix)]
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Maximum bytes read from `gateway.lock` when inspecting the holder PID.
#[cfg(unix)]
pub(super) const MAX_LOCK_RECORD_BYTES: u64 = 4 << 10;

/// Maximum trailing bytes read from the daemon log when reporting a start failure.
#[cfg(unix)]
pub(super) const MAX_LOG_TAIL_BYTES: u64 = 16 << 10;

/// Maximum number of concurrent control socket handler tasks.
#[cfg(unix)]
pub(super) const MAX_CONTROL_CONNECTIONS: usize = 64;

/// Acquires a control-connection concurrency permit without blocking the accept loop.
#[cfg(unix)]
pub(super) fn try_acquire_control_permit(permits: &Arc<Semaphore>) -> Option<OwnedSemaphorePermit> {
    Arc::clone(permits).try_acquire_owned().ok()
}

/// The pid the lock's record names, read from the start of `file` with a strict size cap.
#[cfg(unix)]
pub(super) fn record_pid(file: &mut std::fs::File) -> Option<u32> {
    let mut record = String::new();
    file.by_ref()
        .take(MAX_LOCK_RECORD_BYTES + 1)
        .read_to_string(&mut record)
        .ok()?;
    if record.len() as u64 > MAX_LOCK_RECORD_BYTES {
        return None;
    }
    let pid = serde_json::from_str::<Value>(&record).ok()?["pid"].as_u64()?;
    u32::try_from(pid).ok()
}

/// The last lines the start wrote from a regular file, capped at [`MAX_LOG_TAIL_BYTES`]
/// and trimmed to at most [`super::MAX_DETAIL`] characters.
#[cfg(unix)]
pub(super) fn log_tail(path: &Path, offset: u64) -> String {
    let file = std::fs::OpenOptions::new()
        .read(true)
        // Disjoint bits, so `+` is `|`; `|` would leave an equivalent `^` mutant.
        .custom_flags(libc::O_NOFOLLOW + libc::O_NONBLOCK)
        .open(path);
    if let Ok(file) = file {
        if let Some(meta) = file.metadata().ok().filter(std::fs::Metadata::is_file) {
            return read_log_tail(file, offset, meta.len());
        }
    }
    String::new()
}

#[cfg(unix)]
pub(super) fn read_log_tail(mut file: std::fs::File, offset: u64, observed_len: u64) -> String {
    let from = offset.max(observed_len.saturating_sub(MAX_LOG_TAIL_BYTES));
    if file.seek(SeekFrom::Start(from)).is_err() {
        return String::new();
    }
    let mut raw = Vec::new();
    let _ = file.take(MAX_LOG_TAIL_BYTES).read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let text = text.trim();
    let skip = text.chars().count().saturating_sub(super::MAX_DETAIL);
    text.chars().skip(skip).collect()
}

/// `http(s)://<loopback ip>:<port>` with nothing else, requiring `[...]` brackets strictly
/// for IPv6 addresses and forbidding brackets around IPv4 addresses.
pub(super) fn loopback_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let Some((host, port)) = rest.rsplit_once(':') else {
        return false;
    };
    if !port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|p| p > 0) {
        return false;
    }
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        inner
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback())
    } else {
        host.parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
    }
}

#[cfg(test)]
#[path = "bounds_tests.rs"]
mod bounds_tests;
