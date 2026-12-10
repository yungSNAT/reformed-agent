//! Per-turn Git checkpoint capture, diff inspection and journalled crash-recoverable
//! coordinated revert (`T3C-1` / PR 10 & PR 11).

use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use hermes_tools::git_checkpoint::{
    capture_checkpoint, diff_checkpoints, list_session_checkpoints, restore_checkpoint,
    validate_identifier, CheckpointDiffEntry, CheckpointError, CheckpointLimits, CheckpointRecord,
};
use serde::{Deserialize, Serialize};

#[cfg(test)]
#[path = "turn_checkpoints_tests.rs"]
mod tests;

/// A recorded per-turn workspace checkpoint paired with the conversation message boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnCheckpointEntry {
    pub turn_id: String,
    pub message_count: usize,
    pub record: CheckpointRecord,
}

/// Crash-recovery state persisted before workspace restore or history truncation begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevertJournalState {
    Pending,
    WorkspaceRestored,
    Completed,
    Aborted,
}

/// Durable journal written atomically to disk to coordinate workspace and history revert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevertJournal {
    pub session_id: String,
    pub target_turn_id: String,
    pub target_message_count: usize,
    pub target_record: CheckpointRecord,
    pub pre_revert_backup: CheckpointRecord,
    pub state: RevertJournalState,
}

/// Result of a completed coordinated revert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertOutcome {
    pub target_turn_id: String,
    pub restored_paths: Vec<String>,
    pub truncated_to_messages: usize,
    pub pre_revert_backup_ref: String,
}

/// Action taken when recovering an interrupted revert journal on startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryAction {
    RolledBackPending { restored_paths: Vec<String> },
    CompletedHistoryTruncation { message_count: usize },
    CleanedStaleJournal,
}

/// Typed errors for turn checkpoint orchestration and coordinated revert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnCheckpointError {
    InvalidIdentifier(String),
    DuplicateTurn(String),
    NonMonotonicHistory { last: usize, attempted: usize },
    UnknownTurn(String),
    ActiveToolCalls(usize),
    UnresolvedJournal(PathBuf),
    JournalIo(String),
    Checkpoint(String),
    HistoryTruncationFailed(String),
}

impl fmt::Display for TurnCheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(m) => write!(f, "invalid checkpoint identifier: {m}"),
            Self::DuplicateTurn(id) => write!(f, "checkpoint already recorded for turn '{id}'"),
            Self::NonMonotonicHistory { last, attempted } => write!(
                f,
                "turn message_count {attempted} precedes previous checkpoint boundary {last}"
            ),
            Self::UnknownTurn(id) => write!(f, "no recorded checkpoint for turn '{id}'"),
            Self::ActiveToolCalls(n) => {
                write!(f, "cannot revert while {n} tool call(s) are still active")
            }
            Self::UnresolvedJournal(p) => write!(
                f,
                "unresolved revert journal at {}; run crash recovery first",
                p.display()
            ),
            Self::JournalIo(m) => write!(f, "revert journal I/O failure: {m}"),
            Self::Checkpoint(m) => write!(f, "git checkpoint failure: {m}"),
            Self::HistoryTruncationFailed(m) => {
                write!(f, "workspace restored but history truncation failed: {m}")
            }
        }
    }
}

impl std::error::Error for TurnCheckpointError {}

impl From<CheckpointError> for TurnCheckpointError {
    fn from(err: CheckpointError) -> Self {
        Self::Checkpoint(err.to_string())
    }
}

impl From<std::io::Error> for TurnCheckpointError {
    fn from(err: std::io::Error) -> Self {
        Self::JournalIo(err.to_string())
    }
}

/// Coordinates per-turn Git checkpoints and crash-recoverable workspace + history reverts.
pub struct TurnCheckpointCoordinator {
    worktree_root: PathBuf,
    journal_dir: PathBuf,
    session_id: String,
    limits: CheckpointLimits,
    entries: Vec<TurnCheckpointEntry>,
}

