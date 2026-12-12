//! Process-wide directory quota coordination and cancellation-safe staged
//! atomic file writes for [`super::MediaCache`].

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::SystemTime;

use hermes_core::errors::GatewayError;
use tokio::sync::Notify;
use tracing::debug;

use super::cache_err;

static DIR_COORDINATORS: OnceLock<Mutex<HashMap<PathBuf, Weak<DirQuotaCoordinator>>>> =
    OnceLock::new();

#[derive(Default)]
struct CoordinatorState {
    in_flight_bytes: u64,
    active_temps: HashSet<PathBuf>,
}

/// Coordinates quota reservations, active `.part` temp paths, and TTL expiry
/// across every [`super::MediaCache`] instance targeting the same canonical dir.
pub(super) struct DirQuotaCoordinator {
    root: PathBuf,
    state: Mutex<CoordinatorState>,
    idle_notify: Notify,
}

fn lock_map(
    map: &Mutex<HashMap<PathBuf, Weak<DirQuotaCoordinator>>>,
) -> MutexGuard<'_, HashMap<PathBuf, Weak<DirQuotaCoordinator>>> {
    map.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn lock_state(state: &Mutex<CoordinatorState>) -> MutexGuard<'_, CoordinatorState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn dir_read_err(dir: &Path) -> impl FnOnce(std::io::Error) -> GatewayError + '_ {
    move |e| GatewayError::ConnectionFailed(format!("Failed to read directory {dir:?}: {e}"))
}

fn meta_scan_err(e: std::io::Error) -> GatewayError {
    GatewayError::ConnectionFailed(format!("Failed to read file metadata: {e}"))
}

