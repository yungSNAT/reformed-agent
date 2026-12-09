//! Bounded workspace checkpoint capture using isolated temporary indexes (`T3C-1`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use super::limits::{
    hardened_git_cmd, resolve_worktree_info, run_git, run_git_checked, validate_identifier,
    validate_rel_path, CheckpointError, CheckpointLimits, CHECKPOINT_REF_PREFIX,
};

/// Durable metadata describing a single captured workspace checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRecord {
    pub repo_common_dir: PathBuf,
    pub worktree_root: PathBuf,
    pub session_id: String,
    pub turn_id: String,
    pub ref_name: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub head_oid: Option<String>,
    pub captured_paths: Vec<String>,
    pub total_bytes: u64,
    pub complete: bool,
}

fn collect_tracked_dirty_paths(
    top: &Path,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let mut cmd = hardened_git_cmd(top, None)?;
    cmd.args(["status", "--porcelain=v1", "-z", "-uno"]);
    let raw = run_git_checked(cmd, limits.command_timeout)?;
    let mut paths = Vec::new();
    let mut iter = raw.split(|&b| b == 0).filter(|s| s.len() >= 4);
    while let Some(entry) = iter.next() {
        let x = entry[0];
        let y = entry[1];
        let path_bytes = &entry[3..];
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        paths.push(path);
        // Rename/copy porcelain entries emit an extra NUL-terminated source path.
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            if let Some(orig) = iter.next() {
                paths.push(String::from_utf8_lossy(orig).into_owned());
            }
        }
    }
    Ok(paths)
}

fn reject_submodules(
    top: &Path,
    paths: &[String],
    limits: &CheckpointLimits,
) -> Result<(), CheckpointError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut cmd = hardened_git_cmd(top, None)?;
    cmd.args(["ls-files", "--stage", "-z", "--"]);
    cmd.args(paths);
    let raw = run_git_checked(cmd, limits.command_timeout)?;
    for entry in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        if entry.starts_with(b"160000 ") {
            let detail = String::from_utf8_lossy(entry).into_owned();
            return Err(CheckpointError::SubmoduleUnsupported(detail));
        }
    }
    Ok(())
}

