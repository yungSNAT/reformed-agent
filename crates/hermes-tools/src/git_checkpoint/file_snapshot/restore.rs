//! Restore planning with deterministic SHA-256 confirmation fingerprints and
//! atomic snapshot restoration with automatic pre-rollback undo capture.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::git_checkpoint::diff::{CheckpointDiffEntry, DiffStatus};
use crate::git_checkpoint::fs_ops::{
    apply_file_mode, cleanup_staged_temp, ensure_parent_dirs_nofollow, require_regular_if_exists,
    sha256_bytes, write_staged_atomic,
};
use crate::git_checkpoint::limits::{
    check_deadline, checked_worktree_path, CheckpointError, CheckpointLimits,
};
use crate::git_checkpoint::restore::remove_regular_if_exists;

use super::capture::{
    capture_snapshot_impl, classify_state_transition, next_sequence_for_session, StoreContext,
};
use super::store_io::{read_blob_verified, read_manifest_verified, read_workspace_entry};
use super::types::{
    compute_confirmation_fingerprint, fingerprints_equal, states_match, FileSnapshotRecord,
    FileSnapshotState, PlannedChangeDigest, RestoreOutcome, RestorePlan, SnapshotScope,
};
use super::walk::{build_excluded_dirs, collect_workspace_files, validate_snapshot_rel_path};

type RawChange = (String, DiffStatus, FileSnapshotState, FileSnapshotState);

struct PreparedRestore {
    preimages: BTreeMap<String, FileSnapshotState>,
    plan: RestorePlan,
    target_record: FileSnapshotRecord,
    scoped_paths: Vec<PathBuf>,
    writes: Vec<(String, Vec<u8>, bool)>,
    deletes: Vec<String>,
}

#[derive(Default)]
struct RestoreAccumulator {
    raw_changes: Vec<RawChange>,
    writes: Vec<(String, Vec<u8>, bool)>,
    deletes: Vec<String>,
    total_restore_bytes: u64,
}

fn collect_explicit_restore_paths(
    workspace: &Path,
    excluded_refs: &[&Path],
    custom: &[PathBuf],
    deadline: Instant,
) -> Result<BTreeSet<String>, CheckpointError> {
    let mut candidates = BTreeSet::new();
    for raw in custom {
        check_deadline(deadline)?;
        candidates.insert(validate_snapshot_rel_path(workspace, raw, excluded_refs)?);
    }
    Ok(candidates)
}

fn collect_default_restore_paths(
    workspace: &Path,
    excluded_dirs: &[PathBuf],
    excluded_refs: &[&Path],
    target: &FileSnapshotRecord,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<BTreeSet<String>, CheckpointError> {
    let mut candidates = BTreeSet::new();
    for entry in &target.entries {
        let safe = validate_snapshot_rel_path(workspace, Path::new(&entry.path), excluded_refs)?;
        candidates.insert(safe);
    }
    if target.complete_workspace {
        let live = collect_workspace_files(workspace, excluded_dirs, limits.max_files, deadline)?;
        candidates.extend(live);
    }
    Ok(candidates)
}

fn collect_restore_candidates(
    workspace: &Path,
    excluded_dirs: &[PathBuf],
    target: &FileSnapshotRecord,
    restore_paths: Option<&[PathBuf]>,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<BTreeSet<String>, CheckpointError> {
    let excluded_refs: Vec<&Path> = excluded_dirs.iter().map(PathBuf::as_path).collect();
    let candidates = match restore_paths {
        Some(custom) => {
            collect_explicit_restore_paths(workspace, &excluded_refs, custom, deadline)?
        }
        None => collect_default_restore_paths(
            workspace,
            excluded_dirs,
            &excluded_refs,
            target,
            limits,
            deadline,
        )?,
    };
    if candidates.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} restore paths exceeds max_files {}",
                candidates.len(),
                limits.max_files
            ),
        });
    }
    Ok(candidates)
}

