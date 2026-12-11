//! Process-wide directory quota coordination and cancellation-safe staged
//! atomic file writes for [`super::MediaCache`].

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use hermes_core::errors::GatewayError;
use tracing::debug;

use super::cache_err;

static DIR_COORDINATORS: OnceLock<Mutex<HashMap<PathBuf, Weak<DirQuotaCoordinator>>>> =
    OnceLock::new();

#[derive(Default)]
struct CoordinatorState {
    in_flight_bytes: u64,
    active_temps: HashSet<PathBuf>,
}

/// Coordinates quota reservations and active `.part` temp paths across every
/// [`super::MediaCache`] instance targeting the same canonical directory.
pub(super) struct DirQuotaCoordinator {
    root: PathBuf,
    state: Mutex<CoordinatorState>,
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

fn account_entry_metadata(
    meta: std::io::Result<std::fs::Metadata>,
    total: &mut u64,
) -> Result<bool, GatewayError> {
    let meta = meta.map_err(meta_scan_err)?;
    if meta.is_dir() {
        return Ok(true);
    }
    *total = total.saturating_add(meta.len());
    Ok(false)
}

fn scan_dir_size_sync(
    dir: &Path,
    active_temps: &HashSet<PathBuf>,
    total: &mut u64,
) -> Result<(), GatewayError> {
    let entries = std::fs::read_dir(dir).map_err(dir_read_err(dir))?;
    for entry in entries {
        let entry = entry.map_err(meta_scan_err)?;
        let path = entry.path();
        if active_temps.contains(&path) {
            continue;
        }
        if account_entry_metadata(entry.metadata(), total)? {
            scan_dir_size_sync(&path, active_temps, total)?;
        }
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
        });
        guard.insert(key, Arc::downgrade(&coordinator));
        Ok(coordinator)
    }

    pub(super) fn tracked_temp_path(&self, subdir: &str, tmp_file_name: &str) -> PathBuf {
        self.root.join(subdir).join(tmp_file_name)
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
}

/// Parameters describing a staged temporary cache file before publication.
pub(super) struct StageSpec {
    pub(super) tmp_path: PathBuf,
    pub(super) tracked_tmp_path: PathBuf,
    pub(super) safe_name: String,
    pub(super) max_size: u64,
}

/// Tracks active-temp registration, quota reservation, and `.part` cleanup on drop.
struct PartRegistration {
    coordinator: Arc<DirQuotaCoordinator>,
    tmp_path: PathBuf,
    tracked_tmp_path: PathBuf,
    safe_name: String,
    max_size: u64,
    reserved: u64,
    committed: bool,
}

impl PartRegistration {
    fn register_sync(coordinator: Arc<DirQuotaCoordinator>, spec: StageSpec) -> Self {
        lock_state(&coordinator.state)
            .active_temps
            .insert(spec.tracked_tmp_path.clone());
        Self {
            coordinator,
            tmp_path: spec.tmp_path,
            tracked_tmp_path: spec.tracked_tmp_path,
            safe_name: spec.safe_name,
            max_size: spec.max_size,
            reserved: 0,
            committed: false,
        }
    }

    fn reserve_bytes_sync(&mut self, delta: u64) -> Result<(), GatewayError> {
        if self.max_size == 0 || delta == 0 {
            return Ok(());
        }
        let mut state = lock_state(&self.coordinator.state);
        let mut disk_size = 0u64;
        scan_dir_size_sync(&self.coordinator.root, &state.active_temps, &mut disk_size)?;
        let next_total = disk_size
            .saturating_add(state.in_flight_bytes)
            .saturating_add(delta);
        if next_total > self.max_size {
            let incoming = self.reserved.saturating_add(delta);
            let current =
                disk_size.saturating_add(state.in_flight_bytes.saturating_sub(self.reserved));
            return Err(GatewayError::ConnectionFailed(format!(
                "Cache size limit exceeded while caching {} (current={current}, incoming={incoming}, max={})",
                self.safe_name, self.max_size
            )));
        }
        state.in_flight_bytes = state.in_flight_bytes.saturating_add(delta);
        self.reserved = self.reserved.saturating_add(delta);
        Ok(())
    }

