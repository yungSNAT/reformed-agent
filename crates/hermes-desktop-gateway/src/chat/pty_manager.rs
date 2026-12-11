//! Gateway-owned native PTY session manager with per-owner binding, monotonic attachment
//! generations, lock-free revocation fencing, bounded ring buffers and non-blocking registry
//! operations (PR M4).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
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
    fn write_all(
        &self,
        data: &[u8],
        is_still_valid: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<(), PtyError>;
    fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError>;
    fn terminate(&self);
}

struct PtyMeta {
    owner: PtyOwner,
    attachment_generation: u64,
    attached_conn: Option<u64>,
    cols: u16,
    rows: u16,
    closed: bool,
}

struct PtySession {
    meta: Mutex<PtyMeta>,
    /// Monotonic token incremented on every attach, detach or close for lock-free I/O fencing.
    active_token: AtomicU64,
    /// Serializes writes on this PTY only, never blocking unrelated PTYs.
    write_gate: Mutex<()>,
    ring: Arc<Mutex<PtyRingBuffer>>,
    backend: Arc<dyn PtyBackendHandle>,
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.active_token.fetch_add(1, Ordering::AcqRel);
        self.backend.terminate();
    }
}

impl PtySession {
    fn validate(
        meta: &PtyMeta,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
    ) -> Result<(), PtyError> {
        if meta.closed {
            return Err(PtyError::StaleAttachment {
                expected: meta.attachment_generation,
                actual: generation,
            });
        }
        if &meta.owner != owner {
            return Err(PtyError::OwnerMismatch);
        }
        if meta.attachment_generation != generation || meta.attached_conn != Some(conn_id) {
            return Err(PtyError::StaleAttachment {
                expected: meta.attachment_generation,
                actual: generation,
            });
        }
        Ok(())
    }
}

struct PtyRegistry {
    entries: HashMap<String, Arc<PtySession>>,
    pending_owners: HashSet<PtyOwner>,
    reserved_bytes: usize,
}

struct ReservationGuard<'a> {
    registry: &'a Mutex<PtyRegistry>,
    owner: PtyOwner,
    bytes: usize,
    armed: bool,
}

impl Drop for ReservationGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            reg.pending_owners.remove(&self.owner);
            reg.reserved_bytes = reg.reserved_bytes.saturating_sub(self.bytes);
        }
    }
}