fn plan_single_path(
    ctx: &StoreContext<'_>,
    workspace: &Path,
    rel: &str,
    target_state: &FileSnapshotState,
    acc: &mut RestoreAccumulator,
) -> Result<(), CheckpointError> {
    let (current_state, _) = read_workspace_entry(workspace, rel, ctx.limits.max_file_bytes)?;
    if states_match(&current_state, target_state) {
        return Ok(());
    }
    let status = classify_state_transition(&current_state, target_state);
    if let FileSnapshotState::Present {
        sha256,
        byte_len,
        executable,
    } = target_state
    {
        let bytes = read_blob_verified(
            ctx.snapshot_root,
            sha256,
            *byte_len,
            ctx.limits.max_file_bytes,
            rel,
        )?;
        acc.total_restore_bytes = acc.total_restore_bytes.saturating_add(*byte_len);
        if acc.total_restore_bytes > ctx.limits.max_total_bytes {
            return Err(CheckpointError::BudgetExceeded {
                detail: format!(
                    "{} restore bytes exceeds max_total_bytes {}",
                    acc.total_restore_bytes, ctx.limits.max_total_bytes
                ),
            });
        }
        acc.writes.push((rel.to_owned(), bytes, *executable));
    } else {
        acc.deletes.push(rel.to_owned());
    }
    acc.raw_changes
        .push((rel.to_owned(), status, current_state, target_state.clone()));
    Ok(())
}

fn build_restore_plan(
    session_id: &str,
    target_snapshot_id: &str,
    target_tree_digest: &str,
    raw_changes: Vec<RawChange>,
    total_restore_bytes: u64,
) -> RestorePlan {
    let digest_inputs: Vec<PlannedChangeDigest<'_>> = raw_changes
        .iter()
        .map(|(path, status, current, target_st)| PlannedChangeDigest {
            path: path.as_str(),
            status: *status,
            current,
            target: target_st,
        })
        .collect();
    let confirmation_fingerprint = compute_confirmation_fingerprint(
        session_id,
        target_snapshot_id,
        target_tree_digest,
        &digest_inputs,
    );
    let changes = raw_changes
        .into_iter()
        .map(|(path, status, _, _)| CheckpointDiffEntry { path, status })
        .collect();
    RestorePlan {
        session_id: session_id.to_owned(),
        target_snapshot_id: target_snapshot_id.to_owned(),
        target_tree_digest: target_tree_digest.to_owned(),
        changes,
        total_restore_bytes,
        confirmation_fingerprint,
    }
}

fn plan_entries(
    ctx: &StoreContext<'_>,
    workspace: &Path,
    target: &FileSnapshotRecord,
    candidates: &BTreeSet<String>,
    deadline: Instant,
) -> Result<RestoreAccumulator, CheckpointError> {
    let target_map = target.entry_map();
    let absent = FileSnapshotState::Absent;
    let mut acc = RestoreAccumulator::default();
    for rel in candidates {
        check_deadline(deadline)?;
        let target_state = match target_map.get(rel.as_str()) {
            Some(state) => *state,
            None if target.complete_workspace => &absent,
            None => return Err(CheckpointError::InvalidPath(rel.clone())),
        };
        plan_single_path(ctx, workspace, rel, target_state, &mut acc)?;
    }
    Ok(acc)
}

fn prepare_restore(
    ctx: &StoreContext<'_>,
    session_id: &str,
    target_snapshot_id: &str,
    restore_paths: Option<&[PathBuf]>,
    deadline: Instant,
) -> Result<PreparedRestore, CheckpointError> {
    let workspace = checked_worktree_path(ctx.workspace_root)?;
    let excluded = build_excluded_dirs(ctx.snapshot_root, ctx.excluded_dirs);
    let target = read_manifest_verified(
        ctx.snapshot_root,
        &workspace,
        session_id,
        target_snapshot_id,
    )?;
    if target.excluded_dirs != excluded {
        return Err(CheckpointError::ProvenanceMismatch(
            "snapshot exclusions changed".into(),
        ));
    }
    let candidates = collect_restore_candidates(
        &workspace,
        &excluded,
        &target,
        restore_paths,
        ctx.limits,
        deadline,
    )?;
    let acc = plan_entries(ctx, &workspace, &target, &candidates, deadline)?;
    let preimages = acc
        .raw_changes
        .iter()
        .map(|(rel, _, state, _)| (rel.clone(), state.clone()))
        .collect();
    let plan = build_restore_plan(
        session_id,
        target_snapshot_id,
        &target.tree_digest,
        acc.raw_changes,
        acc.total_restore_bytes,
    );
    Ok(PreparedRestore {
        preimages,
        plan,
        target_record: target,
        scoped_paths: candidates.into_iter().map(PathBuf::from).collect(),
        writes: acc.writes,
        deletes: acc.deletes,
    })
}

/// Computes a preflighted restore plan and deterministic confirmation fingerprint.
pub(super) fn plan_restore_impl(
    ctx: &StoreContext<'_>,
    session_id: &str,
    target_snapshot_id: &str,
    restore_paths: Option<&[PathBuf]>,
) -> Result<RestorePlan, CheckpointError> {
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let prepared = prepare_restore(ctx, session_id, target_snapshot_id, restore_paths, deadline)?;
    Ok(prepared.plan)
}