impl TurnCheckpointCoordinator {
    /// Creates a new coordinator after validating `session_id`.
    pub fn new(
        worktree_root: impl Into<PathBuf>,
        journal_dir: impl Into<PathBuf>,
        session_id: impl Into<String>,
        limits: CheckpointLimits,
    ) -> Result<Self, TurnCheckpointError> {
        let session_id = session_id.into();
        validate_identifier(&session_id)
            .map_err(|e| TurnCheckpointError::InvalidIdentifier(e.to_string()))?;
        Ok(Self {
            worktree_root: worktree_root.into(),
            journal_dir: journal_dir.into(),
            session_id,
            limits,
            entries: Vec::new(),
        })
    }

    #[must_use]
    pub fn entries(&self) -> &[TurnCheckpointEntry] {
        &self.entries
    }

    #[must_use]
    pub fn journal_path(&self) -> PathBuf {
        self.journal_dir
            .join(format!("{}-revert.json", self.session_id))
    }

    /// Captures and records a bounded Git checkpoint at the boundary of `turn_id`.
    pub fn capture_turn_checkpoint(
        &mut self,
        turn_id: &str,
        message_count: usize,
        explicit_paths: &[PathBuf],
    ) -> Result<&TurnCheckpointEntry, TurnCheckpointError> {
        validate_identifier(turn_id)
            .map_err(|e| TurnCheckpointError::InvalidIdentifier(e.to_string()))?;
        if self.entries.iter().any(|e| e.turn_id == turn_id) {
            return Err(TurnCheckpointError::DuplicateTurn(turn_id.to_owned()));
        }
        if let Some(last) = self.entries.last() {
            if message_count < last.message_count {
                return Err(TurnCheckpointError::NonMonotonicHistory {
                    last: last.message_count,
                    attempted: message_count,
                });
            }
        }
        let record = capture_checkpoint(
            &self.worktree_root,
            &self.session_id,
            turn_id,
            explicit_paths,
            &self.limits,
        )?;
        self.entries.push(TurnCheckpointEntry {
            turn_id: turn_id.to_owned(),
            message_count,
            record,
        });
        Ok(self.entries.last().expect("entry was just pushed"))
    }

    /// Lists hidden checkpoint refs persisted in the repository for this session.
    pub fn list_persisted_refs(&self) -> Result<Vec<String>, TurnCheckpointError> {
        Ok(list_session_checkpoints(
            &self.worktree_root,
            &self.session_id,
            &self.limits,
        )?)
    }

    /// Computes the file-level diff between two recorded turns.
    pub fn diff_turns(
        &self,
        from_turn_id: &str,
        to_turn_id: &str,
    ) -> Result<Vec<CheckpointDiffEntry>, TurnCheckpointError> {
        let from = self
            .entries
            .iter()
            .find(|e| e.turn_id == from_turn_id)
            .ok_or_else(|| TurnCheckpointError::UnknownTurn(from_turn_id.to_owned()))?;
        let to = self
            .entries
            .iter()
            .find(|e| e.turn_id == to_turn_id)
            .ok_or_else(|| TurnCheckpointError::UnknownTurn(to_turn_id.to_owned()))?;
        Ok(diff_checkpoints(
            &self.worktree_root,
            &from.record.ref_name,
            &to.record.ref_name,
            &self.limits,
        )?)
    }

