//! Data types, retention configuration and deterministic hashing for non-Git
//! content-addressed file snapshots.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::git_checkpoint::diff::{CheckpointDiffEntry, DiffStatus};
use crate::git_checkpoint::limits::CheckpointLimits;

/// Current on-disk JSON manifest schema version.
pub const FILE_SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Logical ref prefix distinguishing non-Git file snapshots from Git refs.
pub const FILE_SNAPSHOT_REF_PREFIX: &str = "file-snapshot";

/// Controls whether a capture scans the full workspace or only explicit paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotScope {
    /// Scans all regular files in the workspace (excluding `.git` and configured
    /// excluded directories) and merges any explicit paths.
    Workspace,
    /// Captures only the caller-supplied explicit paths, recording missing paths
    /// as [`FileSnapshotState::Absent`].
    ExplicitPaths,
}

/// Existence and content state of a single path within a snapshot manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FileSnapshotState {
    Present {
        sha256: String,
        byte_len: u64,
        executable: bool,
    },
    Absent,
}

/// Single workspace path entry stored in a [`FileSnapshotRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSnapshotEntry {
    pub path: String,
    #[serde(flatten)]
    pub state: FileSnapshotState,
}

/// Durable JSON manifest describing a single content-addressed workspace snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileSnapshotRecord {
    pub schema_version: u32,
    pub workspace_root: PathBuf,
    pub session_id: String,
    pub snapshot_id: String,
    pub sequence: u64,
    pub created_at_ms: u64,
    pub complete_workspace: bool,
    pub excluded_dirs: Vec<PathBuf>,
    pub tree_digest: String,
    pub entries: Vec<FileSnapshotEntry>,
    pub total_bytes: u64,
    pub complete: bool,
}

impl FileSnapshotRecord {
    /// Returns the logical checkpoint reference string for this snapshot.
    #[must_use]
    pub fn ref_name(&self) -> String {
        format!(
            "{FILE_SNAPSHOT_REF_PREFIX}/{}/{}",
            self.session_id, self.snapshot_id
        )
    }

    /// Indexes manifest entries by relative path for fast lookups.
    #[must_use]
    pub fn entry_map(&self) -> BTreeMap<&str, &FileSnapshotState> {
        let mut map = BTreeMap::new();
        for entry in &self.entries {
            map.insert(entry.path.as_str(), &entry.state);
        }
        map
    }
}

/// Bounded retention settings applied per session during capture and pruning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSnapshotRetention {
    /// Maximum snapshots retained per session (`0` disables count eviction).
    pub max_snapshots: usize,
    /// Maximum unique blob bytes retained across a session's snapshots (`0`
    /// disables byte-budget eviction).
    pub max_retained_bytes: u64,
}

impl FileSnapshotRetention {
    /// Derives default snapshot retention caps from [`CheckpointLimits`].
    #[must_use]
    pub fn from_limits(limits: &CheckpointLimits) -> Self {
        let max_snapshots = limits.max_retained_turns;
        let max_retained_bytes = limits.max_total_bytes.saturating_mul(max_snapshots as u64);
        Self {
            max_snapshots,
            max_retained_bytes,
        }
    }
}

/// Deterministic preview and confirmation token required before restoring a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestorePlan {
    pub session_id: String,
    pub target_snapshot_id: String,
    pub target_tree_digest: String,
    pub changes: Vec<CheckpointDiffEntry>,
    pub total_restore_bytes: u64,
    pub confirmation_fingerprint: String,
}

/// Result returned after applying a confirmed snapshot restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreOutcome {
    pub target_snapshot_id: String,
    pub undo_snapshot_id: String,
    pub confirmation_fingerprint: String,
    pub restored_paths: Vec<String>,
    pub deleted_paths: Vec<String>,
}

/// Summary returned after evicting old snapshots and collecting unreferenced blobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneOutcome {
    pub evicted_snapshot_ids: Vec<String>,
    pub removed_blobs: usize,
    pub reclaimed_bytes: u64,
}