fn generate_undo_snapshot_id(next_seq: u64, target_snapshot_id: &str) -> String {
    let digest = sha256_bytes(target_snapshot_id.as_bytes());
    let tag = hex::encode(&digest[..6]);
    format!("undo-{next_seq:06}-{tag}")
}

fn capture_pre_rollback_undo(
    ctx: &StoreContext<'_>,
    session_id: &str,
    prepared: &PreparedRestore,
    restore_paths: Option<&[PathBuf]>,
    preserve_ids: &[&str],
) -> Result<FileSnapshotRecord, CheckpointError> {
    let undo_seq = next_sequence_for_session(ctx, session_id)?;
    let undo_snapshot_id = generate_undo_snapshot_id(undo_seq, &prepared.plan.target_snapshot_id);
    let mut keep = Vec::with_capacity(preserve_ids.len() + 2);
    keep.push(prepared.plan.target_snapshot_id.as_str());
    keep.push(undo_snapshot_id.as_str());
    keep.extend_from_slice(preserve_ids);
    let (scope, paths): (SnapshotScope, &[PathBuf]) =
        if restore_paths.is_none() && prepared.target_record.complete_workspace {
            (SnapshotScope::Workspace, &[])
        } else {
            (SnapshotScope::ExplicitPaths, &prepared.scoped_paths)
        };
    capture_snapshot_impl(ctx, session_id, &undo_snapshot_id, scope, paths, &keep)
}

/// Applies a confirmed snapshot restore after capturing an automatic pre-rollback undo snapshot.
pub(super) fn restore_snapshot_impl(
    ctx: &StoreContext<'_>,
    session_id: &str,
    target_snapshot_id: &str,
    restore_paths: Option<&[PathBuf]>,
    confirmation_fingerprint: &str,
    preserve_ids: &[&str],
) -> Result<RestoreOutcome, CheckpointError> {
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let prepared = prepare_restore(ctx, session_id, target_snapshot_id, restore_paths, deadline)?;
    if !fingerprints_equal(
        &prepared.plan.confirmation_fingerprint,
        confirmation_fingerprint,
    ) {
        return Err(CheckpointError::WorkspaceDiverged);
    }
    let undo = capture_pre_rollback_undo(ctx, session_id, &prepared, restore_paths, preserve_ids)?;
    apply_prepared_restore(ctx, prepared, undo, deadline)
}

fn verify_undo(
    prepared: &PreparedRestore,
    undo: &FileSnapshotRecord,
) -> Result<(), CheckpointError> {
    let saved = undo.entry_map();
    for (rel, state) in &prepared.preimages {
        if !states_match(
            state,
            saved
                .get(rel.as_str())
                .copied()
                .unwrap_or(&FileSnapshotState::Absent),
        ) {
            return Err(CheckpointError::WorkspaceDiverged);
        }
    }
    Ok(())
}

fn apply_prepared_restore(
    ctx: &StoreContext<'_>,
    prepared: PreparedRestore,
    undo: FileSnapshotRecord,
    deadline: Instant,
) -> Result<RestoreOutcome, CheckpointError> {
    verify_undo(&prepared, &undo)?;
    let undo_snapshot_id = undo.snapshot_id;
    let workspace = checked_worktree_path(ctx.workspace_root)?;
    let excluded = build_excluded_dirs(ctx.snapshot_root, ctx.excluded_dirs);
    let excluded_refs: Vec<&Path> = excluded.iter().map(PathBuf::as_path).collect();
    let mut attempted = Vec::new();
    let result = apply_changes(
        &workspace,
        &excluded_refs,
        prepared.writes,
        prepared.deletes,
        &prepared.preimages,
        deadline,
        &mut attempted,
    );
    let (restored_paths, deleted_paths) = match result {
        Ok(paths) => paths,
        Err(error) => {
            if let Err(recovery) = recover_attempted(
                ctx,
                &workspace,
                &excluded_refs,
                &prepared.target_record,
                &undo_snapshot_id,
                &attempted,
            ) {
                return Err(CheckpointError::Io(std::io::Error::other(format!(
                    "{error}; recovery failed: {recovery}; undo snapshot: {undo_snapshot_id}"
                ))));
            }
            return Err(error);
        }
    };
    Ok(RestoreOutcome {
        target_snapshot_id: prepared.plan.target_snapshot_id,
        undo_snapshot_id,
        confirmation_fingerprint: prepared.plan.confirmation_fingerprint,
        restored_paths,
        deleted_paths,
    })
}