    /// Performs a journalled, crash-recoverable revert of workspace files and conversation history.
    pub fn revert_to_turn<F>(
        &mut self,
        target_turn_id: &str,
        active_tool_calls: usize,
        expected_current_tree_oid: Option<&str>,
        restore_paths: Option<&[PathBuf]>,
        mut truncate_history: F,
    ) -> Result<RevertOutcome, TurnCheckpointError>
    where
        F: FnMut(usize) -> Result<(), String>,
    {
        if active_tool_calls > 0 {
            return Err(TurnCheckpointError::ActiveToolCalls(active_tool_calls));
        }
        let journal_path = self.journal_path();
        if journal_path.exists() {
            return Err(TurnCheckpointError::UnresolvedJournal(journal_path));
        }
        let target_idx = self
            .entries
            .iter()
            .position(|e| e.turn_id == target_turn_id)
            .ok_or_else(|| TurnCheckpointError::UnknownTurn(target_turn_id.to_owned()))?;
        let target = self.entries[target_idx].clone();

        let backup_turn_id = format!("pre-revert-{target_turn_id}");
        let backup = capture_checkpoint(
            &self.worktree_root,
            &self.session_id,
            &backup_turn_id,
            &[],
            &self.limits,
        )?;

        let mut journal = RevertJournal {
            session_id: self.session_id.clone(),
            target_turn_id: target.turn_id.clone(),
            target_message_count: target.message_count,
            target_record: target.record.clone(),
            pre_revert_backup: backup.clone(),
            state: RevertJournalState::Pending,
        };
        write_journal_atomic(&journal_path, &journal)?;

        let computed_paths: Option<Vec<PathBuf>> = match restore_paths {
            Some(custom) => Some(custom.to_vec()),
            None => Some(compute_revert_paths(
                &self.worktree_root,
                &target.record,
                &backup,
                &self.limits,
            )?),
        };
        let restored_paths = match restore_checkpoint(
            &self.worktree_root,
            &target.record,
            expected_current_tree_oid,
            computed_paths.as_deref(),
            &self.limits,
        ) {
            Ok(paths) => paths,
            Err(err) => {
                let _ = fs::remove_file(&journal_path);
                return Err(TurnCheckpointError::from(err));
            }
        };

        journal.state = RevertJournalState::WorkspaceRestored;
        write_journal_atomic(&journal_path, &journal)?;

        if let Err(err) = truncate_history(target.message_count) {
            return Err(TurnCheckpointError::HistoryTruncationFailed(err));
        }

        self.entries.truncate(target_idx + 1);
        journal.state = RevertJournalState::Completed;
        write_journal_atomic(&journal_path, &journal)?;
        let _ = fs::remove_file(&journal_path);

        Ok(RevertOutcome {
            target_turn_id: target.turn_id,
            restored_paths,
            truncated_to_messages: target.message_count,
            pre_revert_backup_ref: backup.ref_name,
        })
    }

    /// Recovers from an interrupted revert journal left behind by a crash or failed truncation.
    pub fn recover_interrupted_revert<F>(
        &mut self,
        mut truncate_history: F,
    ) -> Result<Option<RecoveryAction>, TurnCheckpointError>
    where
        F: FnMut(usize) -> Result<(), String>,
    {
        let journal_path = self.journal_path();
        if !journal_path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&journal_path)?;
        let journal: RevertJournal = serde_json::from_str(&raw)
            .map_err(|e| TurnCheckpointError::JournalIo(e.to_string()))?;

        match journal.state {
            RevertJournalState::Pending => {
                let rollback_paths = compute_revert_paths(
                    &self.worktree_root,
                    &journal.pre_revert_backup,
                    &journal.target_record,
                    &self.limits,
                )?;
                let restored_paths = restore_checkpoint(
                    &self.worktree_root,
                    &journal.pre_revert_backup,
                    None,
                    Some(&rollback_paths),
                    &self.limits,
                )?;
                let _ = fs::remove_file(&journal_path);
                Ok(Some(RecoveryAction::RolledBackPending { restored_paths }))
            }
            RevertJournalState::WorkspaceRestored => {
                truncate_history(journal.target_message_count)
                    .map_err(TurnCheckpointError::HistoryTruncationFailed)?;
                let _ = fs::remove_file(&journal_path);
                Ok(Some(RecoveryAction::CompletedHistoryTruncation {
                    message_count: journal.target_message_count,
                }))
            }
            RevertJournalState::Completed | RevertJournalState::Aborted => {
                let _ = fs::remove_file(&journal_path);
                Ok(Some(RecoveryAction::CleanedStaleJournal))
            }
        }
    }
}

fn compute_revert_paths(
    worktree_root: &Path,
    target: &CheckpointRecord,
    current: &CheckpointRecord,
    limits: &CheckpointLimits,
) -> Result<Vec<PathBuf>, TurnCheckpointError> {
    let mut paths = std::collections::BTreeSet::new();
    for p in &target.captured_paths {
        paths.insert(p.clone());
    }
    for entry in diff_checkpoints(worktree_root, &target.ref_name, &current.ref_name, limits)? {
        paths.insert(entry.path);
    }
    Ok(paths.into_iter().map(PathBuf::from).collect())
}

fn write_journal_atomic(path: &Path, journal: &RevertJournal) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("json.tmp");
    let bytes =
        serde_json::to_vec_pretty(journal).expect("RevertJournal JSON serialisation is infallible");
    let mut file = File::create(&tmp_path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&tmp_path, path)?;
    Ok(())
}