    fn commit_sync(&mut self, dest_path: &Path) -> Result<(), GatewayError> {
        let mut state = lock_state(&self.coordinator.state);
        std::fs::rename(&self.tmp_path, dest_path)
            .map_err(cache_err("Failed to move cached file"))?;
        state.active_temps.remove(&self.tracked_tmp_path);
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
        self.reserved = 0;
        self.committed = true;
        debug!("Cached media into {:?}", dest_path);
        Ok(())
    }
}

impl Drop for PartRegistration {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.tmp_path);
            let mut state = lock_state(&self.coordinator.state);
            state.active_temps.remove(&self.tracked_tmp_path);
            state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
            self.reserved = 0;
        }
    }
}

/// Owns an open staged `.part` file handle and its [`PartRegistration`].
///
/// Field declaration order guarantees `file` closes before `reg` drops and
/// removes `tmp_path` (required on Windows). Moved by value into each
/// `spawn_blocking` op so caller cancellation never races ahead of syscalls.
pub(super) struct StagedCacheFile {
    file: std::fs::File,
    reg: PartRegistration,
}

impl StagedCacheFile {
    pub(super) async fn create(
        coordinator: Arc<DirQuotaCoordinator>,
        spec: StageSpec,
    ) -> Result<Self, GatewayError> {
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                let reg = PartRegistration::register_sync(coordinator, spec);
                let file = std::fs::File::create(&reg.tmp_path)
                    .map_err(cache_err("Failed to create file"))?;
                Ok(Self { file, reg })
            })
            .await,
        )
    }

    pub(super) async fn write_chunk(mut self, chunk: Vec<u8>) -> Result<Self, GatewayError> {
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                self.reg.reserve_bytes_sync(chunk.len() as u64)?;
                self.file
                    .write_all(&chunk)
                    .map_err(cache_err("Failed to write file"))?;
                Ok(self)
            })
            .await,
        )
    }

    pub(super) async fn commit(mut self, dest_path: PathBuf) -> Result<(), GatewayError> {
        flatten_blocking(
            tokio::task::spawn_blocking(move || {
                self.file
                    .flush()
                    .map_err(cache_err("Failed to flush file"))?;
                let Self { file, mut reg } = self;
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
                let mut reg = PartRegistration::register_sync(coordinator, spec);
                reg.reserve_bytes_sync(data.len() as u64)?;
                let parent = dest_path.parent().unwrap_or(&reg.coordinator.root);
                std::fs::create_dir_all(parent)
                    .map_err(cache_err("Failed to create cache subdirectory"))?;
                let mut file = std::fs::File::create(&reg.tmp_path)
                    .map_err(cache_err("Failed to create file"))?;
                file.write_all(&data)
                    .map_err(cache_err("Failed to write file"))?;
                file.flush().map_err(cache_err("Failed to flush file"))?;
                drop(file);
                reg.commit_sync(&dest_path)
            })
            .await,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn committed_part_named_files_count_toward_quota_and_errors_propagate() {
        let dir = tempfile::tempdir().unwrap();
        let subdir = dir.path().join("docs");
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::write(subdir.join("legit.part"), b"123456").unwrap();

        let c1 = DirQuotaCoordinator::for_dir(dir.path()).unwrap();
        let c2 = DirQuotaCoordinator::for_dir(&dir.path().join(".")).unwrap();
        assert!(Arc::ptr_eq(&c1, &c2));
        assert_eq!(c1.committed_size().await.unwrap(), 6);

        let mut total = 0u64;
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");
        let meta_err = account_entry_metadata(Err(denied), &mut total)
            .unwrap_err()
            .to_string();
        assert!(meta_err.contains("Failed to read file metadata"));

        let aborted = tokio::spawn(std::future::pending::<Result<(), GatewayError>>());
        aborted.abort();
        let join_err = flatten_blocking(aborted.await).unwrap_err().to_string();
        assert!(join_err.contains("Cache task failed"), "{join_err}");
    }
}