fn flatten_blocking<T>(
    res: Result<Result<T, GatewayError>, tokio::task::JoinError>,
) -> Result<T, GatewayError> {
    res.unwrap_or_else(|e| {
        Err(GatewayError::ConnectionFailed(format!(
            "Cache task failed: {e}"
        )))
    })
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn inspect_entry_no_symlink(path: &Path) -> Result<(std::fs::Metadata, PathBuf), GatewayError> {
    let meta = std::fs::symlink_metadata(path).map_err(meta_scan_err)?;
    if is_symlink_or_reparse(&meta) {
        return Err(GatewayError::ConnectionFailed(format!(
            "Symlink entries are not permitted in media cache: {path:?}"
        )));
    }
    let canonical = std::fs::canonicalize(path).map_err(meta_scan_err)?;
    Ok((meta, canonical))
}

fn verify_parent_no_symlink(root: &Path, parent: &Path) -> Result<(), GatewayError> {
    let (meta, canonical_parent) = inspect_entry_no_symlink(parent)?;
    if !meta.is_dir() || !canonical_parent.starts_with(root) {
        return Err(GatewayError::ConnectionFailed(format!(
            "Symlink entries are not permitted in media cache: {parent:?}"
        )));
    }
    Ok(())
}

fn scan_dir_size_sync(
    dir: &Path,
    active_temps: &HashSet<PathBuf>,
    total: &mut u64,
) -> Result<(), GatewayError> {
    let entries = std::fs::read_dir(dir).map_err(dir_read_err(dir))?;
    for entry in entries {
        let entry = entry.map_err(meta_scan_err)?;
        let (meta, canonical) = inspect_entry_no_symlink(&entry.path())?;
        if active_temps.contains(&canonical) {
            continue;
        }
        if meta.is_dir() {
            scan_dir_size_sync(&canonical, active_temps, total)?;
        } else {
            *total = total.saturating_add(meta.len());
        }
    }
    Ok(())
}

fn cleanup_dir_sync(
    dir: &Path,
    active_temps: &HashSet<PathBuf>,
    ttl_seconds: u64,
    now: SystemTime,
) -> Result<u64, GatewayError> {
    let entries = std::fs::read_dir(dir).map_err(dir_read_err(dir))?;
    let mut removed = 0u64;
    for entry in entries {
        let entry = entry.map_err(meta_scan_err)?;
        let (meta, canonical) = inspect_entry_no_symlink(&entry.path())?;
        if active_temps.contains(&canonical) {
            continue;
        }
        if meta.is_dir() {
            removed += cleanup_dir_sync(&canonical, active_temps, ttl_seconds, now)?;
        } else if let Ok(modified) = meta.modified() {
            let age = now.duration_since(modified).unwrap_or_default().as_secs();
            if age > ttl_seconds && std::fs::remove_file(&canonical).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

struct QuotaCheck<'a> {
    safe_name: &'a str,
    max_size: u64,
    reserved: u64,
    delta: u64,
}

fn check_quota_limit_locked(
    coordinator: &DirQuotaCoordinator,
    state: &CoordinatorState,
    check: QuotaCheck<'_>,
) -> Result<(), GatewayError> {
    if check.max_size == 0 || check.delta == 0 {
        return Ok(());
    }
    let mut disk_size = 0u64;
    scan_dir_size_sync(&coordinator.root, &state.active_temps, &mut disk_size)?;
    let next_total = disk_size
        .saturating_add(state.in_flight_bytes)
        .saturating_add(check.delta);
    if next_total > check.max_size {
        let incoming = check.reserved.saturating_add(check.delta);
        let current =
            disk_size.saturating_add(state.in_flight_bytes.saturating_sub(check.reserved));
        return Err(GatewayError::ConnectionFailed(format!(
            "Cache size limit exceeded while caching {} (current={current}, incoming={incoming}, max={})",
            check.safe_name, check.max_size
        )));
    }
    Ok(())
}

impl DirQuotaCoordinator {
    pub(super) fn for_dir(cache_dir: &Path) -> Result<Arc<Self>, GatewayError> {
        let key = std::fs::canonicalize(cache_dir).map_err(dir_read_err(cache_dir))?;
        let map = DIR_COORDINATORS.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = lock_map(map);
        guard.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
            return Ok(existing);
        }
        let coordinator = Arc::new(Self {
            root: key.clone(),
            state: Mutex::new(CoordinatorState::default()),
            idle_notify: Notify::new(),
        });
        guard.insert(key, Arc::downgrade(&coordinator));
        Ok(coordinator)
    }

    pub(super) async fn cleanup_expired(
        self: &Arc<Self>,
        ttl_seconds: u64,
    ) -> Result<u64, GatewayError> {
        if ttl_seconds == 0 {
            return Ok(0);
        }
        let coordinator = Arc::clone(self);
        flatten_blocking(
            tokio::task::spawn_blocking(move || coordinator.cleanup_expired_sync(ttl_seconds))
                .await,
        )
    }

    fn cleanup_expired_sync(&self, ttl_seconds: u64) -> Result<u64, GatewayError> {
        let state = lock_state(&self.state);
        cleanup_dir_sync(
            &self.root,
            &state.active_temps,
            ttl_seconds,
            SystemTime::now(),
        )
    }

    #[cfg(test)]
    pub(super) async fn committed_size(self: &Arc<Self>) -> Result<u64, GatewayError> {
        let coordinator = Arc::clone(self);
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                let state = lock_state(&coordinator.state);
                let mut total = 0u64;
                scan_dir_size_sync(&coordinator.root, &state.active_temps, &mut total)?;
                Ok(total)
            })
            .await,
        )
    }

    #[cfg(test)]
    pub(super) async fn wait_until_idle(&self, timeout: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.idle_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = lock_state(&self.state);
                if state.active_temps.is_empty() && state.in_flight_bytes == 0 {
                    return;
                }
            }
            tokio::time::timeout_at(deadline, notified)
                .await
                .expect("quota coordinator idle wait timed out");
        }
    }
}

/// Parameters describing a staged temporary cache file before publication.
pub(super) struct StageSpec {
    pub(super) tmp_path: PathBuf,
    pub(super) safe_name: String,
    pub(super) max_size: u64,
}

