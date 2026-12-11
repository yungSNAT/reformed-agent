//! Gateway-owned native PTY session manager with per-owner binding, monotonic attachment
//! generations, bounded ring buffers and clean process-group teardown (PR M4).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::pty_buffer::{
    PtyError, PtyOwner, PtyReadChunk, PtyRingBuffer, GATEWAY_PTY_MAX_TOTAL_BYTES,
    PTY_MAX_WRITE_BYTES, PTY_RING_MAX_BYTES,
};

/// Handle returned by [`PtyManager::open_or_attach`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyHandle {
    pub pty_id: String,
    pub attachment_generation: u64,
    pub cols: u16,
    pub rows: u16,
    pub reused: bool,
}

pub(super) trait PtyBackendHandle: Send + Sync {
    fn write_all(&self, data: &[u8]) -> Result<(), PtyError>;
    fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError>;
    fn terminate(&self);
}

struct PtyEntry {
    owner: PtyOwner,
    attachment_generation: u64,
    attached_conn: Option<u64>,
    cols: u16,
    rows: u16,
    ring: Arc<Mutex<PtyRingBuffer>>,
    backend: Arc<dyn PtyBackendHandle>,
}

impl Drop for PtyEntry {
    fn drop(&mut self) {
        self.backend.terminate();
    }
}

/// Thread-safe registry of gateway-owned PTYs bounded by a global byte budget.
pub struct PtyManager {
    entries: Mutex<HashMap<String, PtyEntry>>,
    max_total_bytes: usize,
    per_pty_bytes: usize,
}

impl Default for PtyManager {
    fn default() -> Self {
        Self::new(GATEWAY_PTY_MAX_TOTAL_BYTES, PTY_RING_MAX_BYTES)
    }
}

