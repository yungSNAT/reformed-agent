//! Non-Git content-addressed file snapshot store with confirmation-fingerprinted
//! rollback, automatic pre-rollback undo snapshots and bounded retention GC.

mod capture;
mod restore;
mod retention;
mod store_io;
mod types;
mod walk;

#[cfg(test)]
mod core_tests;
#[cfg(test)]
mod retention_and_gc_tests;
#[cfg(test)]
mod security_and_limits_tests;
#[cfg(test)]
mod store_hardening_tests;

use std::path::{Path, PathBuf};
use std::time::Instant;

use super::diff::CheckpointDiffEntry;
use super::limits::{checked_worktree_path, CheckpointError, CheckpointLimits};

use capture::{
    capture_snapshot_impl, diff_snapshots_impl, list_session_records_impl, StoreContext,
};
use restore::{plan_restore_impl, restore_snapshot_impl};
use retention::{gc_unreferenced_blobs_impl, prune_session_impl};
use store_io::read_manifest_verified;

pub use types::{
    FileSnapshotEntry, FileSnapshotRecord, FileSnapshotRetention, FileSnapshotState, PruneOutcome,
    RestoreOutcome, RestorePlan, SnapshotScope, FILE_SNAPSHOT_REF_PREFIX,
    FILE_SNAPSHOT_SCHEMA_VERSION,
};

/// Content-addressed workspace snapshot store that operates without `.git`.
#[derive(Debug, Clone)]
pub struct FileSnapshotStore {
    workspace_root: PathBuf,
    snapshot_root: PathBuf,
    excluded_dirs: Vec<PathBuf>,
    limits: CheckpointLimits,
    retention: FileSnapshotRetention,
}

struct StoreLock(std::fs::File);

impl Drop for StoreLock {
    fn drop(&mut self) {
        // A forked child can retain a duplicate descriptor until exec.
        let _ = self.0.unlock();
    }
}

impl FileSnapshotStore {
    // Hold across blob staging, manifest publication and retention, even across sessions.
    fn lock_store(&self) -> Result<StoreLock, CheckpointError> {
        store_io::ensure_private_dir(&self.snapshot_root)?;
        let path = self.snapshot_root.join(".store.lock");
        let file = match std::fs::File::create_new(&path) {
            Ok(file) => file,
            Err(err) => store_io::on_collision(err, |collision| {
                super::fs_ops::open_regular_nofollow(&path, ".store.lock")?
                    .ok_or(CheckpointError::Io(collision))
            })?,
        };
        file.try_lock().map_err(std::io::Error::from)?;
        Ok(StoreLock(file))
    }

    /// Creates a snapshot store for `workspace_root` persisting blobs and manifests
    /// under `snapshot_root`.
    #[must_use]
    pub fn new(
        workspace_root: impl Into<PathBuf>,
        snapshot_root: impl Into<PathBuf>,
        limits: CheckpointLimits,
    ) -> Self {
        let retention = FileSnapshotRetention::from_limits(&limits);
        Self {
            workspace_root: workspace_root.into(),
            snapshot_root: snapshot_root.into(),
            excluded_dirs: Vec::new(),
            limits,
            retention,
        }
    }

