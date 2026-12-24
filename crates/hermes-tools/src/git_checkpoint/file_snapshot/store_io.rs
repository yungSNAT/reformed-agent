//! Hardened snapshot-store directory validation, content-addressed blob I/O
//! and bounded JSON manifest persistence.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::git_checkpoint::capture::read_regular_bounded;
use crate::git_checkpoint::fs_ops::{
    open_regular_nofollow, sha256_bytes, sync_dir_durable, write_staged_atomic,
};
use crate::git_checkpoint::limits::{check_deadline, validate_identifier, CheckpointError};

use super::types::{
    compute_tree_digest, FileSnapshotRecord, FileSnapshotState, FILE_SNAPSHOT_SCHEMA_VERSION,
};
use super::walk::{
    is_symlink_or_reparse, normalize_path_with_ancestor, validate_manifest_entry_path,
};

/// Maximum JSON manifest size read from disk (4 MiB).
pub(super) const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// Validates that `raw` is a lowercase 64-character SHA-256 hex digest.
pub(super) fn validate_sha256_hex(raw: &str) -> Result<&str, CheckpointError> {
    let valid = raw.len() == 64 && raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(raw)
    } else {
        Err(CheckpointError::ProvenanceMismatch(format!(
            "invalid sha256 blob digest: {raw}"
        )))
    }
}

fn require_real_dir_meta(path: &Path, meta: &fs::Metadata) -> Result<(), CheckpointError> {
    if is_symlink_or_reparse(meta) || !meta.file_type().is_dir() {
        return Err(CheckpointError::SymlinkOrSpecialFile(
            path.display().to_string(),
        ));
    }
    Ok(())
}

fn collect_missing_ancestors(dir: &Path) -> Vec<PathBuf> {
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        if path.as_os_str().is_empty() || path.exists() {
            break;
        }
        missing.push(path.to_path_buf());
        cursor = path.parent();
    }
    missing.reverse();
    missing
}

/// Ensures `dir` exists as a non-symlink directory with owner-only (`0o700`) permissions on Unix.
pub(super) fn ensure_private_dir(dir: &Path) -> Result<(), CheckpointError> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        return require_real_dir_meta(dir, &meta);
    }
    for level in collect_missing_ancestors(dir) {
        create_single_private_dir(&level)?;
    }
    Ok(())
}

/// Reopen an existing entry only when creation failed because it already exists.
pub(super) fn on_collision<T>(
    error: std::io::Error,
    reopen: impl FnOnce(std::io::Error) -> Result<T, CheckpointError>,
) -> Result<T, CheckpointError> {
    if error.kind() == ErrorKind::AlreadyExists {
        reopen(error)
    } else {
        Err(error.into())
    }
}

pub(super) fn create_single_private_dir(level: &Path) -> Result<(), CheckpointError> {
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut b = fs::DirBuilder::new();
        b.mode(0o700);
        b
    };
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    match builder.create(level) {
        Ok(()) => level
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or(Ok(()), sync_dir_durable),
        Err(err) => on_collision(err, |_| {
            let meta = fs::symlink_metadata(level)?;
            require_real_dir_meta(level, &meta)
        }),
    }
}

/// Ensures `snapshot_root` and every internal subdirectory segment exist as real
/// non-symlink/non-reparse directories (never rejecting ancestors above `snapshot_root`).
pub(super) fn ensure_store_subdir(
    snapshot_root: &Path,
    segments: &[&str],
) -> Result<PathBuf, CheckpointError> {
    ensure_private_dir(snapshot_root)?;
    let mut cursor = snapshot_root.to_path_buf();
    for seg in segments {
        cursor.push(seg);
        create_single_private_dir(&cursor)?;
    }
    Ok(cursor)
}

fn check_existing_dir_segment(path: &Path) -> Result<bool, CheckpointError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            require_real_dir_meta(path, &meta)?;
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(CheckpointError::Io(err)),
    }
}

/// Validates `snapshot_root` and every store-internal segment via `symlink_metadata`,
/// returning `Ok(None)` if any segment does not yet exist and failing closed on symlinks.
pub(super) fn verify_existing_store_subdir(
    snapshot_root: &Path,
    segments: &[&str],
) -> Result<Option<PathBuf>, CheckpointError> {
    if !check_existing_dir_segment(snapshot_root)? {
        return Ok(None);
    }
    let mut cursor = snapshot_root.to_path_buf();
    for seg in segments {
        cursor.push(seg);
        if !check_existing_dir_segment(&cursor)? {
            return Ok(None);
        }
    }
    Ok(Some(cursor))
}

fn is_safe_child_dir(path: &Path) -> Result<bool, CheckpointError> {
    let meta = fs::symlink_metadata(path)?;
    if is_symlink_or_reparse(&meta) {
        return Err(CheckpointError::SymlinkOrSpecialFile(
            path.display().to_string(),
        ));
    }
    Ok(meta.file_type().is_dir())
}