/// Thread-safe registry of gateway-owned PTYs bounded by a global byte budget.
pub struct PtyManager {
    registry: Mutex<PtyRegistry>,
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
            registry: Mutex::new(PtyRegistry {
                entries: HashMap::new(),
                pending_owners: HashSet::new(),
                reserved_bytes: 0,
            }),
            max_total_bytes: max_total_bytes.max(1),
            per_pty_bytes: per_pty_bytes.max(1),
        }
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .len()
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
        let session = Arc::new(PtySession {
            meta: Mutex::new(PtyMeta {
                owner,
                attachment_generation: 1,
                attached_conn: Some(conn_id),
                cols,
                rows,
                closed: false,
            }),
            active_token: AtomicU64::new(1),
            write_gate: Mutex::new(()),
            ring,
            backend,
        });
        self.registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .insert(pty_id, session);
    }

    fn validate_dimensions(cols: u16, rows: u16) -> Result<(), PtyError> {
        if !(1..=500).contains(&cols) || !(1..=200).contains(&rows) {
            return Err(PtyError::InvalidParams(format!(
                "terminal dimensions {cols}x{rows} outside 1..=500 x 1..=200"
            )));
        }
        Ok(())
    }

    fn lookup(&self, pty_id: &str) -> Result<Arc<PtySession>, PtyError> {
        self.registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .get(pty_id)
            .cloned()
            .ok_or_else(|| PtyError::NotFound(pty_id.to_owned()))
    }

    /// Idempotently opens a native PTY for `owner` or reattaches to an existing one, incrementing
    /// `attachment_generation` to fence any superseded controller. Never holds the global
    /// registry mutex across blocking PTY spawn or resize syscalls.
    pub fn open_or_attach(
        &self,
        owner: PtyOwner,
        workspace_root: &Path,
        cols: u16,
        rows: u16,
        conn_id: u64,
    ) -> Result<PtyHandle, PtyError> {
        Self::validate_dimensions(cols, rows)?;

        let existing = {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((pty_id, session)) = reg.entries.iter().find(|(_, s)| {
                let meta = s.meta.lock().unwrap_or_else(|e| e.into_inner());
                !meta.closed && meta.owner == owner
            }) {
                Some((pty_id.clone(), Arc::clone(session)))
            } else {
                if reg.pending_owners.contains(&owner) {
                    return Err(PtyError::InvalidParams(
                        "PTY open already in progress for this session".into(),
                    ));
                }
                let used_bytes: usize = reg
                    .entries
                    .values()
                    .map(|s| {
                        s.ring
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .capacity_budget()
                    })
                    .sum();
                let projected = used_bytes
                    .saturating_add(reg.reserved_bytes)
                    .saturating_add(self.per_pty_bytes);
                if projected > self.max_total_bytes {
                    return Err(PtyError::BudgetExceeded(format!(
                        "gateway PTY buffer budget exhausted ({used_bytes}/{} bytes)",
                        self.max_total_bytes
                    )));
                }
                reg.pending_owners.insert(owner.clone());
                reg.reserved_bytes = reg.reserved_bytes.saturating_add(self.per_pty_bytes);
                None
            }
        };

        if let Some((pty_id, session)) = existing {
            let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            if meta.closed {
                return Err(PtyError::NotFound(pty_id));
            }
            // Resize before committing new generation/connection so a failed resize
            // leaves the prior controller intact.
            session.backend.resize(cols, rows)?;
            meta.attachment_generation = meta.attachment_generation.saturating_add(1);
            meta.attached_conn = Some(conn_id);
            meta.cols = cols;
            meta.rows = rows;
            session.active_token.fetch_add(1, Ordering::AcqRel);
            return Ok(PtyHandle {
                pty_id,
                attachment_generation: meta.attachment_generation,
                cols,
                rows,
                reused: true,
            });
        }

        let mut reservation = ReservationGuard {
            registry: &self.registry,
            owner: owner.clone(),
            bytes: self.per_pty_bytes,
            armed: true,
        };
        let ring = Arc::new(Mutex::new(PtyRingBuffer::new(self.per_pty_bytes)));
        let backend = spawn_native_pty(workspace_root, cols, rows, Arc::clone(&ring))?;
        let pty_id = format!("pty_{}", uuid::Uuid::new_v4().simple());
        let session = Arc::new(PtySession {
            meta: Mutex::new(PtyMeta {
                owner: owner.clone(),
                attachment_generation: 1,
                attached_conn: Some(conn_id),
                cols,
                rows,
                closed: false,
            }),
            active_token: AtomicU64::new(1),
            write_gate: Mutex::new(()),
            ring,
            backend,
        });
        {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            reg.pending_owners.remove(&owner);
            reg.reserved_bytes = reg.reserved_bytes.saturating_sub(self.per_pty_bytes);
            reg.entries.insert(pty_id.clone(), session);
            reservation.armed = false;
        }
        Ok(PtyHandle {
            pty_id,
            attachment_generation: 1,
            cols,
            rows,
            reused: false,
        })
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
        let session = self.lookup(pty_id)?;
        let expected_token = {
            let meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            PtySession::validate(&meta, owner, conn_id, generation)?;
            session.active_token.load(Ordering::Acquire)
        };
        let _write_guard = session.write_gate.lock().unwrap_or_else(|e| e.into_inner());
        let is_valid = || session.active_token.load(Ordering::Acquire) == expected_token;
        if !is_valid() {
            return Err(PtyError::StaleAttachment {
                expected: generation.saturating_add(1),
                actual: generation,
            });
        }
        session.backend.write_all(data, &is_valid)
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
        let session = self.lookup(pty_id)?;
        let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
        PtySession::validate(&meta, owner, conn_id, generation)?;
        session.backend.resize(cols, rows)?;
        meta.cols = cols;
        meta.rows = rows;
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
        let session = self.lookup(pty_id)?;
        // Hold per-PTY meta across ring read so detach/reattach/close cannot race with read.
        let meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
        PtySession::validate(&meta, owner, conn_id, generation)?;
        let guard = session.ring.lock().unwrap_or_else(|e| e.into_inner());
        Ok(guard.read_since(since_seq))
    }

    pub fn detach(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        conn_id: u64,
        generation: u64,
    ) -> Result<(), PtyError> {
        let session = self.lookup(pty_id)?;
        let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
        PtySession::validate(&meta, owner, conn_id, generation)?;
        meta.attached_conn = None;
        session.active_token.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    /// Detaches all PTYs currently attached to a closed connection `conn_id`.
    pub fn detach_conn(&self, conn_id: u64) {
        let sessions: Vec<Arc<PtySession>> = self
            .registry
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .values()
            .cloned()
            .collect();
        for session in sessions {
            let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            if meta.attached_conn == Some(conn_id) {
                meta.attached_conn = None;
                session.active_token.fetch_add(1, Ordering::AcqRel);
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
        let session = self.lookup(pty_id)?;
        {
            let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            PtySession::validate(&meta, owner, conn_id, generation)?;
            meta.closed = true;
            meta.attached_conn = None;
            session.active_token.fetch_add(1, Ordering::AcqRel);
        }
        let removed = {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            reg.entries.remove(pty_id)
        };
        if let Some(s) = removed {
            s.backend.terminate();
            drop(s);
        }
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