    /// Adds a directory excluded from workspace enumeration and path validation.
    #[must_use]
    pub fn with_excluded_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.excluded_dirs.push(dir.into());
        self
    }

    /// Overrides the derived retention limits for snapshot count and total bytes.
    #[must_use]
    pub fn with_retention(mut self, retention: FileSnapshotRetention) -> Self {
        self.retention = retention;
        self
    }

    /// Returns the configured workspace root path.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Returns the configured snapshot storage root path.
    #[must_use]
    pub fn snapshot_root(&self) -> &Path {
        &self.snapshot_root
    }

    fn context(&self) -> StoreContext<'_> {
        StoreContext {
            workspace_root: &self.workspace_root,
            snapshot_root: &self.snapshot_root,
            excluded_dirs: &self.excluded_dirs,
            limits: &self.limits,
            retention: self.retention,
        }
    }

    /// Captures a bounded workspace snapshot and prunes old snapshots per retention policy.
    pub fn capture_snapshot(
        &self,
        session_id: &str,
        snapshot_id: &str,
        scope: SnapshotScope,
        explicit_paths: &[PathBuf],
    ) -> Result<FileSnapshotRecord, CheckpointError> {
        self.capture_snapshot_preserving(session_id, snapshot_id, scope, explicit_paths, &[])
    }

    /// Captures a bounded workspace snapshot whilst exempting `preserve_ids` from eviction.
    pub fn capture_snapshot_preserving(
        &self,
        session_id: &str,
        snapshot_id: &str,
        scope: SnapshotScope,
        explicit_paths: &[PathBuf],
        preserve_ids: &[&str],
    ) -> Result<FileSnapshotRecord, CheckpointError> {
        let _lock = self.lock_store()?;
        capture_snapshot_impl(
            &self.context(),
            session_id,
            snapshot_id,
            scope,
            explicit_paths,
            preserve_ids,
        )
    }

    /// Loads and verifies a persisted snapshot manifest for `session_id` and `snapshot_id`.
    pub fn load_snapshot(
        &self,
        session_id: &str,
        snapshot_id: &str,
    ) -> Result<FileSnapshotRecord, CheckpointError> {
        let workspace = checked_worktree_path(&self.workspace_root)?;
        read_manifest_verified(&self.snapshot_root, &workspace, session_id, snapshot_id)
    }

    /// Lists retained snapshot manifests for `session_id` in chronological order.
    pub fn list_snapshots(
        &self,
        session_id: &str,
    ) -> Result<Vec<FileSnapshotRecord>, CheckpointError> {
        list_session_records_impl(&self.context(), session_id)
    }

    /// Computes a deterministic file-level diff between two snapshots in `session_id`.
    pub fn diff_snapshots(
        &self,
        session_id: &str,
        from_snapshot_id: &str,
        to_snapshot_id: &str,
    ) -> Result<Vec<CheckpointDiffEntry>, CheckpointError> {
        diff_snapshots_impl(
            &self.context(),
            session_id,
            from_snapshot_id,
            to_snapshot_id,
        )
    }

    /// Computes a preflighted restore plan and deterministic SHA-256 confirmation fingerprint.
    pub fn plan_restore(
        &self,
        session_id: &str,
        target_snapshot_id: &str,
        restore_paths: Option<&[PathBuf]>,
    ) -> Result<RestorePlan, CheckpointError> {
        plan_restore_impl(
            &self.context(),
            session_id,
            target_snapshot_id,
            restore_paths,
        )
    }

    /// Restores a snapshot after verifying `confirmation_fingerprint` and capturing a
    /// pre-rollback undo snapshot.
    pub fn restore_snapshot(
        &self,
        session_id: &str,
        target_snapshot_id: &str,
        restore_paths: Option<&[PathBuf]>,
        confirmation_fingerprint: &str,
    ) -> Result<RestoreOutcome, CheckpointError> {
        self.restore_snapshot_preserving(
            session_id,
            target_snapshot_id,
            restore_paths,
            confirmation_fingerprint,
            &[],
        )
    }

    /// Restores a snapshot whilst exempting `preserve_ids` from retention eviction.
    pub fn restore_snapshot_preserving(
        &self,
        session_id: &str,
        target_snapshot_id: &str,
        restore_paths: Option<&[PathBuf]>,
        confirmation_fingerprint: &str,
        preserve_ids: &[&str],
    ) -> Result<RestoreOutcome, CheckpointError> {
        let _lock = self.lock_store()?;
        restore_snapshot_impl(
            &self.context(),
            session_id,
            target_snapshot_id,
            restore_paths,
            confirmation_fingerprint,
            preserve_ids,
        )
    }

    /// Evicts oldest non-preserved snapshots beyond retention caps and collects unreferenced blobs.
    pub fn prune_session(
        &self,
        session_id: &str,
        preserve_ids: &[&str],
    ) -> Result<PruneOutcome, CheckpointError> {
        let _lock = self.lock_store()?;
        prune_session_impl(&self.context(), session_id, preserve_ids)
    }

    /// Collects unreferenced content-addressed blobs across all sessions in this store.
    pub fn gc_unreferenced_blobs(&self) -> Result<(usize, u64), CheckpointError> {
        let _lock = self.lock_store()?;
        let deadline = Instant::now() + self.limits.command_timeout;
        gc_unreferenced_blobs_impl(&self.snapshot_root, deadline)
    }
}
