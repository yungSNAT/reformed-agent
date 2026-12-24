//! Snapshot listing, capture and diffing operations for the non-Git snapshot store.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::git_checkpoint::diff::{CheckpointDiffEntry, DiffStatus};
use crate::git_checkpoint::limits::{
    check_deadline, checked_worktree_path, validate_identifier, CheckpointError, CheckpointLimits,
};

use super::retention::prune_session_impl;
use super::store_io::{
    read_manifest_verified, read_workspace_entry, verify_existing_store_subdir, write_blob_dedup,
    write_manifest_atomic,
};
use super::types::{
    compute_tree_digest, states_match, FileSnapshotEntry, FileSnapshotRecord,
    FileSnapshotRetention, FileSnapshotState, SnapshotScope, FILE_SNAPSHOT_SCHEMA_VERSION,
};
use super::walk::{build_excluded_dirs, collect_workspace_files, validate_snapshot_rel_path};

/// Shared store configuration passed into snapshot operations.
pub(super) struct StoreContext<'a> {
    pub(super) workspace_root: &'a Path,
    pub(super) snapshot_root: &'a Path,
    pub(super) excluded_dirs: &'a [PathBuf],
    pub(super) limits: &'a CheckpointLimits,
    pub(super) retention: FileSnapshotRetention,
}

type StagedFile = (String, FileSnapshotState, Option<Vec<u8>>);

fn current_epoch_ms() -> u64 {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn load_manifest_entry(
    snapshot_root: &Path,
    workspace: &Path,
    session_id: &str,
    path: &Path,
) -> Result<Option<FileSnapshotRecord>, CheckpointError> {
    let Some(snapshot_id) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".json"))
    else {
        return Ok(None);
    };
    read_manifest_verified(snapshot_root, workspace, session_id, snapshot_id).map(Some)
}

fn collect_session_records(
    snapshot_root: &Path,
    workspace: &Path,
    session_id: &str,
    entries: std::fs::ReadDir,
) -> Result<Vec<FileSnapshotRecord>, CheckpointError> {
    let mut records = Vec::new();
    for item in entries {
        if let Some(rec) = load_manifest_entry(snapshot_root, workspace, session_id, &item?.path())?
        {
            records.push(rec);
        }
    }
    records.sort_by(|a, b| {
        (a.sequence, a.snapshot_id.as_str()).cmp(&(b.sequence, b.snapshot_id.as_str()))
    });
    Ok(records)
}

/// Lists verified session snapshots in deterministic chronological order.
pub(super) fn list_session_records_impl(
    ctx: &StoreContext<'_>,
    session_id: &str,
) -> Result<Vec<FileSnapshotRecord>, CheckpointError> {
    let workspace = checked_worktree_path(ctx.workspace_root)?;
    let session = validate_identifier(session_id)?;
    let Some(dir) = verify_existing_store_subdir(ctx.snapshot_root, &["sessions", session])? else {
        return Ok(Vec::new());
    };
    let entries = std::fs::read_dir(&dir)?;
    collect_session_records(ctx.snapshot_root, &workspace, session, entries)
}

pub(super) fn next_sequence_for_session(
    ctx: &StoreContext<'_>,
    session_id: &str,
) -> Result<u64, CheckpointError> {
    let existing = list_session_records_impl(ctx, session_id)?;
    let max_seq = existing.iter().map(|r| r.sequence).max().unwrap_or(0);
    Ok(max_seq.saturating_add(1))
}

fn collect_capture_candidates(
    workspace: &Path,
    excluded_dirs: &[PathBuf],
    scope: SnapshotScope,
    explicit_paths: &[PathBuf],
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<BTreeSet<String>, CheckpointError> {
    let excluded_refs: Vec<&Path> = excluded_dirs.iter().map(PathBuf::as_path).collect();
    let mut candidates = match scope {
        SnapshotScope::Workspace => {
            collect_workspace_files(workspace, excluded_dirs, limits.max_files, deadline)?
        }
        SnapshotScope::ExplicitPaths => BTreeSet::new(),
    };
    for rel in explicit_paths {
        check_deadline(deadline)?;
        let safe = validate_snapshot_rel_path(workspace, rel, &excluded_refs)?;
        candidates.insert(safe);
    }
    if candidates.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} files exceeds max_files {}",
                candidates.len(),
                limits.max_files
            ),
        });
    }
    Ok(candidates)
}