// Only revert files that still match what this restore wrote. A sync failure
// may be reported after the rename or deletion has already taken effect.
fn recover_attempted(
    ctx: &StoreContext<'_>,
    workspace: &Path,
    excluded: &[&Path],
    target: &FileSnapshotRecord,
    undo: &str,
    attempted: &[PathBuf],
) -> Result<(), CheckpointError> {
    if attempted.is_empty() {
        return Ok(());
    }
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let recovery = prepare_restore(ctx, &target.session_id, undo, Some(attempted), deadline)?;
    let expected = target.entry_map();
    for change in &recovery.plan.changes {
        let (state, _) = read_workspace_entry(workspace, &change.path, ctx.limits.max_file_bytes)?;
        let written = expected
            .get(change.path.as_str())
            .copied()
            .unwrap_or(&FileSnapshotState::Absent);
        if !states_match(&state, written) {
            return Err(CheckpointError::WorkspaceDiverged);
        }
    }
    apply_changes(
        workspace,
        excluded,
        recovery.writes,
        recovery.deletes,
        &recovery.preimages,
        deadline,
        &mut Vec::new(),
    )
    .map(|_| ())
}

fn apply_changes(
    workspace: &Path,
    excluded: &[&Path],
    writes: Vec<(String, Vec<u8>, bool)>,
    deletes: Vec<String>,
    preimages: &BTreeMap<String, FileSnapshotState>,
    deadline: Instant,
    attempted: &mut Vec<PathBuf>,
) -> Result<(Vec<String>, Vec<String>), CheckpointError> {
    let restored =
        apply_restore_writes(workspace, excluded, writes, preimages, deadline, attempted)?;
    let deleted =
        apply_restore_deletes(workspace, excluded, deletes, preimages, deadline, attempted)?;
    Ok((restored, deleted))
}

fn check_preimage(
    workspace: &Path,
    rel: &str,
    preimages: &BTreeMap<String, FileSnapshotState>,
) -> Result<(), CheckpointError> {
    let expected = preimages
        .get(rel)
        .ok_or(CheckpointError::WorkspaceDiverged)?;
    let limit = match expected {
        FileSnapshotState::Present { byte_len, .. } => *byte_len,
        FileSnapshotState::Absent => 0,
    };
    let (actual, _) = read_workspace_entry(workspace, rel, limit)?;
    if !states_match(&actual, expected) {
        return Err(CheckpointError::WorkspaceDiverged);
    }
    Ok(())
}

fn apply_restore_writes(
    workspace: &Path,
    excluded_refs: &[&Path],
    writes: Vec<(String, Vec<u8>, bool)>,
    preimages: &BTreeMap<String, FileSnapshotState>,
    deadline: Instant,
    attempted: &mut Vec<PathBuf>,
) -> Result<Vec<String>, CheckpointError> {
    let mut restored = Vec::with_capacity(writes.len());
    for (rel, bytes, executable) in writes {
        check_deadline(deadline)?;
        validate_snapshot_rel_path(workspace, Path::new(&rel), excluded_refs)?;
        let abs = workspace.join(&rel);
        let parent = ensure_parent_dirs_nofollow(workspace, &rel, excluded_refs)?;
        let _ = require_regular_if_exists(&abs, &rel)?;
        let git_mode = if executable { "100755" } else { "100644" };
        write_staged_atomic(&parent, &abs, &rel, &bytes, |tmp| {
            apply_file_mode(tmp, &abs, git_mode)?;
            check_preimage(workspace, &rel, preimages)?;
            attempted.push(PathBuf::from(&rel));
            Ok(())
        })?;
        restored.push(rel);
    }
    Ok(restored)
}

fn apply_restore_deletes(
    workspace: &Path,
    excluded_refs: &[&Path],
    deletes: Vec<String>,
    preimages: &BTreeMap<String, FileSnapshotState>,
    deadline: Instant,
    attempted: &mut Vec<PathBuf>,
) -> Result<Vec<String>, CheckpointError> {
    let mut deleted = Vec::with_capacity(deletes.len());
    for rel in deletes {
        check_deadline(deadline)?;
        validate_snapshot_rel_path(workspace, Path::new(&rel), excluded_refs)?;
        let abs = workspace.join(&rel);
        abs.parent()
            .filter(|p| p.exists())
            .map_or(Ok(()), |parent| cleanup_staged_temp(parent, &rel))?;
        check_preimage(workspace, &rel, preimages)?;
        attempted.push(PathBuf::from(&rel));
        remove_regular_if_exists(&abs, &rel)?;
        deleted.push(rel);
    }
    Ok(deleted)
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
