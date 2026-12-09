//! Bounded workspace restoration from a captured checkpoint (`T3C-1`).
//!
//! Restores files directly from `record.tree_oid` via `git cat-file` without
//! running `git reset`, `git checkout`, or `git restore`, leaving the user's
//! `HEAD` and real staging index completely untouched.

use std::path::Path;

use tempfile::NamedTempFile;

use super::capture::CheckpointRecord;
use super::limits::{
    hardened_git_cmd, resolve_worktree_info, run_git, run_git_checked, validate_rel_path,
    CheckpointError, CheckpointLimits,
};

fn blob_for_path(
    top: &Path,
    tree_oid: &str,
    rel: &str,
    limits: &CheckpointLimits,
) -> Result<Option<Vec<u8>>, CheckpointError> {
    let spec = format!("{tree_oid}:{rel}");
    let mut cmd = hardened_git_cmd(top, None)?;
    cmd.args(["cat-file", "-e", &spec]);
    let probe = run_git(cmd, limits.command_timeout)?;
    if !probe.status.success() {
        return Ok(None);
    }
    let mut read_cmd = hardened_git_cmd(top, None)?;
    read_cmd.args(["cat-file", "blob", &spec]);
    let data = run_git_checked(read_cmd, limits.command_timeout)?;
    if data.len() as u64 > limits.max_file_bytes {
        return Err(CheckpointError::FileTooLarge {
            path: rel.to_owned(),
            bytes: data.len() as u64,
            limit: limits.max_file_bytes,
        });
    }
    Ok(Some(data))
}

fn check_divergence(
    top: &Path,
    paths: &[String],
    expected_tree_oid: &str,
    limits: &CheckpointLimits,
) -> Result<(), CheckpointError> {
    for rel in paths {
        let expected = blob_for_path(top, expected_tree_oid, rel, limits)?;
        let abs = top.join(rel);
        match (expected, std::fs::symlink_metadata(&abs)) {
            (Some(exp_bytes), Ok(meta)) => {
                if !meta.file_type().is_file() {
                    return Err(CheckpointError::SymlinkOrSpecialFile(rel.clone()));
                }
                let actual = std::fs::read(&abs)?;
                if actual != exp_bytes {
                    return Err(CheckpointError::WorkspaceDiverged);
                }
            }
            (None, Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(CheckpointError::WorkspaceDiverged),
        }
    }
    Ok(())
}

/// Restores the bounded `record.captured_paths` from `record.tree_oid`.
///
/// When `expected_current_tree_oid` is provided, verifies that every path in
/// `record.captured_paths` still matches the expected post-turn state and
/// refuses with [`CheckpointError::WorkspaceDiverged`] if concurrent edits
/// modified the workspace.
pub fn restore_checkpoint(
    worktree_root: &Path,
    record: &CheckpointRecord,
    expected_current_tree_oid: Option<&str>,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let (top, _, _) = resolve_worktree_info(worktree_root, limits.command_timeout)?;

    // Validate every path before mutating any file on disk.
    let mut safe_paths = Vec::with_capacity(record.captured_paths.len());
    for p in &record.captured_paths {
        safe_paths.push(validate_rel_path(&top, Path::new(p))?);
    }

    if let Some(expected_oid) = expected_current_tree_oid {
        check_divergence(&top, &safe_paths, expected_oid, limits)?;
    }

    let mut restored = Vec::with_capacity(safe_paths.len());
    for rel in &safe_paths {
        let abs = top.join(rel);
        match blob_for_path(&top, &record.tree_oid, rel, limits)? {
            Some(bytes) => {
                let parent = abs.parent().unwrap_or(&top);
                std::fs::create_dir_all(parent)?;
                let tmp = NamedTempFile::new_in(parent)?;
                std::fs::write(tmp.path(), &bytes)?;
                tmp.persist(&abs)
                    .map_err(|e| CheckpointError::Io(e.error))?;
                restored.push(rel.clone());
            }
            None => {
                if abs.exists() {
                    std::fs::remove_file(&abs)?;
                }
                restored.push(rel.clone());
            }
        }
    }
    Ok(restored)
}
