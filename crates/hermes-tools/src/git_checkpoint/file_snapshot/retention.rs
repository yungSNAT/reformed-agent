//! Bounded snapshot retention pruning and unreferenced content-addressed blob GC.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::time::Instant;

use crate::git_checkpoint::fs_ops::sync_dir_durable;
use crate::git_checkpoint::limits::{check_deadline, CheckpointError};
use crate::git_checkpoint::restore::remove_regular_if_exists;

use super::capture::{list_session_records_impl, StoreContext};
use super::store_io::{
    list_store_child_dirs, manifest_location, read_manifest_bytes_nofollow, validate_sha256_hex,
};
use super::types::{FileSnapshotRecord, FileSnapshotRetention, FileSnapshotState, PruneOutcome};
use super::walk::is_symlink_or_reparse;

fn unique_session_blob_bytes(records: &[FileSnapshotRecord]) -> u64 {
    let mut seen: BTreeMap<&str, u64> = BTreeMap::new();
    for record in records {
        for entry in &record.entries {
            if let FileSnapshotState::Present {
                sha256, byte_len, ..
            } = &entry.state
            {
                seen.entry(sha256.as_str()).or_insert(*byte_len);
            }
        }
    }
    seen.values().copied().fold(0_u64, u64::saturating_add)
}

fn exceeds_retention(records: &[FileSnapshotRecord], retention: FileSnapshotRetention) -> bool {
    let over_count = retention.max_snapshots > 0 && records.len() > retention.max_snapshots;
    let over_bytes = retention.max_retained_bytes > 0
        && unique_session_blob_bytes(records) > retention.max_retained_bytes;
    over_count || over_bytes
}

/// Evicts oldest non-preserved snapshots beyond configured limits and runs blob GC.
pub(super) fn prune_session_impl(
    ctx: &StoreContext<'_>,
    session_id: &str,
    preserve_ids: &[&str],
) -> Result<PruneOutcome, CheckpointError> {
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let mut retained = list_session_records_impl(ctx, session_id)?;
    let mut evicted_snapshot_ids = Vec::new();
    while exceeds_retention(&retained, ctx.retention) {
        check_deadline(deadline)?;
        let Some(pos) = retained
            .iter()
            .position(|rec| !preserve_ids.iter().any(|k| *k == rec.snapshot_id))
        else {
            break;
        };
        let evicted = retained.remove(pos);
        let (_, path) = manifest_location(ctx.snapshot_root, session_id, &evicted.snapshot_id)?;
        remove_regular_if_exists(&path, &evicted.snapshot_id)?;
        evicted_snapshot_ids.push(evicted.snapshot_id);
    }
    let (removed_blobs, reclaimed_bytes) = gc_unreferenced_blobs_impl(ctx.snapshot_root, deadline)?;
    Ok(PruneOutcome {
        evicted_snapshot_ids,
        removed_blobs,
        reclaimed_bytes,
    })
}

fn collect_live_blob_digests(
    snapshot_root: &Path,
    deadline: Instant,
) -> Result<BTreeSet<String>, CheckpointError> {
    let mut live = BTreeSet::new();
    for session_path in list_store_child_dirs(snapshot_root, &["sessions"], deadline)? {
        collect_session_live_digests(&session_path, &mut live, deadline)?;
    }
    Ok(live)
}

fn record_manifest_live_digests(
    path: &Path,
    live: &mut BTreeSet<String>,
) -> Result<(), CheckpointError> {
    let label = path.display().to_string();
    let raw = read_manifest_bytes_nofollow(path, &label)?;
    let record: FileSnapshotRecord = serde_json::from_slice(&raw).map_err(|err| {
        CheckpointError::ProvenanceMismatch(format!(
            "refusing blob GC with corrupt manifest {label}: {err}"
        ))
    })?;
    super::store_io::verify_manifest_entries(&record)?;
    for entry in record.entries {
        if let FileSnapshotState::Present { sha256, .. } = entry.state {
            validate_sha256_hex(&sha256)?;
            live.insert(sha256);
        }
    }
    Ok(())
}

fn collect_session_live_digests(
    session_path: &Path,
    live: &mut BTreeSet<String>,
    deadline: Instant,
) -> Result<(), CheckpointError> {
    for item in fs::read_dir(session_path)? {
        check_deadline(deadline)?;
        let path = item?.path();
        let is_manifest = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".json"));
        if is_manifest {
            record_manifest_live_digests(&path, live)?;
        }
    }
    Ok(())
}

/// Removes content-addressed blobs not referenced by any retained session manifest.
pub(super) fn gc_unreferenced_blobs_impl(
    snapshot_root: &Path,
    deadline: Instant,
) -> Result<(usize, u64), CheckpointError> {
    let live = collect_live_blob_digests(snapshot_root, deadline)?;
    let mut removed_blobs = 0usize;
    let mut reclaimed_bytes = 0u64;
    for prefix_path in list_store_child_dirs(snapshot_root, &["blobs"], deadline)? {
        let (count, bytes) = sweep_blob_prefix_dir(&prefix_path, &live, deadline)?;
        removed_blobs += count;
        reclaimed_bytes = reclaimed_bytes.saturating_add(bytes);
    }
    Ok((removed_blobs, reclaimed_bytes))
}

fn sweep_single_blob(path: &Path, live: &BTreeSet<String>) -> Result<Option<u64>, CheckpointError> {
    let meta = fs::symlink_metadata(path)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let removable = !is_symlink_or_reparse(&meta)
        && meta.file_type().is_file()
        && validate_sha256_hex(name).is_ok()
        && !live.contains(name);
    if removable {
        let len = meta.len();
        fs::remove_file(path)?;
        return Ok(Some(len));
    }
    Ok(None)
}

fn finalize_swept_prefix_dir(
    prefix_path: &Path,
    removed: usize,
    has_remaining: bool,
) -> Result<(), CheckpointError> {
    if removed > 0 {
        sync_dir_durable(prefix_path)?;
    }
    if !has_remaining {
        let _ = fs::remove_dir(prefix_path);
    }
    Ok(())
}

fn sweep_blob_prefix_dir(
    prefix_path: &Path,
    live: &BTreeSet<String>,
    deadline: Instant,
) -> Result<(usize, u64), CheckpointError> {
    let mut removed = 0usize;
    let mut bytes = 0u64;
    let mut has_remaining = false;
    for item in fs::read_dir(prefix_path)? {
        check_deadline(deadline)?;
        match sweep_single_blob(&item?.path(), live)? {
            Some(len) => {
                removed += 1;
                bytes = bytes.saturating_add(len);
            }
            None => has_remaining = true,
        }
    }
    finalize_swept_prefix_dir(prefix_path, removed, has_remaining)?;
    Ok((removed, bytes))
}

#[test]
fn missing_prefix_is_a_sync_error_only_after_deletions() {
    let root = tempfile::tempdir().expect("snapshot root");
    let missing = root.path().join("ab");
    finalize_swept_prefix_dir(&missing, 0, false).expect("no deletions to sync");
    assert!(matches!(
        finalize_swept_prefix_dir(&missing, 1, false),
        Err(CheckpointError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound
    ));
}
