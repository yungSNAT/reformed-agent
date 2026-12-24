//! Version-aware changed-content read-loop guard for `read_file`.
//!
//! Tracks each `(canonical_path, line_range)` with a content identity made of
//! served-text SHA-256 plus on-disk `(size, mtime)` metadata and a monotonic
//! read version. Identical re-reads of an unchanged region warn on the 3rd
//! read and block on the 4th; any content or metadata change (or explicit
//! `write_file`/`patch` invalidation) resets the counter immediately.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Maximum tracked `(path, range)` entries kept per session (LRU-evicted).
pub(crate) const MAX_LOOP_ENTRIES: usize = 256;

/// Repeated identical read count at which a loop warning is attached.
pub(crate) const READ_LOOP_WARN_THRESHOLD: u32 = 3;

/// Repeated identical read count at which the read is blocked.
pub(crate) const READ_LOOP_BLOCK_THRESHOLD: u32 = 4;

/// Normalized line window read from a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ReadRange {
    Forward { offset: u64, limit: Option<u64> },
    Tail { last_lines: u64, limit: Option<u64> },
}

/// Per-session lookup key combining canonical file path and line range.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ReadLoopKey {
    pub path: PathBuf,
    pub range: ReadRange,
}

/// On-disk metadata snapshot `(size, mtime)` for local files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DiskMetadataStamp {
    pub size: u64,
    pub mtime_nanos: Option<i128>,
}

/// Content identity combining served text hash and optional disk metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadContentFingerprint {
    pub content_len: usize,
    pub content_sha256: [u8; 32],
    pub disk_meta: Option<DiskMetadataStamp>,
}

impl ReadContentFingerprint {
    pub(crate) fn compute(content: &str, disk_meta: Option<DiskMetadataStamp>) -> Self {
        Self {
            content_len: content.len(),
            content_sha256: Sha256::digest(content.as_bytes()).into(),
            disk_meta,
        }
    }
}

/// Decision returned by the read-loop guard after observing a read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReadLoopVerdict {
    Allow {
        count: u32,
        version: u64,
    },
    Warn {
        count: u32,
        version: u64,
        warning: String,
    },
    Block {
        count: u32,
        version: u64,
        notice: String,
    },
}

#[derive(Debug, Clone, Copy)]
struct ReadLoopEntry {
    fingerprint: Option<ReadContentFingerprint>,
    version: u64,
    repeat_count: u32,
    used: u64,
}

/// Bounded per-session LRU tracker for version-aware duplicate-read detection.
pub(crate) struct ReadLoopTracker {
    entries: HashMap<ReadLoopKey, ReadLoopEntry>,
    pending: HashMap<String, PendingRead>,
    max_entries: usize,
}

struct PendingRead {
    key: ReadLoopKey,
    fingerprint: ReadContentFingerprint,
    delivered: Option<super::Version>,
    used: u64,
}

impl Default for ReadLoopTracker {
    fn default() -> Self {
        Self::with_capacity_limit(MAX_LOOP_ENTRIES)
    }
}

