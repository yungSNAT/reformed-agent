//! Read-only diff inspection between two checkpoint refs or trees (`T3C-1`).

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::limits::{
    hardened_git_cmd, resolve_worktree_info, run_git_checked, CheckpointError, CheckpointLimits,
};

/// Change classification between two checkpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffStatus {
    Added,
    Modified,
    Deleted,
}

/// Single changed path observed between two checkpoint refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointDiffEntry {
    pub path: String,
    pub status: DiffStatus,
}

/// Computes a deterministic, read-only diff between `from_ref` and `to_ref`
/// without invoking external diff helpers or modifying repository state.
pub fn diff_checkpoints(
    worktree_root: &Path,
    from_ref: &str,
    to_ref: &str,
    limits: &CheckpointLimits,
) -> Result<Vec<CheckpointDiffEntry>, CheckpointError> {
    let (top, _, _) = resolve_worktree_info(worktree_root, limits.command_timeout)?;
    let mut cmd = hardened_git_cmd(&top, None)?;
    cmd.args([
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--name-status",
        "--no-renames",
        "-z",
        from_ref,
        to_ref,
    ]);
    let raw = run_git_checked(cmd, limits.command_timeout)?;
    let mut parts = raw.split(|&b| b == 0).filter(|s| !s.is_empty());
    let mut entries = Vec::new();
    while let (Some(code_bytes), Some(path_bytes)) = (parts.next(), parts.next()) {
        let status = match code_bytes.first().copied() {
            Some(b'A') => DiffStatus::Added,
            Some(b'D') => DiffStatus::Deleted,
            _ => DiffStatus::Modified,
        };
        entries.push(CheckpointDiffEntry {
            path: String::from_utf8_lossy(path_bytes).into_owned(),
            status,
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(entries)
}
