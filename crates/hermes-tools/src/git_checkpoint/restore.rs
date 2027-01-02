// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Bounded workspace restoration from a captured checkpoint (`T3C-1`).
//!
//! Preflights repository provenance, commit/ref integrity, submodule boundaries,
//! entry modes, blob budgets and workspace divergence before mutating a single
//! file, then restores files directly from `record.tree_oid` via `git cat-file`
//! without running `git reset`, `git checkout`, or `git restore`, leaving the
//! user's `HEAD` and real staging index completely untouched.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::capture::CheckpointRecord;
use super::fs_ops::{
    apply_file_mode, cleanup_staged_temp, ensure_parent_dirs_nofollow_with_excluded,
    hash_reader_blob_oid, open_regular_nofollow, reject_submodules, reject_symbolic_ref,
    require_regular_if_exists, sha256_bytes, sync_dir_durable, verify_tree_oid,
    workspace_mode_matches, write_staged_atomic, BlobHashAlg,
};
use super::limits::{
    check_deadline, empty_hooks_dir, hardened_git_cmd, resolve_worktree_info, run_git_bounded,
    run_git_checked, validate_hex_oid, validate_identifier, validate_rel_path_with_excluded,
    CheckpointError, CheckpointLimits, ExcludedDirs, CHECKPOINT_REF_PREFIX, MAX_META_STDOUT_BYTES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeBlobMeta {
    mode: String,
    blob_oid: String,
    size: u64,
}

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

    // Confirm `commit_oid` is strictly a commit object, not a bare tree or tag.
    let mut ty_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    ty_cmd.args(["cat-file", "-t", commit_oid]);
    let ty_out = run_git_bounded(ty_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if !ty_out.status.success() || String::from_utf8_lossy(&ty_out.stdout).trim() != "commit" {
        return Err(CheckpointError::ProvenanceMismatch(
            "record commit_oid is not a valid commit object".into(),
        ));
    }

    // Confirm the hidden checkpoint ref is non-symbolic and still resolves to `commit_oid`.
    reject_symbolic_ref(top, hooks_dir, &record.ref_name, deadline)?;
    let mut ref_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    ref_cmd.args([
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{}^{{commit}}", record.ref_name),
    ]);
    let ref_out = run_git_bounded(ref_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    if !ref_out.status.success() || String::from_utf8_lossy(&ref_out.stdout).trim() != commit_oid {
        return Err(CheckpointError::ProvenanceMismatch(
            "checkpoint ref does not resolve to record commit_oid".into(),
        ));
    }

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

struct RestoreCtx<'a> {
    top: &'a Path,
    hooks_dir: &'a Path,
    excluded: &'a ExcludedDirs,
    limits: &'a CheckpointLimits,
    deadline: Instant,
}

impl RestoreCtx<'_> {
    fn tree_blob_meta(
        &self,
        tree_oid: &str,
        rel: &str,
    ) -> Result<Option<TreeBlobMeta>, CheckpointError> {
        let mut ls = hardened_git_cmd(self.top, self.hooks_dir, None)?;
        ls.args(["ls-tree", "-l", "-z", tree_oid, "--", rel]);
        let raw = run_git_checked(ls, None, self.deadline, MAX_META_STDOUT_BYTES)?;
        let Some(entry) = raw.split(|&b| b == 0).find(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let (mode, blob_oid) = parse_ls_tree_entry(entry, rel)?;
        let size = parse_ls_tree_blob_size(entry)?;
        if size > self.limits.max_file_bytes {
            return Err(CheckpointError::FileTooLarge {
                path: rel.to_owned(),
                bytes: size,
                limit: self.limits.max_file_bytes,
            });
        }
        Ok(Some(TreeBlobMeta {
            mode,
            blob_oid,
            size,
        }))
    }

    fn tree_blob(&self, tree_oid: &str, rel: &str) -> Result<Option<TreeBlob>, CheckpointError> {
        let Some(meta) = self.tree_blob_meta(tree_oid, rel)? else {
            return Ok(None);
        };
        let mut cmd = hardened_git_cmd(self.top, self.hooks_dir, None)?;
        cmd.args(["cat-file", "blob", &meta.blob_oid]);
        let bytes = run_git_checked(cmd, None, self.deadline, self.limits.max_file_bytes)?;
        Ok(Some(TreeBlob {
            mode: meta.mode,
            bytes,
        }))
    }

    fn check_divergence(
        &self,
        paths: &[String],
        expected_tree: &str,
    ) -> Result<(), CheckpointError> {
        for rel in paths {
            check_deadline(self.deadline)?;
            let expected = self.tree_blob_meta(expected_tree, rel)?;
            let opened = open_regular_nofollow(&self.top.join(rel), rel)?;
            match (expected, opened) {
                (Some(exp), Some(mut file)) => {
                    let meta = file.metadata()?;
                    if !workspace_mode_matches(&meta, &exp.mode) || meta.len() != exp.size {
                        return Err(CheckpointError::WorkspaceDiverged);
                    }
                    let alg = BlobHashAlg::from_oid(&exp.blob_oid)?;
                    if hash_reader_blob_oid(&mut file, exp.size, alg, self.deadline)?.as_deref()
                        != Some(exp.blob_oid.as_str())
                    {
                        return Err(CheckpointError::WorkspaceDiverged);
                    }
                }
                (None, None) => {}
                _ => return Err(CheckpointError::WorkspaceDiverged),
            }
        }
        Ok(())
    }

    fn check_max_files(&self, count: usize, kind: &str) -> Result<(), CheckpointError> {
        if count > self.limits.max_files {
            return Err(CheckpointError::BudgetExceeded {
                detail: format!("{count} {kind} exceeds max_files {}", self.limits.max_files),
            });
        }
        Ok(())
    }

    fn check_total_bytes(&self, total: u64, kind: &str) -> Result<(), CheckpointError> {
        if total > self.limits.max_total_bytes {
            return Err(CheckpointError::BudgetExceeded {
                detail: format!(
                    "{total} {kind} exceeds max_total_bytes {}",
                    self.limits.max_total_bytes
                ),
            });
        }
        Ok(())
    }

    fn write_blob_to_disk(
        &self,
        abs: &Path,
        rel: &str,
        b: &TreeBlob,
    ) -> Result<(), CheckpointError> {
        let parent = ensure_parent_dirs_nofollow_with_excluded(self.top, rel, self.excluded)?;
        let _ = require_regular_if_exists(abs, rel)?;
        write_staged_atomic(&parent, abs, rel, &b.bytes, |tmp| {
            apply_file_mode(tmp, abs, &b.mode)
        })
    }

    fn validate_restore_paths(
        &self,
        record: &CheckpointRecord,
        restore_paths: Option<&[PathBuf]>,
    ) -> Result<Vec<String>, CheckpointError> {
        let raw_paths: Vec<PathBuf> = match restore_paths {
            Some(custom) => custom.to_vec(),
            None => record.captured_paths.iter().map(PathBuf::from).collect(),
        };
        self.check_max_files(raw_paths.len(), "restore paths")?;
        let mut safe_paths = Vec::with_capacity(raw_paths.len());
        for p in &raw_paths {
            safe_paths.push(validate_rel_path_with_excluded(self.top, p, self.excluded)?);
        }
        Ok(safe_paths)
    }

    fn preflight_restore_plan(
        &self,
        verified_tree: &str,
        safe_paths: &[String],
    ) -> Result<Vec<(String, Option<TreeBlob>)>, CheckpointError> {
        let mut plan = Vec::with_capacity(safe_paths.len());
        let mut total_bytes: u64 = 0;
        for rel in safe_paths {
            check_deadline(self.deadline)?;
            let _ = require_regular_if_exists(&self.top.join(rel), rel)?;
            let blob = self.tree_blob(verified_tree, rel)?;
            if let Some(ref b) = blob {
                total_bytes = total_bytes.saturating_add(b.bytes.len() as u64);
                self.check_total_bytes(total_bytes, "restore bytes")?;
            }
            plan.push((rel.clone(), blob));
        }
        Ok(plan)
    }

    fn apply_restore_plan(
        &self,
        plan: Vec<(String, Option<TreeBlob>)>,
    ) -> Result<Vec<String>, CheckpointError> {
        let mut restored = Vec::with_capacity(plan.len());
        for (rel, blob) in plan {
            check_deadline(self.deadline)?;
            validate_rel_path_with_excluded(self.top, Path::new(&rel), self.excluded)?;
            let abs = self.top.join(&rel);
            match blob {
                Some(b) => self.write_blob_to_disk(&abs, &rel, &b)?,
                None => {
                    if let Some(parent) = abs.parent().filter(|p| p.exists()) {
                        cleanup_staged_temp(parent, &rel)?;
                    }
                    remove_regular_if_exists(&abs, &rel)?;
                }
            }
            restored.push(rel);
        }
        Ok(restored)
    }

    fn dedup_rollback_paths(&self, paths: &[PathBuf]) -> Result<Vec<String>, CheckpointError> {
        self.check_max_files(paths.len(), "rollback paths")?;
        let mut seen = BTreeSet::new();
        let mut safe_paths = Vec::with_capacity(paths.len());
        for raw in paths {
            let rel = validate_rel_path_with_excluded(self.top, raw, self.excluded)?;
            if seen.insert(rel.clone()) {
                safe_paths.push(rel);
            }
        }
        Ok(safe_paths)
    }

    fn evaluate_rollback_entry(
        &self,
        backup_tree: &str,
        target_tree: &str,
        rel: String,
    ) -> Result<Option<RollbackPlanItem>, CheckpointError> {
        let abs = self.top.join(&rel);
        if let Some(parent) = abs.parent().filter(|p| p.exists()) {
            cleanup_staged_temp(parent, &rel)?;
        }
        let current = read_workspace_fingerprint(&abs, &rel, self.limits.max_file_bytes)?;
        let b_backup = self.tree_blob(backup_tree, &rel)?;
        let b_target = self.tree_blob(target_tree, &rel)?;
        let backup_fp = b_backup.as_ref().map(|b| BlobFingerprint {
            mode: b.mode.clone(),
            sha256: sha256_bytes(&b.bytes),
        });
        let target_fp = b_target.map(|b| BlobFingerprint {
            mode: b.mode,
            sha256: sha256_bytes(&b.bytes),
        });
        let matches_backup =
            workspace_file_matches_fingerprint(backup_fp.as_ref(), current.as_ref());
        let matches_target =
            workspace_file_matches_fingerprint(target_fp.as_ref(), current.as_ref());
        if !matches_backup && !matches_target {
            return Err(CheckpointError::WorkspaceDiverged);
        }
        Ok((!matches_backup).then_some((rel, b_backup, target_fp)))
    }

    fn preflight_rollback_plan(
        &self,
        backup_tree: &str,
        target_tree: &str,
        safe_paths: Vec<String>,
    ) -> Result<Vec<RollbackPlanItem>, CheckpointError> {
        let mut plan = Vec::new();
        let mut total_bytes: u64 = 0;
        for rel in safe_paths {
            check_deadline(self.deadline)?;
            let Some(item) = self.evaluate_rollback_entry(backup_tree, target_tree, rel)? else {
                continue;
            };
            if let Some(ref b) = item.1 {
                total_bytes = total_bytes.saturating_add(b.bytes.len() as u64);
                self.check_total_bytes(total_bytes, "rollback bytes")?;
            }
            plan.push(item);
        }
        Ok(plan)
    }

    fn apply_rollback_plan(
        &self,
        plan: Vec<RollbackPlanItem>,
    ) -> Result<Vec<String>, CheckpointError> {
        let mut restored = Vec::with_capacity(plan.len());
        for (rel, b_backup, target_fp) in plan {
            check_deadline(self.deadline)?;
            validate_rel_path_with_excluded(self.top, Path::new(&rel), self.excluded)?;
            let abs = self.top.join(&rel);
            verify_target_before_write(&abs, &rel, target_fp.as_ref(), self.limits.max_file_bytes)?;
            match b_backup {
                Some(b) => self.write_blob_to_disk(&abs, &rel, &b)?,
                None => remove_regular_if_exists(&abs, &rel)?,
            }
            restored.push(rel);
        }
        Ok(restored)
    }
}

pub(crate) fn parse_ls_tree_blob_size(entry: &[u8]) -> Result<u64, CheckpointError> {
    let header = entry.split(|&b| b == b'\t').next().unwrap_or_default();
    std::str::from_utf8(header)
        .ok()
        .and_then(|text| text.split_whitespace().nth(3))
        .and_then(|raw| raw.parse::<u64>().ok())
        .ok_or_else(|| CheckpointError::GitFailed("invalid blob size".into()))
}

/// Restores the bounded target paths (`restore_paths`, or `record.captured_paths`
/// when `None`) from `record.tree_oid`.
///
/// Concurrency policy: assumes a single active writer to the workspace during
/// restoration. Preflights provenance, submodule boundaries, budgets, target
/// blobs, destination safety and optional divergence (`expected_current_tree_oid`)
/// using no-follow opens before mutating disk, then writes atomically via
/// same-directory temporary files and re-verifies destinations immediately
/// before rename or removal.
pub fn restore_checkpoint(
    worktree_root: &Path,
    record: &CheckpointRecord,
    expected_current_tree_oid: Option<&str>,
    restore_paths: Option<&[PathBuf]>,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let hooks_dir = empty_hooks_dir()?;
    let hd = hooks_dir.path();
    let info = match resolve_worktree_info(worktree_root, hd, deadline) {
        Err(CheckpointError::InvalidPath(reason)) => {
            return Err(CheckpointError::ProvenanceMismatch(reason));
        }
        other => other?,
    };
    let excluded = ExcludedDirs::from_worktree(&info);
    let ctx = RestoreCtx {
        top: &info.top,
        hooks_dir: hd,
        excluded: &excluded,
        limits,
        deadline,
    };
    let verified_tree = verify_provenance(&info.top, &info.common_dir, hd, record, deadline)?;
    let safe_paths = ctx.validate_restore_paths(record, restore_paths)?;
    let verified_expected = expected_current_tree_oid
        .map(|oid| verify_tree_oid(&info.top, hd, oid, deadline))
        .transpose()?;

    let mut check_trees: Vec<&str> = vec![verified_tree.as_str()];
    check_trees.extend(info.head_oid.as_deref());
    check_trees.extend(verified_expected.as_deref());
    reject_submodules(&info.top, hd, &check_trees, &safe_paths, deadline)?;
    if let Some(ref expected_oid) = verified_expected {
        ctx.check_divergence(&safe_paths, expected_oid)?;
    }

    let plan = ctx.preflight_restore_plan(&verified_tree, &safe_paths)?;
    ctx.apply_restore_plan(plan)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BlobFingerprint {
    mode: String,
    sha256: [u8; 32],
}

fn workspace_file_matches_fingerprint(
    expected: Option<&BlobFingerprint>,
    opened: Option<&(bool, [u8; 32])>,
) -> bool {
    match (expected, opened) {
        (Some(exp), Some((is_exec, digest))) => {
            let mode_ok = cfg!(not(unix)) || ((exp.mode == "100755") == *is_exec);
            mode_ok && *digest == exp.sha256
        }
        (None, None) => true,
        _ => false,
    }
}

fn read_workspace_fingerprint(
    abs: &Path,
    rel: &str,
    max_file_bytes: u64,
) -> Result<Option<(bool, [u8; 32])>, CheckpointError> {
    match open_regular_nofollow(abs, rel)? {
        Some(file) => {
            let meta = file.metadata()?;
            let is_exec = workspace_mode_matches(&meta, "100755");
            let mut buf = Vec::new();
            file.take(max_file_bytes.saturating_add(1))
                .read_to_end(&mut buf)?;
            Ok(Some((is_exec, sha256_bytes(&buf))))
        }
        None => Ok(None),
    }
}

pub(super) fn verify_target_before_write(
    abs: &Path,
    rel: &str,
    target_fp: Option<&BlobFingerprint>,
    max_file_bytes: u64,
) -> Result<(), CheckpointError> {
    let current = read_workspace_fingerprint(abs, rel, max_file_bytes)?;
    if !workspace_file_matches_fingerprint(target_fp, current.as_ref()) {
        return Err(CheckpointError::WorkspaceDiverged);
    }
    Ok(())
}

type RollbackPlanItem = (String, Option<TreeBlob>, Option<BlobFingerprint>);

/// Atomically rolls back an interrupted `Pending` revert to `backup` in a single unified
/// preflight-and-restore pass.
///
/// Preflights provenance and verifies every path in `paths` currently matches either `backup`
/// or `target`, failing closed with [`CheckpointError::WorkspaceDiverged`] if any path matches
/// neither. Only paths that differ from `backup` are rewritten, and each path is re-verified
/// immediately before replacement under the single-writer concurrency policy.
pub fn rollback_pending_checkpoint(
    worktree_root: &Path,
    backup: &CheckpointRecord,
    target: &CheckpointRecord,
    paths: &[PathBuf],
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let hooks_dir = empty_hooks_dir()?;
    let hd = hooks_dir.path();
    let info = resolve_worktree_info(worktree_root, hd, deadline)?;
    let excluded = ExcludedDirs::from_worktree(&info);
    let ctx = RestoreCtx {
        top: &info.top,
        hooks_dir: hd,
        excluded: &excluded,
        limits,
        deadline,
    };
    let backup_tree = verify_provenance(&info.top, &info.common_dir, hd, backup, deadline)?;
    let target_tree = verify_provenance(&info.top, &info.common_dir, hd, target, deadline)?;
    let safe_paths = ctx.dedup_rollback_paths(paths)?;

    let mut check_trees: Vec<&str> = vec![backup_tree.as_str(), target_tree.as_str()];
    check_trees.extend(info.head_oid.as_deref());
    reject_submodules(&info.top, hd, &check_trees, &safe_paths, deadline)?;

    let plan = ctx.preflight_rollback_plan(&backup_tree, &target_tree, safe_paths)?;
    ctx.apply_rollback_plan(plan)
}

pub(super) fn remove_regular_if_exists(abs: &Path, rel: &str) -> Result<(), CheckpointError> {
    if require_regular_if_exists(abs, rel)? {
        std::fs::remove_file(abs)?;
        abs.parent().map_or(Ok(()), sync_dir_durable)?;
    }
    Ok(())
}
