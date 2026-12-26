// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Checked target resolution, bounded regular-file reads, and owner-only drift
//! backups for `FileMemoryBackend`.

use std::path::{Path, PathBuf};

use hermes_core::ToolError;

use crate::backends::memory_scope::read_regular_string_nofollow_bounded;

pub(super) const MAX_MEMORY_FILE_BYTES: usize = 2 << 20;

pub(super) fn check_memory_link_target(abs: &Path, target: &Path) -> Result<(), ToolError> {
    if target != abs && crate::credential_guard::is_link_target_write_denied(target) {
        return Err(ToolError::ExecutionFailed(format!(
            "Write denied: memory file '{}' links to the protected path '{}'",
            abs.display(),
            target.display()
        )));
    }
    Ok(())
}

pub(super) fn resolve_checked_memory_target(path: &Path) -> Result<PathBuf, ToolError> {
    // A symlinked memory file keeps its link and the target's mode, but
    // the entries are text the model chose, so the link may not lead into
    // a protected path. The memory folder can be relative (a relative
    // `HERMES_HOME`), so the path is made absolute against the process
    // folder, where it is written, before its target is judged.
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let target = hermes_config::resolve_symlink_target(&abs);
    check_memory_link_target(&abs, &target)?;
    Ok(target)
}

pub(super) fn read_memory_file_sync(path: &Path) -> Result<String, ToolError> {
    let target = resolve_checked_memory_target(path)?;
    match read_regular_string_nofollow_bounded(&target, MAX_MEMORY_FILE_BYTES) {
        Ok(Some(content)) => Ok(content),
        Ok(None) => Ok(String::new()),
        Err(e) => Err(ToolError::ExecutionFailed(format!(
            "Failed to read '{}': {e}",
            path.display()
        ))),
    }
}

pub(super) fn write_drift_backup_sync(
    path: &Path,
    bak_path: &Path,
    raw: &str,
) -> Result<(), ToolError> {
    let err = |reason: &dyn std::fmt::Display| {
        ToolError::ExecutionFailed(format!(
            "Refusing to write '{}': external drift detected, but failed to save backup '{}': {reason}",
            path.display(),
            bak_path.display()
        ))
    };
    // The memories folder is the user's own store and may be linked
    // elsewhere; only the backup file itself must not be a link.
    let parent = bak_path.parent().unwrap_or_else(|| Path::new("."));
    if !std::fs::metadata(parent).map_err(|e| err(&e))?.is_dir() {
        return Err(err(&"backup parent is not a directory"));
    }
    if std::fs::symlink_metadata(bak_path).is_ok_and(|meta| !meta.is_file()) {
        return Err(err(&"refusing symlink or non-regular backup path"));
    }
    hermes_config::atomic_write_owner_only(bak_path, raw.as_bytes()).map_err(|e| err(&e))
}
