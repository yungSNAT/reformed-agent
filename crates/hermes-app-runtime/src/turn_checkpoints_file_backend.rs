//! Non-Git file-snapshot fallback backend for [`TurnCheckpointCoordinator`].
//!
//! When a workspace is not inside a Git repository (or when opted in via
//! [`TurnCheckpointCoordinator::new_file_snapshot`]), per-turn checkpoints,
//! diffs, confirmed reverts and crash-recoverable `Pending` rollbacks run on
//! [`FileSnapshotStore`] whilst preserving the existing locking, journal and
//! history-truncation contracts.

use std::collections::BTreeSet;
use std::path::PathBuf;

use hermes_tools::git_checkpoint::{
    capture_checkpoint_preserving, diff_checkpoints, list_session_checkpoints,
    prune_session_checkpoints, restore_checkpoint, rollback_pending_checkpoint,
    CheckpointDiffEntry, CheckpointError, CheckpointLimits, CheckpointRecord, FileSnapshotRecord,
    FileSnapshotStore, RestorePlan, SnapshotScope, FILE_SNAPSHOT_REF_PREFIX,
};

use super::journal::TurnCheckpointError;
use super::{RevertJournal, RevertOutcome, TurnCheckpointCoordinator, TurnCheckpointEntry};

/// Active checkpoint storage backend for a [`TurnCheckpointCoordinator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointBackendKind {
    Git,
    FileSnapshot,
}

/// Optional pre-mutation drift and confirmation guards for workspace revert.
pub(super) struct RevertGuard<'a> {
    pub(super) expected_current_tree_oid: Option<&'a str>,
    pub(super) confirmation_fingerprint: Option<&'a str>,
}

/// Returns `true` when `record` was produced by the non-Git file-snapshot backend.
#[must_use]
pub(super) fn is_file_snapshot_record(record: &CheckpointRecord) -> bool {
    record
        .ref_name
        .strip_prefix(FILE_SNAPSHOT_REF_PREFIX)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn snapshot_id_from_ref<'a>(ref_name: &'a str, session_id: &str) -> Option<&'a str> {
    ref_name
        .strip_prefix(FILE_SNAPSHOT_REF_PREFIX)
        .and_then(|rest| rest.strip_prefix('/'))
        .and_then(|rest| rest.strip_prefix(session_id))
        .and_then(|rest| rest.strip_prefix('/'))
}

fn snapshot_to_checkpoint_record(
    snapshot: FileSnapshotRecord,
    snapshot_root: PathBuf,
) -> CheckpointRecord {
    let ref_name = snapshot.ref_name();
    let captured_paths = snapshot.entries.into_iter().map(|e| e.path).collect();
    CheckpointRecord {
        repo_common_dir: snapshot_root,
        worktree_root: snapshot.workspace_root,
        session_id: snapshot.session_id,
        turn_id: snapshot.snapshot_id,
        ref_name,
        commit_oid: snapshot.tree_digest.clone(),
        tree_oid: snapshot.tree_digest,
        head_oid: None,
        captured_paths,
        total_bytes: snapshot.total_bytes,
        complete: snapshot.complete,
    }
}

fn dedup_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    paths
        .iter()
        .filter(|p| seen.insert((*p).clone()))
        .cloned()
        .collect()
}

fn verify_expected_tree_digest(
    store: &FileSnapshotStore,
    session_id: &str,
    drift_scope: Option<&[PathBuf]>,
    expected_tree_oid: &str,
) -> Result<(), CheckpointError> {
    let snapshots = store.list_snapshots(session_id)?;
    let Some(expected_snap) = snapshots
        .iter()
        .find(|snap| snap.tree_digest == expected_tree_oid)
    else {
        return Err(CheckpointError::WorkspaceDiverged);
    };
    let drift_plan = store.plan_restore(session_id, &expected_snap.snapshot_id, drift_scope)?;
    if !drift_plan.changes.is_empty() {
        return Err(CheckpointError::WorkspaceDiverged);
    }
    Ok(())
}

fn load_verified_snapshot(
    store: &FileSnapshotStore,
    record: &CheckpointRecord,
) -> Result<FileSnapshotRecord, CheckpointError> {
    let snap = store.load_snapshot(&record.session_id, &record.turn_id)?;
    if snap.tree_digest != record.tree_oid {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "snapshot '{}' tree_digest does not match journal record",
            record.turn_id
        )));
    }
    Ok(snap)
}

fn collect_preserve_ids<'a>(entries: &'a [TurnCheckpointEntry], extra: &'a str) -> Vec<&'a str> {
    let mut ids: Vec<&str> = entries.iter().map(|e| e.record.turn_id.as_str()).collect();
    ids.push(extra);
    ids
}