/// Captures a bounded workspace snapshot into an isolated temporary index and
/// records a hidden ref under `refs/reformed-checkpoints/<session_id>/<turn_id>`.
///
/// Never modifies the user's `HEAD`, real staging index, or stash, and never
/// automatically captures arbitrary untracked or ignored files.
pub fn capture_checkpoint(
    worktree_root: &Path,
    session_id: &str,
    turn_id: &str,
    explicit_paths: &[PathBuf],
    limits: &CheckpointLimits,
) -> Result<CheckpointRecord, CheckpointError> {
    let session = validate_identifier(session_id)?;
    let turn = validate_identifier(turn_id)?;
    let (top, common, head_oid) = resolve_worktree_info(worktree_root, limits.command_timeout)?;

    let mut candidate_set: BTreeSet<String> = BTreeSet::new();
    for p in collect_tracked_dirty_paths(&top, limits)? {
        candidate_set.insert(validate_rel_path(&top, Path::new(&p))?);
    }
    for rel in explicit_paths {
        candidate_set.insert(validate_rel_path(&top, rel)?);
    }
    if candidate_set.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} files exceeds max_files {}",
                candidate_set.len(),
                limits.max_files
            ),
        });
    }

    let captured_paths: Vec<String> = candidate_set.into_iter().collect();
    reject_submodules(&top, &captured_paths, limits)?;

    let mut total_bytes: u64 = 0;
    let mut existing_paths: Vec<String> = Vec::new();
    let mut deleted_paths: Vec<String> = Vec::new();
    for rel in &captured_paths {
        let abs = top.join(rel);
        match std::fs::symlink_metadata(&abs) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    return Err(CheckpointError::SymlinkOrSpecialFile(rel.clone()));
                }
                let len = meta.len();
                if len > limits.max_file_bytes {
                    return Err(CheckpointError::FileTooLarge {
                        path: rel.clone(),
                        bytes: len,
                        limit: limits.max_file_bytes,
                    });
                }
                total_bytes = total_bytes.saturating_add(len);
                if total_bytes > limits.max_total_bytes {
                    return Err(CheckpointError::BudgetExceeded {
                        detail: format!(
                            "{total_bytes} bytes exceeds max_total_bytes {}",
                            limits.max_total_bytes
                        ),
                    });
                }
                existing_paths.push(rel.clone());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                deleted_paths.push(rel.clone());
            }
            Err(e) => return Err(CheckpointError::Io(e)),
        }
    }

    // Isolated temporary index file; removed automatically on drop.
    let temp_index = NamedTempFile::new()?;
    let idx_path = temp_index.path().to_path_buf();
    // Remove empty placeholder so Git creates a fresh valid index file.
    drop(temp_index);
    let _cleanup = TempIndexGuard(idx_path.clone());

    if let Some(ref head) = head_oid {
        let mut rt = hardened_git_cmd(&top, Some(&idx_path))?;
        rt.args(["read-tree", head]);
        run_git_checked(rt, limits.command_timeout)?;
    }
    if !existing_paths.is_empty() {
        let mut add = hardened_git_cmd(&top, Some(&idx_path))?;
        add.args(["update-index", "--add", "--"]);
        add.args(&existing_paths);
        run_git_checked(add, limits.command_timeout)?;
    }
    if !deleted_paths.is_empty() {
        let mut rm = hardened_git_cmd(&top, Some(&idx_path))?;
        rm.args(["update-index", "--force-remove", "--"]);
        rm.args(&deleted_paths);
        run_git_checked(rm, limits.command_timeout)?;
    }

    let mut wt = hardened_git_cmd(&top, Some(&idx_path))?;
    wt.arg("write-tree");
    let tree_oid = String::from_utf8_lossy(&run_git_checked(wt, limits.command_timeout)?)
        .trim()
        .to_owned();

    let mut ct = hardened_git_cmd(&top, None)?;
    ct.args(["commit-tree", &tree_oid]);
    if let Some(ref head) = head_oid {
        ct.args(["-p", head]);
    }
    ct.args(["-m", &format!("reformed-checkpoint {session}/{turn}")]);
    let commit_oid = String::from_utf8_lossy(&run_git_checked(ct, limits.command_timeout)?)
        .trim()
        .to_owned();

    let ref_name = format!("{CHECKPOINT_REF_PREFIX}/{session}/{turn}");
    let mut ur = hardened_git_cmd(&top, None)?;
    ur.args(["update-ref", &ref_name, &commit_oid]);
    run_git_checked(ur, limits.command_timeout)?;

    prune_session_refs(&top, session, limits)?;

    Ok(CheckpointRecord {
        repo_common_dir: common,
        worktree_root: top,
        session_id: session.to_owned(),
        turn_id: turn.to_owned(),
        ref_name,
        commit_oid,
        tree_oid,
        head_oid,
        captured_paths,
        total_bytes,
        complete: true,
    })
}

/// Lists hidden checkpoint refs retained for `session_id` in deterministic order.
pub fn list_session_checkpoints(
    worktree_root: &Path,
    session_id: &str,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let session = validate_identifier(session_id)?;
    let (top, _, _) = resolve_worktree_info(worktree_root, limits.command_timeout)?;
    let prefix = format!("{CHECKPOINT_REF_PREFIX}/{session}/");
    let mut cmd = hardened_git_cmd(&top, None)?;
    cmd.args([
        "for-each-ref",
        "--format=%(refname)",
        "--sort=refname",
        &prefix,
    ]);
    let raw = run_git_checked(cmd, limits.command_timeout)?;
    Ok(String::from_utf8_lossy(&raw)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

fn prune_session_refs(
    top: &Path,
    session: &str,
    limits: &CheckpointLimits,
) -> Result<(), CheckpointError> {
    if limits.max_retained_turns == 0 {
        return Ok(());
    }
    let refs = list_session_checkpoints(top, session, limits)?;
    if refs.len() <= limits.max_retained_turns {
        return Ok(());
    }
    let excess = refs.len() - limits.max_retained_turns;
    for old_ref in refs.into_iter().take(excess) {
        let mut del = hardened_git_cmd(top, None)?;
        del.args(["update-ref", "-d", &old_ref]);
        let _ = run_git(del, limits.command_timeout);
    }
    Ok(())
}

struct TempIndexGuard(PathBuf);

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