fn collect_safe_child_dirs(
    entries: fs::ReadDir,
    deadline: Instant,
) -> Result<Vec<PathBuf>, CheckpointError> {
    let mut dirs = Vec::new();
    for entry in entries {
        check_deadline(deadline)?;
        let path = entry?.path();
        if is_safe_child_dir(&path)? {
            dirs.push(path);
        }
    }
    Ok(dirs)
}

/// Lists real child directories under a verified store subdirectory, rejecting any symlink child.
pub(super) fn list_store_child_dirs(
    snapshot_root: &Path,
    segments: &[&str],
    deadline: Instant,
) -> Result<Vec<PathBuf>, CheckpointError> {
    let Some(dir) = verify_existing_store_subdir(snapshot_root, segments)? else {
        return Ok(Vec::new());
    };
    collect_safe_child_dirs(fs::read_dir(&dir)?, deadline)
}

#[cfg(test)]
pub(super) fn blob_location(
    snapshot_root: &Path,
    digest: &str,
) -> Result<(PathBuf, PathBuf), CheckpointError> {
    let valid = validate_sha256_hex(digest)?;
    let parent = snapshot_root.join("blobs").join(&valid[..2]);
    let path = parent.join(valid);
    Ok((parent, path))
}

#[cfg(test)]
pub(super) fn session_dir(
    snapshot_root: &Path,
    session_id: &str,
) -> Result<PathBuf, CheckpointError> {
    let session = validate_identifier(session_id)?;
    Ok(snapshot_root.join("sessions").join(session))
}

pub(super) fn manifest_location(
    snapshot_root: &Path,
    session_id: &str,
    snapshot_id: &str,
) -> Result<(PathBuf, PathBuf), CheckpointError> {
    let session = validate_identifier(session_id)?;
    let snapshot = validate_identifier(snapshot_id)?;
    let parent = snapshot_root.join("sessions").join(session);
    let path = parent.join(format!("{snapshot}.json"));
    Ok((parent, path))
}

fn verify_existing_blob(
    file: fs::File,
    digest: &str,
    max_file_bytes: u64,
) -> Result<(), CheckpointError> {
    let mut existing = Vec::new();
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut existing)?;
    if hex::encode(sha256_bytes(&existing)) != digest {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "corrupted blob in store for digest {digest}"
        )));
    }
    Ok(())
}

/// Stores `bytes` in the content-addressed blob store, deduplicating existing valid blobs.
pub(super) fn write_blob_dedup(
    snapshot_root: &Path,
    bytes: &[u8],
    max_file_bytes: u64,
) -> Result<(String, bool), CheckpointError> {
    let digest = hex::encode(sha256_bytes(bytes));
    let parent = ensure_store_subdir(snapshot_root, &["blobs", &digest[..2]])?;
    let path = parent.join(&digest);
    if let Some(file) = open_regular_nofollow(&path, &digest)? {
        verify_existing_blob(file, &digest, max_file_bytes)?;
        return Ok((digest, true));
    }
    write_staged_atomic(&parent, &path, &digest, bytes, |_| Ok(()))?;
    Ok((digest, false))
}

fn read_verified_blob_file(
    path: &Path,
    valid_digest: &str,
    expected_len: u64,
    max_file_bytes: u64,
    rel: &str,
) -> Result<Vec<u8>, CheckpointError> {
    let Some(file) = open_regular_nofollow(path, valid_digest)? else {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "missing snapshot blob {valid_digest} for {rel}"
        )));
    };
    let mut bytes = Vec::new();
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 != expected_len || hex::encode(sha256_bytes(&bytes)) != valid_digest {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "snapshot blob {valid_digest} integrity check failed for {rel}"
        )));
    }
    Ok(bytes)
}

/// Loads and verifies a content-addressed blob by SHA-256 digest and expected byte length.
pub(super) fn read_blob_verified(
    snapshot_root: &Path,
    digest: &str,
    expected_len: u64,
    max_file_bytes: u64,
    rel: &str,
) -> Result<Vec<u8>, CheckpointError> {
    if expected_len > max_file_bytes {
        return Err(CheckpointError::FileTooLarge {
            path: rel.to_owned(),
            bytes: expected_len,
            limit: max_file_bytes,
        });
    }
    let valid = validate_sha256_hex(digest)?;
    let Some(parent) = verify_existing_store_subdir(snapshot_root, &["blobs", &valid[..2]])? else {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "missing snapshot blob {valid} for {rel}"
        )));
    };
    read_verified_blob_file(
        &parent.join(valid),
        valid,
        expected_len,
        max_file_bytes,
        rel,
    )
}

