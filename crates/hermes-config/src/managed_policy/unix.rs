//! Unix (Linux/macOS) handle-bound managed policy trust verification.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use super::schema::ManagedPolicyError;

/// Verifies that every ancestor directory of `path` is a non-symlink directory
/// owned by root (`uid == 0`) with no group/other write bits (`mode & 0o022 == 0`),
/// then opens `path` with `O_NOFOLLOW | O_NONBLOCK`, verifies the opened handle
/// via `fstat`, and reads bounded to `max_bytes`.
pub(super) fn verify_and_read_unix(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    if !path.is_absolute() {
        return Err(ManagedPolicyError::UntrustedLocation(
            "managed policy path must be absolute".into(),
        ));
    }
    let parent = path.parent().ok_or_else(|| {
        ManagedPolicyError::UntrustedLocation("managed policy path has no parent directory".into())
    })?;
    if !verify_ancestry_unix(parent)? {
        return Ok(None);
    }

    let open_res = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match open_res {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(ManagedPolicyError::UnsafeFileType(
                "managed policy file must not be a symlink".into(),
            ));
        }
        Err(e) => return Err(ManagedPolicyError::Unreadable(e.to_string())),
    };
    verify_opened_handle_and_read(file, max_bytes).map(Some)
}

fn verify_ancestry_unix(dir: &Path) -> Result<bool, ManagedPolicyError> {
    let mut cursor = PathBuf::new();
    for comp in dir.components() {
        match comp {
            Component::RootDir => cursor.push("/"),
            Component::Normal(seg) => cursor.push(seg),
            _ => {
                return Err(ManagedPolicyError::UntrustedLocation(
                    "managed policy path contains traversal components".into(),
                ));
            }
        }
        let meta = match std::fs::symlink_metadata(&cursor) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(ManagedPolicyError::Unreadable(e.to_string())),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(ManagedPolicyError::UnsafeFileType(format!(
                "ancestor {} is not a trusted directory",
                cursor.display()
            )));
        }
        if meta.uid() != 0 || (meta.mode() & 0o022 != 0) {
            return Err(ManagedPolicyError::UntrustedLocation(format!(
                "ancestor {} must be root-owned and not group/world writable (uid={}, mode={:o})",
                cursor.display(),
                meta.uid(),
                meta.mode() & 0o777
            )));
        }
    }
    Ok(true)
}

fn verify_opened_handle_and_read(
    file: File,
    max_bytes: u64,
) -> Result<Vec<u8>, ManagedPolicyError> {
    let meta = file
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    if !meta.file_type().is_file() {
        return Err(ManagedPolicyError::UnsafeFileType(
            "managed policy must be a regular file".into(),
        ));
    }
    if meta.uid() != 0 || (meta.mode() & 0o022 != 0) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "managed policy must be root-owned and not group/world writable (uid={}, mode={:o})",
            meta.uid(),
            meta.mode() & 0o777
        )));
    }
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(ManagedPolicyError::TooLarge {
            bytes: buf.len() as u64,
            limit: max_bytes,
        });
    }
    Ok(buf)
}
