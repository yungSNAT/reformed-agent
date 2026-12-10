//! Crash-durable, symlink-safe, handle-anchored filesystem primitives and globally exclusive
//! OS-kernel per-skill mutation locks for skill proposals.
//!
//! Platform security & durability semantics:
//! - On Unix, reads use `open`/`openat` with `O_DIRECTORY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC`
//!   (rejecting symlinks and preventing FIFO/named-pipe blocking), and all mutations use
//!   directory-fd-relative `mkdirat`, `openat(O_CREAT|O_EXCL|O_NOFOLLOW)`, `linkat`, `renameat`,
//!   `unlinkat` and `fsync` on the directory descriptor.
//! - On Windows, all reads and mutations use kernel handle-anchored
//!   `NtCreateFile(RootDirectory, FILE_OPEN_REPARSE_POINT)` and `SetFileInformationByHandle`
//!   (`FileLinkInfo` no-replace, `FileRenameInfo` replace, `FileDispositionInfo` unlink),
//!   rejecting `FILE_ATTRIBUTE_REPARSE_POINT` (symlinks, junctions, mount points) on every
//!   directory and file handle, with temp files synced (`sync_all`) before atomic publish
//!   (Windows directory handle sync is a kernel no-op).

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::guard::MAX_SINGLE_SKILL_FILE_BYTES;

use super::ProposalError;

#[cfg(unix)]
#[path = "proposals_fs_unix.rs"]
mod platform;
#[cfg(windows)]
#[path = "proposals_fs_win.rs"]
mod platform;

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Upper bound on persisted proposal JSON records (original + proposed + diff + metadata).
pub(crate) const MAX_PROPOSAL_RECORD_BYTES: usize = MAX_SINGLE_SKILL_FILE_BYTES * 8 + 131_072;
/// Maximum serialised size allowed at initial staging, reserving headroom for lifecycle transitions.
pub(crate) const MAX_STAGED_PROPOSAL_RECORD_BYTES: usize = MAX_PROPOSAL_RECORD_BYTES - 128;

pub(super) const LOCKS_SUBDIR: &str = ".skill-locks";

/// OS-kernel-backed exclusive per-skill mutation lock rooted under `<skills_root>/.skill-locks/`.
pub(crate) struct SkillMutationLock {
    _file: File,
}

impl Drop for SkillMutationLock {
    fn drop(&mut self) {
        let _ = self._file.unlock();
    }
}

impl SkillMutationLock {
    pub(super) fn from_locked_file(file: File) -> Self {
        Self { _file: file }
    }
}

pub(super) fn next_temp_name() -> String {
    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    format!(".prop-{}-{nonce}.tmp", std::process::id())
}

/// Acquires the globally exclusive OS-kernel mutation lock for `skill_id` under `skills_root`.
pub(crate) fn acquire_skill_mutation_lock(
    skills_root: &Path,
    skill_id: &str,
) -> Result<SkillMutationLock, ProposalError> {
    platform::acquire_skill_mutation_lock(skills_root, skill_id)
}

pub(super) fn verify_dir_no_symlink(dir: &Path) -> Result<PathBuf, ProposalError> {
    platform::verify_dir_no_symlink(dir)
}

pub(super) fn regular_file_exists_contained(
    root: &Path,
    rel_components: &[&str],
) -> Result<bool, ProposalError> {
    Ok(platform::open_regular_nofollow_contained(root, rel_components)?.is_some())
}

pub(super) fn read_optional_bounded_utf8(
    root: &Path,
    rel_components: &[&str],
    max_bytes: usize,
) -> Result<Option<String>, ProposalError> {
    let Some(file) = platform::open_regular_nofollow_contained(root, rel_components)? else {
        return Ok(None);
    };
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(ProposalError::BudgetExceeded(format!(
            "file exceeds maximum byte limit of {max_bytes}"
        )));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| ProposalError::UnsafeFile("file is not valid UTF-8".into()))
}

/// Atomically publishes a brand-new file inside `root` (or `rel_dir`) without ever replacing an existing file.
pub(super) fn write_atomic_no_replace(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    already_exists_id: &str,
    bytes: &[u8],
) -> Result<(), ProposalError> {
    platform::write_atomic_no_replace(root, rel_dir, file_name, already_exists_id, bytes)
}

/// Atomically replaces a regular file contained inside `root` (optionally in `rel_dir`).
pub(super) fn write_atomic_replace_contained(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, ProposalError> {
    platform::write_atomic_replace_contained(root, rel_dir, file_name, bytes)
}

pub(super) fn ensure_dir_durable(dir: Option<&Path>) -> Result<(), std::io::Error> {
    let Some(dir) = dir else {
        return Ok(());
    };
    if dir.as_os_str().is_empty() || dir.exists() {
        return Ok(());
    }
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
    for level in missing {
        match fs::create_dir(&level) {
            Ok(()) => platform::sync_parent_dir(&level)?,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(any(unix, test))]
pub(super) fn parent_dir_for_sync(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}