/// Atomically writes a verified snapshot JSON manifest under owner-only permissions.
pub(super) fn write_manifest_atomic(
    snapshot_root: &Path,
    record: &FileSnapshotRecord,
) -> Result<(), CheckpointError> {
    let session = validate_identifier(&record.session_id)?;
    let snapshot = validate_identifier(&record.snapshot_id)?;
    let parent = ensure_store_subdir(snapshot_root, &["sessions", session])?;
    let path = parent.join(format!("{snapshot}.json"));
    let bytes = serde_json::to_vec_pretty(record).map_err(std::io::Error::other)?;
    let tag = format!("{session}-{snapshot}");
    write_staged_atomic(&parent, &path, &tag, &bytes, |_| Ok(()))
}

pub(super) fn verify_manifest_entries(record: &FileSnapshotRecord) -> Result<(), CheckpointError> {
    let mut prev_path: Option<&str> = None;
    for entry in &record.entries {
        validate_manifest_entry_path(&entry.path)?;
        if prev_path.is_some_and(|prev| entry.path.as_str() <= prev) {
            return Err(CheckpointError::ProvenanceMismatch(
                "snapshot manifest entries are not strictly sorted".into(),
            ));
        }
        prev_path = Some(entry.path.as_str());
        if let FileSnapshotState::Present { sha256, .. } = &entry.state {
            validate_sha256_hex(sha256)?;
        }
    }
    if compute_tree_digest(
        &record.entries,
        record.complete_workspace,
        &record.excluded_dirs,
    ) != record.tree_digest
    {
        return Err(CheckpointError::ProvenanceMismatch(
            "snapshot manifest tree_digest does not match entries".into(),
        ));
    }
    Ok(())
}

fn verify_manifest_provenance(
    record: &FileSnapshotRecord,
    workspace_root: &Path,
    session_id: &str,
    snapshot_id: &str,
) -> Result<(), CheckpointError> {
    let matches_header = record.schema_version == FILE_SNAPSHOT_SCHEMA_VERSION
        && record.complete
        && record.session_id == session_id
        && record.snapshot_id == snapshot_id
        && normalize_path_with_ancestor(&record.workspace_root)
            == normalize_path_with_ancestor(workspace_root);
    if !matches_header {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "snapshot manifest '{session_id}/{snapshot_id}' failed provenance validation"
        )));
    }
    verify_manifest_entries(record)
}

/// Opens `path` without following symlinks and reads up to [`MAX_MANIFEST_BYTES`].
pub(super) fn read_manifest_bytes_nofollow(
    path: &Path,
    label: &str,
) -> Result<Vec<u8>, CheckpointError> {
    let Some(file) = open_regular_nofollow(path, label)? else {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "snapshot '{label}' does not exist"
        )));
    };
    let mut raw = Vec::new();
    file.take(MAX_MANIFEST_BYTES.saturating_add(1))
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!("snapshot manifest '{label}' exceeds {MAX_MANIFEST_BYTES} bytes"),
        });
    }
    Ok(raw)
}

/// Reads and verifies a snapshot manifest against expected workspace, session and snapshot IDs.
pub(super) fn read_manifest_verified(
    snapshot_root: &Path,
    workspace_root: &Path,
    session_id: &str,
    snapshot_id: &str,
) -> Result<FileSnapshotRecord, CheckpointError> {
    let session = validate_identifier(session_id)?;
    let snapshot = validate_identifier(snapshot_id)?;
    let label = format!("{session}/{snapshot}");
    let Some(parent) = verify_existing_store_subdir(snapshot_root, &["sessions", session])? else {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "snapshot '{label}' does not exist"
        )));
    };
    let raw = read_manifest_bytes_nofollow(&parent.join(format!("{snapshot}.json")), &label)?;
    let record: FileSnapshotRecord = serde_json::from_slice(&raw).map_err(|err| {
        CheckpointError::ProvenanceMismatch(format!("malformed snapshot manifest '{label}': {err}"))
    })?;
    verify_manifest_provenance(&record, workspace_root, session, snapshot)?;
    Ok(record)
}

/// Reads a workspace path safely without following symlinks and classifies its snapshot state.
pub(super) fn read_workspace_entry(
    workspace_root: &Path,
    rel: &str,
    max_file_bytes: u64,
) -> Result<(FileSnapshotState, Option<Vec<u8>>), CheckpointError> {
    match read_regular_bounded(workspace_root, rel, max_file_bytes)? {
        Some((bytes, mode)) => {
            let sha256 = hex::encode(sha256_bytes(&bytes));
            let byte_len = bytes.len() as u64;
            let executable = mode == "100755";
            Ok((
                FileSnapshotState::Present {
                    sha256,
                    byte_len,
                    executable,
                },
                Some(bytes),
            ))
        }
        None => Ok((FileSnapshotState::Absent, None)),
    }
}