impl PtyManager {
    #[must_use]
    pub fn new(max_total_bytes: usize, per_pty_bytes: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            max_total_bytes: max_total_bytes.max(1),
            per_pty_bytes: per_pty_bytes.max(1),
        }
    }

    #[cfg(test)]
    pub(super) fn insert_for_test(
        &self,
        pty_id: String,
        owner: PtyOwner,
        conn_id: u64,
        cols: u16,
        rows: u16,
        backend: Arc<dyn PtyBackendHandle>,
    ) {
        let ring = Arc::new(Mutex::new(PtyRingBuffer::new(self.per_pty_bytes)));
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                pty_id,
                PtyEntry {
                    owner,
                    attachment_generation: 1,
                    attached_conn: Some(conn_id),
                    cols,
                    rows,
                    ring,
                    backend,
                },
            );
    }

    fn validate_dimensions(cols: u16, rows: u16) -> Result<(), PtyError> {
        if !(1..=500).contains(&cols) || !(1..=200).contains(&rows) {
            return Err(PtyError::InvalidParams(format!(
                "terminal dimensions {cols}x{rows} outside 1..=500 x 1..=200"
            )));
        }
        Ok(())
    }

    /// Idempotently opens a native PTY for `owner` or reattaches to an existing one, incrementing
    /// `attachment_generation` to fence any superseded controller.
    pub fn open_or_attach(
        &self,
        owner: PtyOwner,
        workspace_root: &Path,
        cols: u16,
        rows: u16,
        conn_id: u64,
    ) -> Result<PtyHandle, PtyError> {
        Self::validate_dimensions(cols, rows)?;
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((pty_id, existing)) = map.iter_mut().find(|(_, e)| e.owner == owner) {
            // Resize before committing new generation/connection so a failed resize
            // leaves the prior controller intact.
            existing.backend.resize(cols, rows)?;
            existing.attachment_generation = existing.attachment_generation.saturating_add(1);
            existing.attached_conn = Some(conn_id);
            existing.cols = cols;
            existing.rows = rows;
            return Ok(PtyHandle {
                pty_id: pty_id.clone(),
                attachment_generation: existing.attachment_generation,
                cols,
                rows,
                reused: true,
            });
        }
        let used_bytes: usize = map
            .values()
            .map(|e| {
                e.ring
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .capacity_budget()
            })
            .sum();
        if used_bytes.saturating_add(self.per_pty_bytes) > self.max_total_bytes {
            return Err(PtyError::BudgetExceeded(format!(
                "gateway PTY buffer budget exhausted ({used_bytes}/{} bytes)",
                self.max_total_bytes
            )));
        }
        let ring = Arc::new(Mutex::new(PtyRingBuffer::new(self.per_pty_bytes)));
        let backend = spawn_native_pty(workspace_root, cols, rows, Arc::clone(&ring))?;
        let pty_id = format!("pty_{}", uuid::Uuid::new_v4().simple());
        map.insert(
            pty_id.clone(),
            PtyEntry {
                owner,
                attachment_generation: 1,
                attached_conn: Some(conn_id),
                cols,
                rows,
                ring,
                backend,
            },
        );
        Ok(PtyHandle {
            pty_id,
            attachment_generation: 1,
            cols,
            rows,
            reused: false,
        })
    }

    fn check_entry<'a>(
        map: &'a mut HashMap<String, PtyEntry>,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
    ) -> Result<&'a mut PtyEntry, PtyError> {
        let entry = map
            .get_mut(pty_id)
            .ok_or_else(|| PtyError::NotFound(pty_id.to_owned()))?;
        if &entry.owner != owner {
            return Err(PtyError::OwnerMismatch);
        }
        if entry.attachment_generation != generation || entry.attached_conn != Some(conn_id) {
            return Err(PtyError::StaleAttachment {
                expected: entry.attachment_generation,
                actual: generation,
            });
        }
        Ok(entry)
    }

    pub fn write(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
        data: &[u8],
    ) -> Result<(), PtyError> {
        if data.len() > PTY_MAX_WRITE_BYTES {
            return Err(PtyError::BudgetExceeded(format!(
                "write payload {} bytes exceeds {} byte limit",
                data.len(),
                PTY_MAX_WRITE_BYTES
            )));
        }
        // Clone backend handle and release the registry mutex before blocking PTY I/O.
        let backend = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let entry = Self::check_entry(&mut map, pty_id, owner, conn_id, generation)?;
            Arc::clone(&entry.backend)
        };
        backend.write_all(data)
    }

    pub fn resize(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), PtyError> {
        Self::validate_dimensions(cols, rows)?;
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = Self::check_entry(&mut map, pty_id, owner, conn_id, generation)?;
        entry.backend.resize(cols, rows)?;
        entry.cols = cols;
        entry.rows = rows;
        Ok(())
    }

    pub fn read_since(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
        since_seq: u64,
    ) -> Result<PtyReadChunk, PtyError> {
        let ring = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let entry = Self::check_entry(&mut map, pty_id, owner, conn_id, generation)?;
            Arc::clone(&entry.ring)
        };
        let guard = ring.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard.read_since(since_seq))
    }

    pub fn detach(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
    ) -> Result<(), PtyError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = Self::check_entry(&mut map, pty_id, owner, conn_id, generation)?;
        entry.attached_conn = None;
        Ok(())
    }

    /// Detaches all PTYs currently attached to a closed connection `conn_id`.
    pub fn detach_conn(&self, conn_id: u64) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        for entry in map.values_mut() {
            if entry.attached_conn == Some(conn_id) {
                entry.attached_conn = None;
            }
        }
    }

    pub fn close(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
    ) -> Result<(), PtyError> {
        // Remove entry under lock, then drop outside lock so child reaping never blocks other PTYs.
        let removed = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            let _ = Self::check_entry(&mut map, pty_id, owner, conn_id, generation)?;
            map.remove(pty_id)
        };
        drop(removed);
        Ok(())
    }
}

#[cfg(unix)]
use super::pty_unix::spawn_native_pty;

#[cfg(not(unix))]
fn spawn_native_pty(
    _workspace_root: &Path,
    _cols: u16,
    _rows: u16,
    _ring: Arc<Mutex<PtyRingBuffer>>,
) -> Result<Arc<dyn PtyBackendHandle>, PtyError> {
    Err(PtyError::Unsupported(
        "native PTY terminal requires Unix (explicitly unsupported on Windows)".into(),
    ))
}
