// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use hermes_core::errors::GatewayError;
use hermes_core::sync::MutexExt;

pub(super) type TtlScanSpec = (
    u64,
    SystemTime,
    fn(&Metadata) -> std::io::Result<SystemTime>,
);

#[derive(Clone, Default)]
pub(super) struct DirFingerprint {
    top_level_entries: HashSet<OsString>,
    dir_mtimes: HashMap<PathBuf, Option<SystemTime>>,
}

#[derive(Default)]
pub(super) struct WalkStats {
    pub(super) removed_files: u64,
    pub(super) remaining_bytes: u64,
    pub(super) fingerprint: DirFingerprint,
}

pub(super) fn cache_err<E: std::fmt::Display>(
    context: &str,
) -> impl FnOnce(E) -> GatewayError + '_ {
    move |e| GatewayError::ConnectionFailed(format!("{context}: {e}"))
}

pub(super) fn dir_mtime(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path)
        .ok()
        .and_then(|meta| meta.modified().ok())
}

pub(super) fn account_scanned_file(
    path: &Path,
    metadata: Option<Metadata>,
    ttl: Option<TtlScanSpec>,
    stats: &mut WalkStats,
) {
    let Some(metadata) = metadata else {
        return;
    };
    let expired = ttl.is_some_and(|(ttl_seconds, now, modified_of)| {
        modified_of(&metadata).is_ok_and(|modified| {
            now.duration_since(modified).unwrap_or_default().as_secs() > ttl_seconds
        })
    });
    if expired && std::fs::remove_file(path).is_ok() {
        stats.removed_files += 1;
    } else {
        stats.remaining_bytes = stats.remaining_bytes.saturating_add(metadata.len());
    }
}

pub(super) fn scan_dir_sync(
    root: &Path,
    ttl: Option<TtlScanSpec>,
    exclude: &HashSet<PathBuf>,
) -> Result<WalkStats, GatewayError> {
    let mut stack = vec![root.to_path_buf()];
    let mut stats = WalkStats::default();

    while let Some(dir) = stack.pop() {
        let is_root = dir == root;
        let entries = std::fs::read_dir(&dir).map_err(|e| {
            GatewayError::ConnectionFailed(format!("Failed to read directory {:?}: {}", dir, e))
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(cache_err("Failed to read directory entry"))?;
            if is_root {
                stats
                    .fingerprint
                    .top_level_entries
                    .insert(entry.file_name());
            }
            match entry.file_type() {
                Ok(file_type) if file_type.is_dir() => stack.push(entry.path()),
                Ok(file_type) if file_type.is_file() => {
                    let path = entry.path();
                    if !exclude.contains(&path) {
                        account_scanned_file(&path, entry.metadata().ok(), ttl, &mut stats);
                    }
                }
                _ => {}
            }
        }
        stats
            .fingerprint
            .dir_mtimes
            .insert(dir.clone(), dir_mtime(&dir));
    }

    Ok(stats)
}

pub(super) async fn scan_dir_async(
    root: PathBuf,
    ttl: Option<TtlScanSpec>,
    exclude: HashSet<PathBuf>,
) -> Result<WalkStats, GatewayError> {
    tokio::task::spawn_blocking(move || scan_dir_sync(&root, ttl, &exclude))
        .await
        .map_err(cache_err("Cache directory scan task failed"))?
}

pub(super) fn fingerprint_matches_sync(root: &Path, fp: &DirFingerprint) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    let mut top_count = 0usize;
    for entry in entries.flatten() {
        if !fp.top_level_entries.contains(&entry.file_name()) {
            return false;
        }
        top_count += 1;
    }
    top_count == fp.top_level_entries.len()
        && fp
            .dir_mtimes
            .iter()
            .all(|(dir, expected)| dir_mtime(dir) == *expected)
}

#[derive(Default)]
pub(super) struct SizeState {
    pub(super) committed_bytes: u64,
    pub(super) in_flight_bytes: u64,
    pub(super) initialized: bool,
    pub(super) recount_epoch: u64,
    pub(super) cleanup_epoch: u64,
    pub(super) active_temp_files: HashSet<PathBuf>,
    pub(super) fingerprint: DirFingerprint,
}

impl SizeState {
    fn total_bytes(&self) -> u64 {
        self.committed_bytes.saturating_add(self.in_flight_bytes)
    }
}

pub(super) struct CacheSizeTracker {
    pub(super) state: Arc<Mutex<SizeState>>,
    /// Shared by fingerprint checks; held exclusively by scans and disk
    /// mutations so scans and external-write checks never race with commits.
    pub(super) io_lock: tokio::sync::RwLock<()>,
}