impl ReadLoopTracker {
    pub(crate) fn with_capacity_limit(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            pending: HashMap::new(),
            max_entries: max_entries.max(1),
        }
    }

    pub(crate) fn record(
        &mut self,
        key: ReadLoopKey,
        fingerprint: ReadContentFingerprint,
        now: u64,
    ) -> ReadLoopVerdict {
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            super::forget_least_used(&mut self.entries, |entry| entry.used);
        }
        let entry = self.entries.entry(key).or_insert(ReadLoopEntry {
            fingerprint: None,
            version: 0,
            repeat_count: 0,
            used: now,
        });
        entry.used = now;
        if entry.fingerprint == Some(fingerprint) {
            entry.repeat_count = entry.repeat_count.saturating_add(1);
        } else {
            entry.fingerprint = Some(fingerprint);
            entry.version = entry.version.saturating_add(1);
            entry.repeat_count = 1;
        }
        verdict_for(entry.repeat_count, entry.version)
    }

    fn preview(
        &mut self,
        call: &str,
        key: ReadLoopKey,
        fingerprint: ReadContentFingerprint,
        now: u64,
    ) -> ReadLoopVerdict {
        let (count, version) = match self.entries.get(&key) {
            Some(entry) if entry.fingerprint == Some(fingerprint) => {
                (entry.repeat_count.saturating_add(1), entry.version)
            }
            Some(entry) => (1, entry.version.saturating_add(1)),
            None => (1, 1),
        };
        self.pending.remove(call);
        if self.pending.len() >= self.max_entries {
            super::forget_least_used(&mut self.pending, |read| read.used);
        }
        self.pending.insert(
            call.to_owned(),
            PendingRead {
                key,
                fingerprint,
                delivered: None,
                used: now,
            },
        );
        verdict_for(count, version)
    }

    pub(super) fn delivered(&mut self, call: &str, intact: bool, returned: &str, deferred: bool) {
        let Some(mut read) = self.pending.remove(call) else {
            return;
        };
        if intact {
            if deferred {
                read.delivered = Some(super::Version::of(returned.as_bytes()));
                self.pending.insert(call.to_owned(), read);
            } else {
                self.record(read.key, read.fingerprint, read.used);
            }
        }
    }

    pub(super) fn settle(&mut self, call: &str, shown: &str) {
        if let Some(read) = self.pending.remove(call) {
            if read.delivered == Some(super::Version::of(shown.as_bytes())) {
                self.record(read.key, read.fingerprint, read.used);
            }
        }
    }

    /// Invalidate all tracked ranges for `canonical_path` after a write or patch.
    pub(crate) fn invalidate_path(&mut self, canonical_path: &Path, now: u64) {
        self.pending
            .retain(|_, read| read.key.path != canonical_path);
        for (key, entry) in &mut self.entries {
            if key.path == canonical_path {
                entry.fingerprint = None;
                entry.repeat_count = 0;
                entry.used = now;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn contains(&self, key: &ReadLoopKey) -> bool {
        self.entries.contains_key(key)
    }
}

/// Evaluate the version-aware read-loop guard for a served `read_file` region.
///
/// Repeated identical reads of an unchanged region warn on the 3rd read and
/// block on the 4th. Any content or disk metadata change resets the counter.
pub(crate) async fn check_read_loop(
    params: &Value,
    canonical_or_raw: &Path,
    is_local: bool,
    range: ReadRange,
    served_content: &str,
) -> ReadLoopVerdict {
    let disk_meta = if is_local {
        disk_metadata_stamp(canonical_or_raw).await
    } else {
        None
    };
    let fingerprint = ReadContentFingerprint::compute(served_content, disk_meta);
    let key = ReadLoopKey {
        path: canonical_or_raw.to_path_buf(),
        range,
    };
    let mut state = super::state();
    let (entry, now) = state.session_mut(super::session(params));
    match super::call(params) {
        Some(call) => entry.read_loop.preview(call, key, fingerprint, now),
        None => entry.read_loop.record(key, fingerprint, now),
    }
}

/// Reset tracked read-loop entries for `file` within `session` after a write or patch.
pub(crate) fn invalidate_in_state(state: &mut super::State, session: &str, file: &Path) {
    let now = state.tick();
    if let Some(entry) = state.sessions.get_mut(session) {
        entry.used = now;
        entry.read_loop.invalidate_path(file, now);
    }
}

/// Collect local `(size, mtime)` asynchronously without blocking Tokio workers.
pub(crate) async fn disk_metadata_stamp(path: &Path) -> Option<DiskMetadataStamp> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    let mtime_nanos = meta.modified().ok().map(system_time_to_nanos);
    Some(DiskMetadataStamp {
        size: meta.len(),
        mtime_nanos,
    })
}

pub(crate) fn system_time_to_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => dur.as_nanos() as i128,
        Err(err) => -(err.duration().as_nanos() as i128),
    }
}

fn verdict_for(count: u32, version: u64) -> ReadLoopVerdict {
    if count >= READ_LOOP_BLOCK_THRESHOLD {
        return ReadLoopVerdict::Block {
            count,
            version,
            notice: format!(
                "BLOCKED: You have already read this exact unchanged file region {count} times. \
                 No content is returned for this repeated request. \
                 STOP re-reading and proceed with your task."
            ),
        };
    }
    if count >= READ_LOOP_WARN_THRESHOLD {
        return ReadLoopVerdict::Warn {
            count,
            version,
            warning: format!(
                "Warning: You have read this exact unchanged file region {count} times. \
                 Use the content returned by this read. \
                 If you are stuck in a loop, stop reading and proceed with writing or responding."
            ),
        };
    }
    ReadLoopVerdict::Allow { count, version }
}
