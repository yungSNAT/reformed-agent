// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Publish a recovery marker without overwriting another window's turn.
use super::{
    atomic_temp_path, check_no_follow_leaf, create_temp_file, verify_no_follow_target,
    verify_parent_unchanged, ConfigError, NoFollowRead,
};
use std::io::Write;
use std::path::Path;

fn durable_record_error(operation: &str, path: &Path, err: &std::io::Error) -> ConfigError {
    ConfigError::ParseError(
        hermes_core::errors::storage_error::format_durable_write_error(operation, path, err),
    )
}

fn create_staged_temp(temp: &Path, target: &Path) -> Result<std::fs::File, ConfigError> {
    create_temp_file(temp, target, true)
        .map_err(|err| durable_record_error("create recovery record", target, &err))
}

fn write_and_sync_file(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes)?;
    file.sync_all()
}

fn stage_recovery_bytes(
    file: &mut std::fs::File,
    target: &Path,
    bytes: &[u8],
) -> Result<(), ConfigError> {
    write_and_sync_file(file, bytes)
        .map_err(|err| durable_record_error("write recovery record", target, &err))
}

/// Publish a complete, private record only if the name is still free. A hard
/// link never replaces an existing leaf, including a concurrently created one.
/// Keep the file open to distinguish even a byte-identical replacement.
pub fn create_new_owner_only_text(
    path: &Path,
    content: String,
) -> Result<NoFollowRead, ConfigError> {
    let (parent, target) = verify_no_follow_target(path, None, false)?;
    let temp = atomic_temp_path(&target)?;
    let mut open = create_staged_temp(&temp, &target)?;
    let result = (|| {
        stage_recovery_bytes(&mut open, &target, content.as_bytes())?;
        let identity = crate::file_identity_from_file(&open)
            .ok_or_else(|| ConfigError::ParseError("Could not identify the new file".to_owned()))?;
        verify_parent_unchanged(path, &parent)?;
        check_no_follow_leaf(&temp, Some(identity), true)?;
        std::fs::hard_link(&temp, &target)
            .map_err(|err| durable_record_error("publish recovery record", &target, &err))?;
        Ok(NoFollowRead {
            content,
            identity,
            open,
        })
    })();
    let _ = std::fs::remove_file(&temp);
    if result.is_ok() {
        let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
    }
    result
}

impl NoFollowRead {
    /// Both reads must still refer to the same live file and the same text.
    pub fn same_record(&self, other: &Self) -> bool {
        self.identity == other.identity
            && self.content == other.content
            && crate::file_identity_from_file(&self.open) == Some(self.identity)
    }
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