fn combine_outcome_paths(restored: Vec<String>, deleted: Vec<String>) -> Vec<String> {
    let mut merged: BTreeSet<String> = restored.into_iter().collect();
    merged.extend(deleted);
    merged.into_iter().collect()
}

fn check_pending_divergence(
    backup_changes: &[CheckpointDiffEntry],
    target_changes: &[CheckpointDiffEntry],
) -> Result<(), CheckpointError> {
    let target_diff: BTreeSet<&str> = target_changes.iter().map(|c| c.path.as_str()).collect();
    if backup_changes
        .iter()
        .any(|c| target_diff.contains(c.path.as_str()))
    {
        return Err(CheckpointError::WorkspaceDiverged);
    }
    Ok(())
}

fn resolve_pending_rollback_target(
    store: &FileSnapshotStore,
    session_id: &str,
    journal: &RevertJournal,
    dedup: &[PathBuf],
) -> Result<Option<(String, String)>, CheckpointError> {
    let backup = load_verified_snapshot(store, &journal.pre_revert_backup)?;
    let target = load_verified_snapshot(store, &journal.target_record)?;
    let backup_plan = store.plan_restore(session_id, &backup.snapshot_id, Some(dedup))?;
    let target_plan = store.plan_restore(session_id, &target.snapshot_id, Some(dedup))?;
    check_pending_divergence(&backup_plan.changes, &target_plan.changes)?;
    if backup_plan.changes.is_empty() {
        return Ok(None);
    }
    Ok(Some((
        backup.snapshot_id,
        backup_plan.confirmation_fingerprint,
    )))
}

impl TurnCheckpointCoordinator {
    /// Creates a coordinator explicitly pinned to the non-Git file-snapshot backend.
    pub fn new_file_snapshot(
        worktree_root: impl Into<PathBuf>,
        journal_dir: impl Into<PathBuf>,
        session_id: impl Into<String>,
        limits: CheckpointLimits,
    ) -> Result<Self, TurnCheckpointError> {
        let mut coord = Self::new(worktree_root, journal_dir, session_id, limits)?;
        coord.force_file_backend = true;
        Ok(coord)
    }

    /// Returns the dedicated directory holding non-Git file snapshot blobs and manifests.
    #[must_use]
    pub fn snapshot_store_dir(&self) -> PathBuf {
        self.journal_dir.join("file-snapshots")
    }

    /// Reports which checkpoint backend this coordinator will use for the workspace.
    #[must_use]
    pub fn active_backend(&self) -> CheckpointBackendKind {
        if self.uses_file_backend() {
            return CheckpointBackendKind::FileSnapshot;
        }
        if self.has_git_entries() {
            return CheckpointBackendKind::Git;
        }
        match list_session_checkpoints(&self.worktree_root, &self.session_id, &self.limits) {
            Err(CheckpointError::NotAGitRepo) => CheckpointBackendKind::FileSnapshot,
            _ => CheckpointBackendKind::Git,
        }
    }

    /// Computes a deterministic restore plan and confirmation fingerprint for a
    /// non-Git file-snapshot turn before calling [`Self::revert_to_turn_confirmed`].
    pub fn plan_file_snapshot_revert(
        &self,
        target_turn_id: &str,
        restore_paths: Option<&[PathBuf]>,
    ) -> Result<RestorePlan, TurnCheckpointError> {
        let target = self
            .entries
            .iter()
            .find(|e| e.turn_id == target_turn_id)
            .ok_or_else(|| TurnCheckpointError::UnknownTurn(target_turn_id.to_owned()))?;
        if !is_file_snapshot_record(&target.record) {
            return Err(TurnCheckpointError::Checkpoint(
                "target turn is not backed by non-Git file snapshots".into(),
            ));
        }
        Ok(self.file_snapshot_store().plan_restore(
            &self.session_id,
            &target.record.turn_id,
            restore_paths,
        )?)
    }

    /// Reverts a non-Git file-snapshot turn only if the current workspace matches
    /// the caller's precomputed `confirmation_fingerprint`.
    pub fn revert_to_turn_confirmed<F>(
        &mut self,
        target_turn_id: &str,
        active_tool_calls: usize,
        confirmation_fingerprint: &str,
        restore_paths: Option<&[PathBuf]>,
        truncate_history: F,
    ) -> Result<RevertOutcome, TurnCheckpointError>
    where
        F: FnMut(usize) -> Result<(), String>,
    {
        let guard = RevertGuard {
            expected_current_tree_oid: None,
            confirmation_fingerprint: Some(confirmation_fingerprint),
        };
        self.revert_to_turn_inner(
            target_turn_id,
            active_tool_calls,
            guard,
            restore_paths,
            truncate_history,
            None,
        )
    }

    pub(super) fn file_snapshot_store(&self) -> FileSnapshotStore {
        FileSnapshotStore::new(&self.worktree_root, self.snapshot_store_dir(), self.limits)
            .with_excluded_dir(&self.journal_dir)
    }

