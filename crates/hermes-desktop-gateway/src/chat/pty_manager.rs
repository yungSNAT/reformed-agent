//! Gateway-owned native PTY session manager with per-owner binding, monotonic attachment
//! generations, atomic write revocation fencing, bounded ring buffers and non-blocking registry
//! operations (PR M4).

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
    /// Polls for writability without holding any session or registry lock.
    fn wait_writable(&self, timeout_ms: u32) -> Result<bool, PtyError>;
    /// Executes one non-blocking write syscall while the caller holds `session.meta`.
    fn try_write_nonblock(&self, data: &[u8]) -> Result<usize, PtyError>;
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
    /// Serializes writes on this PTY only, never blocking unrelated PTYs.
    write_gate: Mutex<()>,
    ring: Arc<Mutex<PtyRingBuffer>>,
    backend: Arc<dyn PtyBackendHandle>,
}

impl Drop for PtySession {
    fn drop(&mut self) {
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

struct PendingOpen {
    conn_id: u64,
    disconnected: bool,
}

struct PtyRegistry {
    entries: HashMap<String, Arc<PtySession>>,
    owner_index: HashMap<PtyOwner, String>,
    pending_opens: HashMap<PtyOwner, PendingOpen>,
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
            reg.pending_opens.remove(&self.owner);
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
                owner_index: HashMap::new(),
                pending_opens: HashMap::new(),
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
                owner: owner.clone(),
                attachment_generation: 1,
                attached_conn: Some(conn_id),
                cols,
                rows,
                closed: false,
            }),
            write_gate: Mutex::new(()),
            ring,
            backend,
        });
        let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        reg.owner_index.insert(owner, pty_id.clone());
        reg.entries.insert(pty_id, session);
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
    /// registry mutex across per-session locks, resize, or PTY spawn syscalls.
    pub fn open_or_attach(
        &self,
        owner: PtyOwner,
        workspace_root: &Path,
        cols: u16,
        rows: u16,
        conn_id: u64,
    ) -> Result<PtyHandle, PtyError> {
        self.open_or_attach_inner(owner, workspace_root, cols, rows, conn_id, None)
    }

    #[cfg(all(test, unix))]
    pub(super) fn open_or_attach_with_shell(
        &self,
        owner: PtyOwner,
        workspace_root: &Path,
        cols: u16,
        rows: u16,
        conn_id: u64,
        shell_override: Option<&str>,
    ) -> Result<PtyHandle, PtyError> {
        self.open_or_attach_inner(owner, workspace_root, cols, rows, conn_id, shell_override)
    }

    fn open_or_attach_inner(
        &self,
        owner: PtyOwner,
        workspace_root: &Path,
        cols: u16,
        rows: u16,
        conn_id: u64,
        shell_override: Option<&str>,
    ) -> Result<PtyHandle, PtyError> {
        Self::validate_dimensions(cols, rows)?;

        let existing = {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((pty_id, session)) = reg
                .owner_index
                .get(&owner)
                .and_then(|id| reg.entries.get(id).map(|s| (id.clone(), Arc::clone(s))))
            {
                Some((pty_id, session))
            } else {
                if reg.pending_opens.contains_key(&owner) {
                    return Err(PtyError::InvalidParams(
                        "PTY open already in progress for this session".into(),
                    ));
                }
                let used_bytes = reg.entries.len().saturating_mul(self.per_pty_bytes);
                let projected = used_bytes
                    .saturating_add(reg.reserved_bytes)
                    .saturating_add(self.per_pty_bytes);
                if projected > self.max_total_bytes {
                    return Err(PtyError::BudgetExceeded(format!(
                        "gateway PTY buffer budget exhausted ({used_bytes}/{} bytes)",
                        self.max_total_bytes
                    )));
                }
                reg.pending_opens.insert(
                    owner.clone(),
                    PendingOpen {
                        conn_id,
                        disconnected: false,
                    },
                );
                reg.reserved_bytes = reg.reserved_bytes.saturating_add(self.per_pty_bytes);
                None
            }
        };

        if let Some((pty_id, session)) = existing {
            let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            if meta.closed {
                return Err(PtyError::NotFound(pty_id));
            }
            session.backend.resize(cols, rows)?;
            meta.attachment_generation = meta.attachment_generation.saturating_add(1);
            meta.attached_conn = Some(conn_id);
            meta.cols = cols;
            meta.rows = rows;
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
        let backend = spawn_native_pty(
            workspace_root,
            cols,
            rows,
            Arc::clone(&ring),
            shell_override,
        )?;
        let pty_id = format!("pty_{}", uuid::Uuid::new_v4().simple());

        let disconnected = {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            let pending = reg.pending_opens.remove(&owner);
            reg.reserved_bytes = reg.reserved_bytes.saturating_sub(self.per_pty_bytes);
            reservation.armed = false;
            let was_disconnected = pending.is_some_and(|p| p.disconnected);
            if !was_disconnected {
                let session = Arc::new(PtySession {
                    meta: Mutex::new(PtyMeta {
                        owner: owner.clone(),
                        attachment_generation: 1,
                        attached_conn: Some(conn_id),
                        cols,
                        rows,
                        closed: false,
                    }),
                    write_gate: Mutex::new(()),
                    ring,
                    backend: Arc::clone(&backend),
                });
                reg.owner_index.insert(owner, pty_id.clone());
                reg.entries.insert(pty_id.clone(), session);
            }
            was_disconnected
        };
        if disconnected {
            backend.terminate();
            return Err(PtyError::StaleAttachment {
                expected: 0,
                actual: 1,
            });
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
        let _write_guard = session.write_gate.lock().unwrap_or_else(|e| e.into_inner());
        let mut off = 0;
        while off < data.len() {
            {
                let meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
                PtySession::validate(&meta, owner, conn_id, generation)?;
            }
            if !session.backend.wait_writable(25)? {
                continue;
            }
            // Hold session.meta across the single non-blocking write syscall so detach/reattach/close
            // cannot race between validation and write execution.
            let n = {
                let meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
                PtySession::validate(&meta, owner, conn_id, generation)?;
                session.backend.try_write_nonblock(&data[off..])?
            };
            off += n;
        }
        Ok(())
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
        Ok(())
    }

    /// Detaches all PTYs (and flags any pending opens) for a closed connection `conn_id`.
    pub fn detach_conn(&self, conn_id: u64) {
        let sessions: Vec<Arc<PtySession>> = {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            for pending in reg.pending_opens.values_mut() {
                if pending.conn_id == conn_id {
                    pending.disconnected = true;
                }
            }
            reg.entries.values().cloned().collect()
        };
        for session in sessions {
            let mut meta = session.meta.lock().unwrap_or_else(|e| e.into_inner());
            if meta.attached_conn == Some(conn_id) {
                meta.attached_conn = None;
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
        }
        let removed = {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            if reg.owner_index.get(owner).map(String::as_str) == Some(pty_id) {
                reg.owner_index.remove(owner);
            }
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
    _shell_override: Option<&str>,
) -> Result<Arc<dyn PtyBackendHandle>, PtyError> {
    Err(PtyError::Unsupported(
        "native PTY terminal requires Unix (explicitly unsupported on Windows)".into(),
    ))
}