fn stage_workspace_files(
    workspace: &Path,
    candidates: BTreeSet<String>,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<(Vec<StagedFile>, u64), CheckpointError> {
    let mut total_bytes: u64 = 0;
    let mut staged = Vec::with_capacity(candidates.len());
    for rel in candidates {
        check_deadline(deadline)?;
        let (state, maybe_bytes) = read_workspace_entry(workspace, &rel, limits.max_file_bytes)?;
        if let Some(ref bytes) = maybe_bytes {
            total_bytes = total_bytes.saturating_add(bytes.len() as u64);
            if total_bytes > limits.max_total_bytes {
                return Err(CheckpointError::BudgetExceeded {
                    detail: format!(
                        "{total_bytes} bytes exceeds max_total_bytes {}",
                        limits.max_total_bytes
                    ),
                });
            }
        }
        staged.push((rel, state, maybe_bytes));
    }
    Ok((staged, total_bytes))
}

fn persist_staged_blobs(
    snapshot_root: &Path,
    staged: Vec<StagedFile>,
    max_file_bytes: u64,
    deadline: Instant,
) -> Result<Vec<FileSnapshotEntry>, CheckpointError> {
    let mut entries = Vec::with_capacity(staged.len());
    for (rel, state, maybe_bytes) in staged {
        check_deadline(deadline)?;
        if let Some(bytes) = maybe_bytes {
            write_blob_dedup(snapshot_root, &bytes, max_file_bytes)?;
        }
        entries.push(FileSnapshotEntry { path: rel, state });
    }
    Ok(entries)
}

fn finalize_captured_snapshot(
    ctx: &StoreContext<'_>,
    record: FileSnapshotRecord,
    preserve_ids: &[&str],
) -> Result<FileSnapshotRecord, CheckpointError> {
    write_manifest_atomic(ctx.snapshot_root, &record)?;
    let mut keep = Vec::with_capacity(preserve_ids.len() + 1);
    keep.push(record.snapshot_id.as_str());
    keep.extend_from_slice(preserve_ids);
    prune_session_impl(ctx, &record.session_id, &keep)?;
    Ok(record)
}

/// Captures a bounded non-Git workspace snapshot and applies session retention pruning.
pub(super) fn capture_snapshot_impl(
    ctx: &StoreContext<'_>,
    session_id: &str,
    snapshot_id: &str,
    scope: SnapshotScope,
    explicit_paths: &[PathBuf],
    preserve_ids: &[&str],
) -> Result<FileSnapshotRecord, CheckpointError> {
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let session = validate_identifier(session_id)?;
    let snapshot = validate_identifier(snapshot_id)?;
    let workspace = checked_worktree_path(ctx.workspace_root)?;
    let excluded = build_excluded_dirs(ctx.snapshot_root, ctx.excluded_dirs);
    let candidates = collect_capture_candidates(
        &workspace,
        &excluded,
        scope,
        explicit_paths,
        ctx.limits,
        deadline,
    )?;
    let (staged, total_bytes) =
        stage_workspace_files(&workspace, candidates, ctx.limits, deadline)?;
    let entries = persist_staged_blobs(
        ctx.snapshot_root,
        staged,
        ctx.limits.max_file_bytes,
        deadline,
    )?;
    let record = FileSnapshotRecord {
        schema_version: FILE_SNAPSHOT_SCHEMA_VERSION,
        workspace_root: workspace,
        session_id: session.to_owned(),
        snapshot_id: snapshot.to_owned(),
        sequence: next_sequence_for_session(ctx, session)?,
        created_at_ms: current_epoch_ms(),
        complete_workspace: scope == SnapshotScope::Workspace,
        tree_digest: compute_tree_digest(&entries, scope == SnapshotScope::Workspace, &excluded),
        excluded_dirs: excluded,
        entries,
        total_bytes,
        complete: true,
    };
    finalize_captured_snapshot(ctx, record, preserve_ids)
}

pub(super) fn classify_state_transition(
    from_state: &FileSnapshotState,
    to_state: &FileSnapshotState,
) -> DiffStatus {
    match (from_state, to_state) {
        (FileSnapshotState::Absent, FileSnapshotState::Present { .. }) => DiffStatus::Added,
        (FileSnapshotState::Present { .. }, FileSnapshotState::Absent) => DiffStatus::Deleted,
        _ => DiffStatus::Modified,
    }
}

/// Computes deterministic file-level diff entries between two snapshots in a session.
pub(super) fn diff_snapshots_impl(
    ctx: &StoreContext<'_>,
    session_id: &str,
    from_snapshot_id: &str,
    to_snapshot_id: &str,
) -> Result<Vec<CheckpointDiffEntry>, CheckpointError> {
    let workspace = checked_worktree_path(ctx.workspace_root)?;
    let from = read_manifest_verified(ctx.snapshot_root, &workspace, session_id, from_snapshot_id)?;
    let to = read_manifest_verified(ctx.snapshot_root, &workspace, session_id, to_snapshot_id)?;
    let from_map = from.entry_map();
    let to_map = to.entry_map();
    let mut all_paths: BTreeSet<&str> = from_map.keys().copied().collect();
    all_paths.extend(to_map.keys().copied());

    let absent = FileSnapshotState::Absent;
    let mut diff = Vec::new();
    for path in all_paths {
        let from_state = from_map.get(path).copied().unwrap_or(&absent);
        let to_state = to_map.get(path).copied().unwrap_or(&absent);
        if states_match(from_state, to_state) {
            continue;
        }
        diff.push(CheckpointDiffEntry {
            path: path.to_owned(),
            status: classify_state_transition(from_state, to_state),
        });
        if diff.len() > ctx.limits.max_files {
            return Err(CheckpointError::BudgetExceeded {
                detail: format!("diff exceeded max_files {}", ctx.limits.max_files),
            });
        }
    }
    Ok(diff)
}