    fn uses_file_backend(&self) -> bool {
        self.force_file_backend
            || self
                .entries
                .iter()
                .any(|e| is_file_snapshot_record(&e.record))
    }

    fn has_git_entries(&self) -> bool {
        self.entries
            .iter()
            .any(|e| !is_file_snapshot_record(&e.record))
    }

    fn preserve_snapshot_ids<'a>(&self, refs: &[&'a str]) -> Vec<&'a str> {
        refs.iter()
            .filter_map(|r| snapshot_id_from_ref(r, &self.session_id))
            .collect()
    }

    fn capture_file_record(
        &self,
        turn_id: &str,
        explicit_paths: &[PathBuf],
        preserve_refs: &[&str],
    ) -> Result<CheckpointRecord, TurnCheckpointError> {
        let store = self.file_snapshot_store();
        let preserve_ids = self.preserve_snapshot_ids(preserve_refs);
        let snap = store.capture_snapshot_preserving(
            &self.session_id,
            turn_id,
            SnapshotScope::Workspace,
            explicit_paths,
            &preserve_ids,
        )?;
        Ok(snapshot_to_checkpoint_record(
            snap,
            self.snapshot_store_dir(),
        ))
    }

    pub(super) fn capture_backend_record(
        &self,
        turn_id: &str,
        explicit_paths: &[PathBuf],
        preserve_refs: &[&str],
    ) -> Result<CheckpointRecord, TurnCheckpointError> {
        if self.uses_file_backend() {
            return self.capture_file_record(turn_id, explicit_paths, preserve_refs);
        }
        match capture_checkpoint_preserving(
            &self.worktree_root,
            &self.session_id,
            turn_id,
            explicit_paths,
            &self.limits,
            preserve_refs,
        ) {
            Ok(record) => Ok(record),
            Err(CheckpointError::NotAGitRepo) if !self.has_git_entries() => {
                self.capture_file_record(turn_id, explicit_paths, preserve_refs)
            }
            Err(err) => Err(err.into()),
        }
    }

    pub(super) fn preflight_revert_guard(
        &self,
        target: &CheckpointRecord,
        guard: &RevertGuard<'_>,
        restore_paths: Option<&[PathBuf]>,
    ) -> Result<(), TurnCheckpointError> {
        let Some(expected_fp) = guard.confirmation_fingerprint else {
            return Ok(());
        };
        if !is_file_snapshot_record(target) {
            return Err(TurnCheckpointError::Checkpoint(
                "confirmed fingerprint revert requires a file-snapshot turn".into(),
            ));
        }
        let plan = self.file_snapshot_store().plan_restore(
            &self.session_id,
            &target.turn_id,
            restore_paths,
        )?;
        if plan.confirmation_fingerprint != expected_fp {
            return Err(CheckpointError::WorkspaceDiverged.into());
        }
        Ok(())
    }

    pub(super) fn capture_revert_backup(
        &self,
        target: &CheckpointRecord,
        backup_turn_id: &str,
        backup_explicit: &[PathBuf],
        preserve_refs: &[&str],
    ) -> Result<CheckpointRecord, TurnCheckpointError> {
        if is_file_snapshot_record(target) {
            return self.capture_file_record(backup_turn_id, &[], preserve_refs);
        }
        Ok(capture_checkpoint_preserving(
            &self.worktree_root,
            &self.session_id,
            backup_turn_id,
            backup_explicit,
            &self.limits,
            preserve_refs,
        )?)
    }

    pub(super) fn prune_backend_records(&self, retained_refs: &[&str]) {
        if self.uses_file_backend() {
            let preserve_ids = self.preserve_snapshot_ids(retained_refs);
            let _ = self
                .file_snapshot_store()
                .prune_session(&self.session_id, &preserve_ids);
        } else {
            let _ = prune_session_checkpoints(
                &self.worktree_root,
                &self.session_id,
                retained_refs,
                &self.limits,
            );
        }
    }

    fn list_file_refs(&self) -> Result<Vec<String>, TurnCheckpointError> {
        let snaps = self
            .file_snapshot_store()
            .list_snapshots(&self.session_id)?;
        Ok(snaps.into_iter().map(|s| s.ref_name()).collect())
    }

    pub(super) fn list_backend_refs(&self) -> Result<Vec<String>, TurnCheckpointError> {
        if self.uses_file_backend() {
            return self.list_file_refs();
        }
        match list_session_checkpoints(&self.worktree_root, &self.session_id, &self.limits) {
            Ok(refs) => Ok(refs),
            Err(CheckpointError::NotAGitRepo) if !self.has_git_entries() => self.list_file_refs(),
            Err(err) => Err(err.into()),
        }
    }

    pub(super) fn diff_backend_records(
        &self,
        from: &CheckpointRecord,
        to: &CheckpointRecord,
    ) -> Result<Vec<CheckpointDiffEntry>, TurnCheckpointError> {
        match (is_file_snapshot_record(from), is_file_snapshot_record(to)) {
            (true, true) => Ok(self.file_snapshot_store().diff_snapshots(
                &self.session_id,
                &from.turn_id,
                &to.turn_id,
            )?),
            (false, false) => Ok(diff_checkpoints(
                &self.worktree_root,
                &from.ref_name,
                &to.ref_name,
                &self.limits,
            )?),
            _ => Err(TurnCheckpointError::JournalOwnershipMismatch(
                "cannot diff checkpoints across mixed Git and file-snapshot backends".into(),
            )),
        }
    }

    pub(super) fn compute_backend_revert_paths(
        &self,
        target: &CheckpointRecord,
        backup: &CheckpointRecord,
        extra_paths: &BTreeSet<String>,
    ) -> Result<Vec<PathBuf>, TurnCheckpointError> {
        if !is_file_snapshot_record(target) {
            return super::journal::compute_revert_paths(
                &self.worktree_root,
                target,
                backup,
                extra_paths,
                &self.limits,
            );
        }
        let mut paths = BTreeSet::new();
        for p in &target.captured_paths {
            paths.insert(p.clone());
        }
        for p in extra_paths {
            paths.insert(p.clone());
        }
        for entry in self.diff_backend_records(target, backup)? {
            paths.insert(entry.path);
        }
        Ok(paths.into_iter().map(PathBuf::from).collect())
    }

    pub(super) fn restore_backend_record(
        &self,
        target: &CheckpointRecord,
        backup_turn_id: &str,
        guard: &RevertGuard<'_>,
        has_explicit_restore_paths: bool,
        effective_paths: &[PathBuf],
    ) -> Result<Vec<String>, CheckpointError> {
        if !is_file_snapshot_record(target) {
            return restore_checkpoint(
                &self.worktree_root,
                target,
                guard.expected_current_tree_oid,
                Some(effective_paths),
                &self.limits,
            );
        }
        let store = self.file_snapshot_store();
        let explicit_scope = has_explicit_restore_paths.then_some(effective_paths);
        if let Some(expected) = guard.expected_current_tree_oid {
            verify_expected_tree_digest(&store, &self.session_id, explicit_scope, expected)?;
        }
        let preserve_ids = collect_preserve_ids(&self.entries, backup_turn_id);
        let (restore_scope, fingerprint) = match guard.confirmation_fingerprint {
            Some(fp) => (explicit_scope, fp.to_owned()),
            None => (
                Some(effective_paths),
                store
                    .plan_restore(&self.session_id, &target.turn_id, Some(effective_paths))?
                    .confirmation_fingerprint,
            ),
        };
        let outcome = store.restore_snapshot_preserving(
            &self.session_id,
            &target.turn_id,
            restore_scope,
            &fingerprint,
            &preserve_ids,
        )?;
        Ok(combine_outcome_paths(
            outcome.restored_paths,
            outcome.deleted_paths,
        ))
    }

    pub(super) fn rollback_pending_backend(
        &self,
        journal: &RevertJournal,
        persisted_entries: &[TurnCheckpointEntry],
    ) -> Result<Vec<String>, TurnCheckpointError> {
        if !is_file_snapshot_record(&journal.pre_revert_backup) {
            return Ok(rollback_pending_checkpoint(
                &self.worktree_root,
                &journal.pre_revert_backup,
                &journal.target_record,
                &journal.effective_paths,
                &self.limits,
            )?);
        }
        Ok(self.rollback_pending_file_snapshot(journal, persisted_entries)?)
    }

    fn rollback_pending_file_snapshot(
        &self,
        journal: &RevertJournal,
        persisted_entries: &[TurnCheckpointEntry],
    ) -> Result<Vec<String>, CheckpointError> {
        if journal.effective_paths.len() > self.limits.max_files {
            return Err(CheckpointError::BudgetExceeded {
                detail: format!(
                    "{} rollback paths exceeds max_files {}",
                    journal.effective_paths.len(),
                    self.limits.max_files
                ),
            });
        }
        let store = self.file_snapshot_store();
        let dedup = dedup_paths(&journal.effective_paths);
        let Some((backup_id, fingerprint)) =
            resolve_pending_rollback_target(&store, &self.session_id, journal, &dedup)?
        else {
            return Ok(Vec::new());
        };
        let preserve_ids =
            collect_preserve_ids(persisted_entries, journal.target_record.turn_id.as_str());
        let outcome = store.restore_snapshot_preserving(
            &self.session_id,
            &backup_id,
            Some(&dedup),
            &fingerprint,
            &preserve_ids,
        )?;
        Ok(combine_outcome_paths(
            outcome.restored_paths,
            outcome.deleted_paths,
        ))
    }
}
