//! Crash-durable journal persistence, session locking and ownership validation.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_tools::git_checkpoint::validate_identifier;

use super::{RevertJournal, TurnCheckpointError};

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

pub(super) struct SessionLockGuard {
    path: PathBuf,
}

impl SessionLockGuard {
    pub(super) fn acquire(path: PathBuf) -> Result<Self, TurnCheckpointError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::AlreadyExists {
                    TurnCheckpointError::OperationInProgress(path.clone())
                } else {
                    TurnCheckpointError::JournalIo(err.to_string())
                }
            })?;
        Ok(Self { path })
    }
}

impl Drop for SessionLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub(super) fn validate_journal_ownership(
    expected_session: &str,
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
    if journal.target_record.worktree_root != journal.pre_revert_backup.worktree_root {
        return Err(TurnCheckpointError::JournalOwnershipMismatch(
            "journal target and backup belong to different worktrees".into(),
        ));
    }
    Ok(())
}

pub(super) fn write_journal_atomic(
    path: &Path,
    journal: &RevertJournal,
) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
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
