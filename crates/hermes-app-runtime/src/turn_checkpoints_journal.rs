//! Crash-durable journal persistence, OS-backed exclusive session locking and ownership validation.
//!
//! Session locking uses OS-kernel exclusive file locks (`File::try_lock`), which are
//! automatically released by the kernel on process termination (`SIGKILL` / crash).
//! Journal replacement syncs the temporary file before atomic rename and syncs the
//! containing directory (and newly created directory parent) on Unix; on Windows, file
//! data is synced before atomic `MoveFileExW` rename (directory handle sync is a kernel no-op).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_tools::git_checkpoint::validate_identifier;

use super::{RevertJournal, TurnCheckpointError};

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// OS-kernel-backed exclusive session lock automatically released on process crash/exit.
pub(super) struct SessionLockGuard {
    _file: File,
}

impl SessionLockGuard {
    pub(super) fn acquire(path: PathBuf) -> Result<Self, TurnCheckpointError> {
        ensure_dir_durable(path.parent())?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.try_lock().map_err(|err| match err {
            std::fs::TryLockError::WouldBlock => TurnCheckpointError::OperationInProgress(path),
            std::fs::TryLockError::Error(io) => TurnCheckpointError::JournalIo(io.to_string()),
        })?;
        Ok(Self { _file: file })
    }
}

pub(super) fn validate_journal_ownership(
    expected_session: &str,
    expected_worktree: &Path,
    journal: &RevertJournal,
) -> Result<(), TurnCheckpointError> {
    if journal.session_id != expected_session
        || journal.target_record.session_id != expected_session
        || journal.pre_revert_backup.session_id != expected_session
    {
        return Err(TurnCheckpointError::JournalOwnershipMismatch(format!(
            "journal session '{}' does not match coordinator session '{expected_session}'",
            journal.session_id
        )));
    }
    validate_identifier(&journal.target_turn_id)
        .map_err(|e| TurnCheckpointError::InvalidIdentifier(e.to_string()))?;
    if journal.target_record.turn_id != journal.target_turn_id {
        return Err(TurnCheckpointError::JournalOwnershipMismatch(format!(
            "journal target_turn_id '{}' does not match target_record.turn_id '{}'",
            journal.target_turn_id, journal.target_record.turn_id
        )));
    }
    let canon_expected =
        fs::canonicalize(expected_worktree).unwrap_or_else(|_| expected_worktree.to_path_buf());
    let canon_target = fs::canonicalize(&journal.target_record.worktree_root)
        .unwrap_or_else(|_| journal.target_record.worktree_root.clone());
    let canon_backup = fs::canonicalize(&journal.pre_revert_backup.worktree_root)
        .unwrap_or_else(|_| journal.pre_revert_backup.worktree_root.clone());
    if canon_target != canon_expected || canon_backup != canon_expected {
        return Err(TurnCheckpointError::JournalOwnershipMismatch(
            "journal checkpoint records do not belong to this coordinator worktree".into(),
        ));
    }
    Ok(())
}

pub(super) fn write_journal_atomic(
    path: &Path,
    journal: &RevertJournal,
) -> Result<(), std::io::Error> {
    ensure_dir_durable(path.parent())?;
    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}-{}-{}.tmp",
        journal.session_id,
        std::process::id(),
        nonce
    );
    let tmp_path = path.with_file_name(tmp_name);
    let bytes =
        serde_json::to_vec_pretty(journal).expect("RevertJournal JSON serialisation is infallible");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp_path, path)?;
    sync_parent_dir(path)?;
    Ok(())
}

pub(super) fn remove_journal_durable(path: &Path) -> Result<(), std::io::Error> {
    match fs::remove_file(path) {
        Ok(()) => sync_parent_dir(path),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn ensure_dir_durable(dir: Option<&Path>) -> Result<(), std::io::Error> {
    let Some(dir) = dir else {
        return Ok(());
    };
    let existed = dir.exists();
    fs::create_dir_all(dir)?;
    if !existed {
        sync_parent_dir(dir)?;
    }
    Ok(())
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(windows)]
fn sync_parent_dir(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}