impl CacheSizeTracker {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(SizeState::default())),
            io_lock: tokio::sync::RwLock::new(()),
        })
    }

    pub(super) fn is_initialized(&self) -> bool {
        self.state.lock_or_recover().initialized
    }

    fn current_total(&self) -> u64 {
        self.state.lock_or_recover().total_bytes()
    }

    pub(super) fn snapshot_active_temp_files(&self) -> HashSet<PathBuf> {
        self.state.lock_or_recover().active_temp_files.clone()
    }

    fn epoch(&self, want_cleanup: bool) -> u64 {
        let state = self.state.lock_or_recover();
        if want_cleanup {
            state.cleanup_epoch
        } else {
            state.recount_epoch
        }
    }

    pub(super) fn apply_scan(&self, stats: WalkStats, did_cleanup: bool) {
        let mut state = self.state.lock_or_recover();
        state.committed_bytes = stats.remaining_bytes;
        state.fingerprint = stats.fingerprint;
        state.initialized = true;
        state.recount_epoch = state.recount_epoch.wrapping_add(1);
        if did_cleanup {
            state.cleanup_epoch = state.cleanup_epoch.wrapping_add(1);
        }
    }

    pub(super) fn record_own_dir_mutation(
        &self,
        cache_dir: &Path,
        dest_dir: &Path,
        root_before: Option<SystemTime>,
        dest_before: Option<SystemTime>,
    ) {
        let mut state = self.state.lock_or_recover();
        if dest_before.is_some() {
            if state.fingerprint.dir_mtimes.get(dest_dir) == Some(&dest_before) {
                state
                    .fingerprint
                    .dir_mtimes
                    .insert(dest_dir.to_path_buf(), dir_mtime(dest_dir));
            }
            return;
        }
        if state.fingerprint.dir_mtimes.get(cache_dir) == Some(&root_before) {
            state
                .fingerprint
                .dir_mtimes
                .insert(cache_dir.to_path_buf(), dir_mtime(cache_dir));
            state
                .fingerprint
                .dir_mtimes
                .insert(dest_dir.to_path_buf(), dir_mtime(dest_dir));
            if let Some(first) = dest_dir
                .strip_prefix(cache_dir)
                .ok()
                .and_then(|rel| rel.components().next())
            {
                state
                    .fingerprint
                    .top_level_entries
                    .insert(first.as_os_str().to_os_string());
            }
        }
    }

    pub(super) fn record_commit_unreserved(&self, added: u64) {
        let mut state = self.state.lock_or_recover();
        if state.initialized {
            state.committed_bytes = state.committed_bytes.saturating_add(added);
        }
    }

    pub(super) fn record_removed(&self, removed: u64) {
        let mut state = self.state.lock_or_recover();
        if state.initialized {
            state.committed_bytes = state.committed_bytes.saturating_sub(removed);
        }
    }

    pub(super) fn new_empty_reservation(self: &Arc<Self>) -> SizeReservation {
        SizeReservation {
            tracker: Arc::clone(self),
            reserved: 0,
            recounted: false,
        }
    }

    pub(super) fn try_reserve(
        self: &Arc<Self>,
        incoming: u64,
        max_size: u64,
    ) -> Option<SizeReservation> {
        let mut state = self.state.lock_or_recover();
        if state
            .total_bytes()
            .checked_add(incoming)
            .is_none_or(|total| total > max_size)
        {
            return None;
        }
        state.in_flight_bytes = state.in_flight_bytes.saturating_add(incoming);
        Some(SizeReservation {
            tracker: Arc::clone(self),
            reserved: incoming,
            recounted: false,
        })
    }

    pub(super) async fn ensure_initialized(&self, cache_dir: &Path) {
        if self.is_initialized() {
            return;
        }
        let _guard = self.io_lock.write().await;
        if self.is_initialized() {
            return;
        }
        let excluded = self.snapshot_active_temp_files();
        if let Ok(stats) = scan_dir_async(cache_dir.to_path_buf(), None, excluded).await {
            self.apply_scan(stats, false);
        }
    }

    pub(super) async fn fingerprint_matches(&self, cache_dir: &Path) -> bool {
        let _guard = self.io_lock.read().await;
        let fp = {
            let state = self.state.lock_or_recover();
            if !state.initialized {
                return false;
            }
            state.fingerprint.clone()
        };
        let root = cache_dir.to_path_buf();
        tokio::task::spawn_blocking(move || fingerprint_matches_sync(&root, &fp))
            .await
            .unwrap_or(false)
    }

    pub(super) async fn ensure_fresh(&self, cache_dir: &Path) {
        self.ensure_initialized(cache_dir).await;
        let epoch_before = self.epoch(false);
        if !self.fingerprint_matches(cache_dir).await {
            self.rescan_if_stale(cache_dir, epoch_before, 0).await;
        }
    }

    async fn rescan_if_stale(&self, cache_dir: &Path, epoch_before: u64, ttl_seconds: u64) {
        let want_cleanup = ttl_seconds != 0;
        let _guard = self.io_lock.write().await;
        if self.epoch(want_cleanup) == epoch_before {
            let ttl = want_cleanup.then(|| {
                (
                    ttl_seconds,
                    SystemTime::now(),
                    Metadata::modified as fn(&Metadata) -> std::io::Result<SystemTime>,
                )
            });
            let excluded = self.snapshot_active_temp_files();
            if let Ok(stats) = scan_dir_async(cache_dir.to_path_buf(), ttl, excluded).await {
                self.apply_scan(stats, want_cleanup);
            }
        }
    }

    pub(super) async fn reserve_for_write(
        self: &Arc<Self>,
        cache_dir: &Path,
        incoming: u64,
        max_size: u64,
        ttl_seconds: u64,
    ) -> Result<SizeReservation, u64> {
        self.ensure_fresh(cache_dir).await;
        if let Some(reservation) = self.try_reserve(incoming, max_size) {
            return Ok(reservation);
        }

        let epoch_before = self.epoch(ttl_seconds != 0);
        self.rescan_if_stale(cache_dir, epoch_before, ttl_seconds)
            .await;
        self.try_reserve(incoming, max_size)
            .ok_or_else(|| self.current_total())
    }

    pub(super) async fn grow_reservation(
        &self,
        reservation: &mut SizeReservation,
        cache_dir: &Path,
        delta: u64,
        max_size: u64,
    ) -> Result<(), u64> {
        if reservation.try_grow(delta, max_size) {
            return Ok(());
        }
        if !reservation.recounted {
            reservation.recounted = true;
            let epoch_before = self.epoch(false);
            self.rescan_if_stale(cache_dir, epoch_before, 0).await;
            if reservation.try_grow(delta, max_size) {
                return Ok(());
            }
        }
        Err(self.current_total().saturating_sub(reservation.reserved()))
    }
}