/// RAII guard for active-temp registration, quota reservation, and cleanup.
///
/// Keeps `op_path` (original non-canonical path for destructive file ops)
/// separate from `tracked_path` (canonical key in `active_temps`).
struct PartRegistration {
    coordinator: Arc<DirQuotaCoordinator>,
    op_path: PathBuf,
    tracked_path: PathBuf,
    safe_name: String,
    max_size: u64,
    reserved: u64,
    released: bool,
}

impl PartRegistration {
    fn reserve_bytes_sync(&mut self, delta: u64) -> Result<(), GatewayError> {
        if delta == 0 {
            return Ok(());
        }
        let mut state = lock_state(&self.coordinator.state);
        let check = QuotaCheck {
            safe_name: &self.safe_name,
            max_size: self.max_size,
            reserved: self.reserved,
            delta,
        };
        check_quota_limit_locked(&self.coordinator, &state, check)?;
        state.in_flight_bytes = state.in_flight_bytes.saturating_add(delta);
        self.reserved = self.reserved.saturating_add(delta);
        Ok(())
    }

    fn commit_sync(mut self, dest_path: &Path) -> Result<(), GatewayError> {
        let mut state = lock_state(&self.coordinator.state);
        let renamed = std::fs::rename(&self.op_path, dest_path);
        if renamed.is_err() {
            let _ = std::fs::remove_file(&self.op_path);
        }
        state.active_temps.remove(&self.tracked_path);
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
        self.reserved = 0;
        self.released = true;
        drop(state);
        self.coordinator.idle_notify.notify_waiters();
        renamed.map_err(cache_err("Failed to move cached file"))?;
        debug!("Cached media into {:?}", dest_path);
        Ok(())
    }
}

impl Drop for PartRegistration {
    fn drop(&mut self) {
        if !self.released {
            let mut state = lock_state(&self.coordinator.state);
            let _ = std::fs::remove_file(&self.op_path);
            state.active_temps.remove(&self.tracked_path);
            state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
            self.reserved = 0;
            self.released = true;
            drop(state);
            self.coordinator.idle_notify.notify_waiters();
        }
    }
}

/// Field declaration order guarantees `file` closes before `reg` drops and
/// unlinks `op_path` (required on Windows).
struct ActiveStage {
    file: std::fs::File,
    reg: PartRegistration,
}

impl ActiveStage {
    fn cleanup_deferred(self) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || drop(self));
        } else {
            drop(self);
        }
    }
}

fn finalize_stage_creation(
    file: std::fs::File,
    op_path: &Path,
    inspected: Result<(std::fs::Metadata, PathBuf), GatewayError>,
) -> Result<(std::fs::File, PathBuf), GatewayError> {
    match inspected {
        Ok((_, tracked_path)) => Ok((file, tracked_path)),
        Err(err) => {
            drop(file);
            let _ = std::fs::remove_file(op_path);
            Err(err)
        }
    }
}

fn open_staged_temp_locked(
    root: &Path,
    op_path: &Path,
) -> Result<(std::fs::File, PathBuf), GatewayError> {
    let parent = op_path.parent().unwrap_or(root);
    verify_parent_no_symlink(root, parent)?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(op_path)
        .map_err(cache_err("Failed to create file"))?;
    finalize_stage_creation(file, op_path, inspect_entry_no_symlink(op_path))
}

fn create_and_register_sync(
    coordinator: Arc<DirQuotaCoordinator>,
    spec: StageSpec,
) -> Result<ActiveStage, GatewayError> {
    let mut state = lock_state(&coordinator.state);
    let (file, tracked_path) = open_staged_temp_locked(&coordinator.root, &spec.tmp_path)?;
    state.active_temps.insert(tracked_path.clone());
    drop(state);
    Ok(ActiveStage {
        file,
        reg: PartRegistration {
            coordinator,
            op_path: spec.tmp_path,
            tracked_path,
            safe_name: spec.safe_name,
            max_size: spec.max_size,
            reserved: 0,
            released: false,
        },
    })
}

