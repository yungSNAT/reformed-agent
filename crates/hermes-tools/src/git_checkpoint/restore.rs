//! Bounded workspace restoration from a captured checkpoint (`T3C-1`).
//!
//! Preflights repository provenance, tree integrity, entry modes, blob budgets
//! and workspace divergence before mutating a single file, then restores files
//! directly from `record.tree_oid` via `git cat-file` without running `git reset`,
//! `git checkout`, or `git restore`, leaving the user's `HEAD` and real staging
//! index completely untouched.

use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use tempfile::NamedTempFile;

use super::capture::CheckpointRecord;
use super::limits::{
    empty_hooks_dir, hardened_git_cmd, resolve_worktree_info, run_git_checked, validate_hex_oid,
    validate_identifier, validate_rel_path, verify_tree_oid, CheckpointError, CheckpointLimits,
    CHECKPOINT_REF_PREFIX, MAX_META_STDOUT_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeBlob {
    mode: String,
    bytes: Vec<u8>,
}

fn canonical_eq(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn verify_provenance(
    top: &Path,
    common: &Path,
    hooks_dir: &Path,
    record: &CheckpointRecord,
    deadline: Instant,
) -> Result<String, CheckpointError> {
    if !record.complete {
        return Err(CheckpointError::ProvenanceMismatch(
            "checkpoint record is incomplete".into(),
        ));
    }
    let session = validate_identifier(&record.session_id)?;
    let turn = validate_identifier(&record.turn_id)?;
    let expected_ref = format!("{CHECKPOINT_REF_PREFIX}/{session}/{turn}");
    if record.ref_name != expected_ref {
        return Err(CheckpointError::ProvenanceMismatch(
            "ref_name does not match session_id/turn_id".into(),
        ));
    }
    if !canonical_eq(&record.repo_common_dir, common) || !canonical_eq(&record.worktree_root, top) {
        return Err(CheckpointError::ProvenanceMismatch(
            "record belongs to a different repository or worktree".into(),
        ));
    }
    let commit_oid = validate_hex_oid(&record.commit_oid)?;
    let tree_oid = validate_hex_oid(&record.tree_oid)?;
    let resolved_tree = verify_tree_oid(top, hooks_dir, commit_oid, deadline)?;
    if resolved_tree != tree_oid {
        return Err(CheckpointError::ProvenanceMismatch(
            "commit_oid tree does not match record tree_oid".into(),
        ));
    }
    Ok(resolved_tree)
}

pub(crate) fn parse_ls_tree_entry(
    entry: &[u8],
    rel: &str,
) -> Result<(String, String), CheckpointError> {
    let tab = entry
        .iter()
        .position(|&b| b == b'\t')
        .ok_or_else(|| CheckpointError::GitFailed("malformed ls-tree output".into()))?;
    let header = std::str::from_utf8(&entry[..tab])
        .map_err(|_| CheckpointError::GitFailed("non-UTF-8 ls-tree header".into()))?;
    let mut parts = header.split_whitespace();
    let mode = parts
        .next()
        .ok_or_else(|| CheckpointError::GitFailed("missing mode in ls-tree".into()))?;
    let kind = parts
        .next()
        .ok_or_else(|| CheckpointError::GitFailed("missing kind in ls-tree".into()))?;
    let oid = parts
        .next()
        .ok_or_else(|| CheckpointError::GitFailed("missing oid in ls-tree".into()))?;
    if mode == "160000" {
        return Err(CheckpointError::SubmoduleUnsupported(rel.to_owned()));
    }
    if kind != "blob" || !matches!(mode, "100644" | "100755") {
        return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
    }
    let blob_oid = validate_hex_oid(oid)?;
    Ok((mode.to_owned(), blob_oid.to_owned()))
}

fn tree_entry_for_path(
    top: &Path,
    hooks_dir: &Path,
    tree_oid: &str,
    rel: &str,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<Option<TreeBlob>, CheckpointError> {
    let mut ls = hardened_git_cmd(top, hooks_dir, None)?;
    ls.args(["ls-tree", "-z", tree_oid, "--", rel]);
    let raw = run_git_checked(ls, None, deadline, MAX_META_STDOUT_BYTES)?;
    let Some(entry) = raw.split(|&b| b == 0).find(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let (mode, blob_oid) = parse_ls_tree_entry(entry, rel)?;

    let mut sz = hardened_git_cmd(top, hooks_dir, None)?;
    sz.args(["cat-file", "-s", &blob_oid]);
    let sz_raw = run_git_checked(sz, None, deadline, MAX_META_STDOUT_BYTES)?;
    let size: u64 = String::from_utf8_lossy(&sz_raw)
        .trim()
        .parse()
        .map_err(|_| CheckpointError::GitFailed("invalid blob size".into()))?;
    if size > limits.max_file_bytes {
        return Err(CheckpointError::FileTooLarge {
            path: rel.to_owned(),
            bytes: size,
            limit: limits.max_file_bytes,
        });
    }
    let mut read_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    read_cmd.args(["cat-file", "blob", &blob_oid]);
    let bytes = run_git_checked(read_cmd, None, deadline, limits.max_file_bytes)?;
    Ok(Some(TreeBlob { mode, bytes }))
}

#[cfg(unix)]
fn workspace_mode_matches(meta: &std::fs::Metadata, expected_mode: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let is_exec = meta.permissions().mode() & 0o111 != 0;
    (expected_mode == "100755") == is_exec
}

#[cfg(not(unix))]
fn workspace_mode_matches(_meta: &std::fs::Metadata, _expected_mode: &str) -> bool {
    true
}

#[cfg(unix)]
fn apply_file_mode(path: &Path, mode: &str) -> Result<(), CheckpointError> {
    use std::os::unix::fs::PermissionsExt;
    let perm = if mode == "100755" { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(perm))?;
    Ok(())
}

#[cfg(not(unix))]
fn apply_file_mode(_path: &Path, _mode: &str) -> Result<(), CheckpointError> {
    Ok(())
}

fn require_regular_if_exists(abs: &Path, rel: &str) -> Result<bool, CheckpointError> {
    if let Ok(meta) = std::fs::symlink_metadata(abs) {
        if !meta.file_type().is_file() {
            return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
        }
        return Ok(true);
    }
    Ok(false)
}

fn check_divergence(
    top: &Path,
    hooks_dir: &Path,
    paths: &[String],
    expected_tree_oid: &str,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<(), CheckpointError> {
    let verified_expected = verify_tree_oid(top, hooks_dir, expected_tree_oid, deadline)?;
    for rel in paths {
        let expected =
            tree_entry_for_path(top, hooks_dir, &verified_expected, rel, limits, deadline)?;
        let abs = top.join(rel);
        match (expected, std::fs::symlink_metadata(&abs)) {
            (Some(exp), Ok(meta)) => {
                if !meta.file_type().is_file() {
                    return Err(CheckpointError::SymlinkOrSpecialFile(rel.clone()));
                }
                if !workspace_mode_matches(&meta, &exp.mode) {
                    return Err(CheckpointError::WorkspaceDiverged);
                }
                let mut buf = Vec::new();
                std::fs::File::open(&abs)?
                    .take(limits.max_file_bytes.saturating_add(1))
                    .read_to_end(&mut buf)?;
                if buf != exp.bytes {
                    return Err(CheckpointError::WorkspaceDiverged);
                }
            }
            (None, Err(e)) if e.kind() == ErrorKind::NotFound => {}
            _ => return Err(CheckpointError::WorkspaceDiverged),
        }
    }
    Ok(())
}

/// Restores the bounded target paths (`restore_paths`, or `record.captured_paths`
/// when `None`) from `record.tree_oid`.
///
/// Preflights provenance, budgets, target blobs, destination safety and optional
/// divergence before writing or deleting any file on disk.
pub fn restore_checkpoint(
    worktree_root: &Path,
    record: &CheckpointRecord,
    expected_current_tree_oid: Option<&str>,
    restore_paths: Option<&[PathBuf]>,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let hooks_dir = empty_hooks_dir()?;
    let (top, common, _) = resolve_worktree_info(worktree_root, hooks_dir.path(), deadline)?;
    let verified_tree = verify_provenance(&top, &common, hooks_dir.path(), record, deadline)?;

    let raw_paths: Vec<PathBuf> = match restore_paths {
        Some(custom) => custom.to_vec(),
        None => record.captured_paths.iter().map(PathBuf::from).collect(),
    };
    if raw_paths.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} restore paths exceeds max_files {}",
                raw_paths.len(),
                limits.max_files
            ),
        });
    }
    let mut safe_paths = Vec::with_capacity(raw_paths.len());
    for p in &raw_paths {
        safe_paths.push(validate_rel_path(&top, p)?);
    }

    if let Some(expected_oid) = expected_current_tree_oid {
        check_divergence(
            &top,
            hooks_dir.path(),
            &safe_paths,
            expected_oid,
            limits,
            deadline,
        )?;
    }

    // Preflight: fetch and budget-check ALL target blobs and destinations before mutating disk.
    let mut plan: Vec<(String, Option<TreeBlob>)> = Vec::with_capacity(safe_paths.len());
    let mut total_bytes: u64 = 0;
    for rel in &safe_paths {
        let abs = top.join(rel);
        let _ = require_regular_if_exists(&abs, rel)?;
        let blob = tree_entry_for_path(
            &top,
            hooks_dir.path(),
            &verified_tree,
            rel,
            limits,
            deadline,
        )?;
        if let Some(ref b) = blob {
            total_bytes = total_bytes.saturating_add(b.bytes.len() as u64);
            if total_bytes > limits.max_total_bytes {
                return Err(CheckpointError::BudgetExceeded {
                    detail: format!(
                        "{total_bytes} restore bytes exceeds max_total_bytes {}",
                        limits.max_total_bytes
                    ),
                });
            }
        }
        plan.push((rel.clone(), blob));
    }

    let mut restored = Vec::with_capacity(plan.len());
    for (rel, blob) in plan {
        validate_rel_path(&top, Path::new(&rel))?;
        let abs = top.join(&rel);
        match blob {
            Some(b) => {
                let parent = abs.parent().unwrap_or(&top);
                std::fs::create_dir_all(parent)?;
                let tmp = NamedTempFile::new_in(parent)?;
                std::fs::write(tmp.path(), &b.bytes)?;
                apply_file_mode(tmp.path(), &b.mode)?;
                tmp.persist(&abs)
                    .map_err(|e| CheckpointError::Io(e.error))?;
                restored.push(rel);
            }
            None => {
                if require_regular_if_exists(&abs, &rel)? {
                    std::fs::remove_file(&abs)?;
                }
                restored.push(rel);
            }
        }
    }
    Ok(restored)
}