pub(super) struct SizeReservation {
    tracker: Arc<CacheSizeTracker>,
    reserved: u64,
    recounted: bool,
}

impl SizeReservation {
    pub(super) fn reserved(&self) -> u64 {
        self.reserved
    }

    pub(super) fn try_grow(&mut self, delta: u64, max_size: u64) -> bool {
        let mut state = self.tracker.state.lock_or_recover();
        if state
            .total_bytes()
            .checked_add(delta)
            .is_none_or(|total| total > max_size)
        {
            return false;
        }
        state.in_flight_bytes = state.in_flight_bytes.saturating_add(delta);
        self.reserved = self.reserved.saturating_add(delta);
        true
    }

    pub(super) fn commit(mut self, written_bytes: u64) {
        let mut state = self.tracker.state.lock_or_recover();
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
        if state.initialized {
            state.committed_bytes = state.committed_bytes.saturating_add(written_bytes);
        }
        self.reserved = 0;
    }
}

impl Drop for SizeReservation {
    fn drop(&mut self) {
        if self.reserved != 0 {
            let mut state = self.tracker.state.lock_or_recover();
            state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
            self.reserved = 0;
        }
    }
}

pub(super) struct TempFileGuard {
    path: Option<PathBuf>,
    active_temps: Option<Arc<Mutex<SizeState>>>,
}

impl TempFileGuard {
    #[cfg(test)]
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            active_temps: None,
        }
    }

    pub(super) fn tracked_locked(path: PathBuf, tracker: &CacheSizeTracker) -> Self {
        tracker
            .state
            .lock_or_recover()
            .active_temp_files
            .insert(path.clone());
        Self {
            path: Some(path),
            active_temps: Some(Arc::clone(&tracker.state)),
        }
    }

    pub(super) async fn tracked(path: PathBuf, tracker: &CacheSizeTracker) -> Self {
        let _io_guard = tracker.io_lock.read().await;
        Self::tracked_locked(path, tracker)
    }

    pub(super) fn path(&self) -> &Path {
        self.path.as_deref().expect("temp file guard still armed")
    }

    pub(super) fn disarm(&mut self) {
        if let Some(path) = self.path.take() {
            if let Some(state) = self.active_temps.take() {
                state.lock_or_recover().active_temp_files.remove(&path);
            }
        }
    }

    pub(super) async fn remove_now(mut self) {
        if let Some(task) = self.start_removal() {
            let _ = task.await;
        }
    }

    fn start_removal(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let removal = TempFileRemoval {
            path: self.path.take()?,
            active_temps: self.active_temps.take(),
        };
        let handle = tokio::runtime::Handle::try_current().ok()?;
        Some(handle.spawn_blocking(move || drop(removal)))
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        drop(self.start_removal());
    }
}

// A stopped runtime can discard a queued task without running its body.
struct TempFileRemoval {
    path: PathBuf,
    active_temps: Option<Arc<Mutex<SizeState>>>,
}

impl Drop for TempFileRemoval {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(state) = &self.active_temps {
            state.lock_or_recover().active_temp_files.remove(&self.path);
        }
    }
}