fn create_reserved_atomic_sync(
    coordinator: Arc<DirQuotaCoordinator>,
    spec: StageSpec,
    dest_path: &Path,
    delta: u64,
) -> Result<ActiveStage, GatewayError> {
    let mut state = lock_state(&coordinator.state);
    let check = QuotaCheck {
        safe_name: &spec.safe_name,
        max_size: spec.max_size,
        reserved: 0,
        delta,
    };
    check_quota_limit_locked(&coordinator, &state, check)?;
    let parent = dest_path.parent().unwrap_or(&coordinator.root);
    let parent_is_symlink = std::fs::symlink_metadata(parent)
        .ok()
        .is_some_and(|meta| is_symlink_or_reparse(&meta));
    if !parent_is_symlink {
        std::fs::create_dir_all(parent)
            .map_err(cache_err("Failed to create cache subdirectory"))?;
    }
    let (file, tracked_path) = open_staged_temp_locked(&coordinator.root, &spec.tmp_path)?;
    state.active_temps.insert(tracked_path.clone());
    state.in_flight_bytes = state.in_flight_bytes.saturating_add(delta);
    drop(state);
    Ok(ActiveStage {
        file,
        reg: PartRegistration {
            coordinator,
            op_path: spec.tmp_path,
            tracked_path,
            safe_name: spec.safe_name,
            max_size: spec.max_size,
            reserved: delta,
            released: false,
        },
    })
}

/// Owns an open staged `.part` file handle and its [`PartRegistration`].
///
/// Uncommitted drops on a Tokio executor thread offload file removal and
/// coordinator lock acquisition onto `spawn_blocking` so async workers never
/// stall behind a recursive disk scan.
pub(super) struct StagedCacheFile {
    stage: Option<ActiveStage>,
}

impl Drop for StagedCacheFile {
    fn drop(&mut self) {
        if let Some(stage) = self.stage.take() {
            stage.cleanup_deferred();
        }
    }
}

impl StagedCacheFile {
    pub(super) async fn create(
        coordinator: Arc<DirQuotaCoordinator>,
        spec: StageSpec,
    ) -> Result<Self, GatewayError> {
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                let stage = create_and_register_sync(coordinator, spec)?;
                Ok(Self { stage: Some(stage) })
            })
            .await,
        )
    }

    pub(super) async fn write_chunk(mut self, chunk: Vec<u8>) -> Result<Self, GatewayError> {
        let mut stage = self.stage.take().expect("active stage");
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                stage.reg.reserve_bytes_sync(chunk.len() as u64)?;
                stage
                    .file
                    .write_all(&chunk)
                    .map_err(cache_err("Failed to write file"))?;
                Ok(Self { stage: Some(stage) })
            })
            .await,
        )
    }

    pub(super) async fn abort(mut self) {
        let stage = self.stage.take().expect("active stage");
        let _ = tokio::task::spawn_blocking(move || drop(stage)).await;
    }

    pub(super) async fn commit(mut self, dest_path: PathBuf) -> Result<(), GatewayError> {
        let mut stage = self.stage.take().expect("active stage");
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                stage
                    .file
                    .flush()
                    .map_err(cache_err("Failed to flush file"))?;
                let ActiveStage { file, reg } = stage;
                drop(file);
                reg.commit_sync(&dest_path)
            })
            .await,
        )
    }

    pub(super) async fn write_atomic_bytes(
        coordinator: Arc<DirQuotaCoordinator>,
        spec: StageSpec,
        dest_path: PathBuf,
        data: Vec<u8>,
    ) -> Result<(), GatewayError> {
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                let mut stage =
                    create_reserved_atomic_sync(coordinator, spec, &dest_path, data.len() as u64)?;
                stage
                    .file
                    .write_all(&data)
                    .map_err(cache_err("Failed to write file"))?;
                stage
                    .file
                    .flush()
                    .map_err(cache_err("Failed to flush file"))?;
                let ActiveStage { file, reg } = stage;
                drop(file);
                reg.commit_sync(&dest_path)
            })
            .await,
        )
    }
}

#[cfg(test)]
#[path = "quota_tests.rs"]
mod tests;