/// Detail tuple for hashing a planned restore change into a confirmation fingerprint.
pub(super) struct PlannedChangeDigest<'a> {
    pub(super) path: &'a str,
    pub(super) status: DiffStatus,
    pub(super) current: &'a FileSnapshotState,
    pub(super) target: &'a FileSnapshotState,
}

/// Compares two file states for restore/diff equivalence.
#[must_use]
pub(super) fn states_match(left: &FileSnapshotState, right: &FileSnapshotState) -> bool {
    match (left, right) {
        (
            FileSnapshotState::Present {
                sha256: l_sha,
                byte_len: l_len,
                executable: l_exec,
            },
            FileSnapshotState::Present {
                sha256: r_sha,
                byte_len: r_len,
                executable: r_exec,
            },
        ) => {
            let mode_ok = cfg!(not(unix)) || l_exec == r_exec;
            mode_ok && l_len == r_len && l_sha == r_sha
        }
        (FileSnapshotState::Absent, FileSnapshotState::Absent) => true,
        _ => false,
    }
}

fn update_state_hash(hasher: &mut Sha256, state: &FileSnapshotState) {
    match state {
        FileSnapshotState::Present {
            sha256,
            byte_len,
            executable,
        } => {
            hasher.update(b"present:");
            hasher.update(sha256.as_bytes());
            hasher.update(b":");
            hasher.update(byte_len.to_string().as_bytes());
            hasher.update(if *executable { b":1\0" } else { b":0\0" });
        }
        FileSnapshotState::Absent => {
            hasher.update(b"absent\0");
        }
    }
}

/// Computes a deterministic SHA-256 digest over sorted snapshot entries.
#[must_use]
pub(super) fn compute_tree_digest(
    entries: &[FileSnapshotEntry],
    complete_workspace: bool,
    excluded_dirs: &[PathBuf],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"reformed-file-snapshot-tree-v1\0");
    hasher.update([u8::from(complete_workspace)]);
    for dir in excluded_dirs {
        hasher.update(dir.as_os_str().as_encoded_bytes());
        hasher.update(b"\0");
    }
    hasher.update(b"\0");
    for entry in entries {
        hasher.update(entry.path.as_bytes());
        hasher.update(b"\0");
        update_state_hash(&mut hasher, &entry.state);
    }
    hex::encode(hasher.finalize())
}

fn diff_status_tag(status: DiffStatus) -> &'static [u8] {
    match status {
        DiffStatus::Added => b"added\0",
        DiffStatus::Modified => b"modified\0",
        DiffStatus::Deleted => b"deleted\0",
    }
}

#[test]
fn restore_status_tags_are_distinct_and_nul_terminated() {
    assert_eq!(diff_status_tag(DiffStatus::Added), b"added\0");
    assert_eq!(diff_status_tag(DiffStatus::Modified), b"modified\0");
    assert_eq!(diff_status_tag(DiffStatus::Deleted), b"deleted\0");
}

/// Computes the deterministic SHA-256 confirmation fingerprint for a restore plan.
#[must_use]
pub(super) fn compute_confirmation_fingerprint(
    session_id: &str,
    target_snapshot_id: &str,
    target_tree_digest: &str,
    changes: &[PlannedChangeDigest<'_>],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"reformed-file-snapshot-restore-v1\0");
    hasher.update(session_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_snapshot_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(target_tree_digest.as_bytes());
    hasher.update(b"\0");
    for change in changes {
        hasher.update(change.path.as_bytes());
        hasher.update(b"\0");
        hasher.update(diff_status_tag(change.status));
        update_state_hash(&mut hasher, change.current);
        update_state_hash(&mut hasher, change.target);
    }
    hex::encode(hasher.finalize())
}

/// Performs constant-time equality comparison for confirmation fingerprint digests.
#[must_use]
pub(super) fn fingerprints_equal(expected: &str, provided: &str) -> bool {
    let a = expected.as_bytes();
    let b = provided.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
