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

trait PtyBackendHandle: Send + Sync {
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
    backend: Box<dyn PtyBackendHandle>,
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
            existing.attachment_generation = existing.attachment_generation.saturating_add(1);
            existing.attached_conn = Some(conn_id);
            existing.cols = cols;
            existing.rows = rows;
            existing.backend.resize(cols, rows)?;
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
        generation: u64,
    ) -> Result<&'a mut PtyEntry, PtyError> {
        let entry = map
            .get_mut(pty_id)
            .ok_or_else(|| PtyError::NotFound(pty_id.to_owned()))?;
        if &entry.owner != owner {
            return Err(PtyError::OwnerMismatch);
        }
        if entry.attachment_generation != generation {
            return Err(PtyError::StaleAttachment {
                expected: generation,
                actual: entry.attachment_generation,
            });
        }
        Ok(entry)
    }

    pub fn write(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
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
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = Self::check_entry(&mut map, pty_id, owner, generation)?;
        entry.backend.write_all(data)
    }

    pub fn resize(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        generation: u64,
        cols: u16,
        rows: u16,
    ) -> Result<(), PtyError> {
        Self::validate_dimensions(cols, rows)?;
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = Self::check_entry(&mut map, pty_id, owner, generation)?;
        entry.backend.resize(cols, rows)?;
        entry.cols = cols;
        entry.rows = rows;
        Ok(())
    }

    pub fn read_since(
        &self,
        pty_id: &str,
        owner: &PtyOwner,
        generation: u64,
        since_seq: u64,
    ) -> Result<PtyReadChunk, PtyError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = Self::check_entry(&mut map, pty_id, owner, generation)?;
        let ring = entry.ring.lock().unwrap_or_else(|e| e.into_inner());
        Ok(ring.read_since(since_seq))
    }

    pub fn detach(&self, pty_id: &str, owner: &PtyOwner, generation: u64) -> Result<(), PtyError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = Self::check_entry(&mut map, pty_id, owner, generation)?;
        entry.attached_conn = None;
        Ok(())
    }

    pub fn close(&self, pty_id: &str, owner: &PtyOwner, generation: u64) -> Result<(), PtyError> {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let _ = Self::check_entry(&mut map, pty_id, owner, generation)?;
        let removed = map.remove(pty_id);
        drop(removed);
        Ok(())
    }
}

#[cfg(not(unix))]
fn spawn_native_pty(
    _workspace_root: &Path,
    _cols: u16,
    _rows: u16,
    _ring: Arc<Mutex<PtyRingBuffer>>,
) -> Result<Box<dyn PtyBackendHandle>, PtyError> {
    Err(PtyError::Unsupported(
        "native PTY terminal requires Unix (explicitly unsupported on Windows)".into(),
    ))
}

#[cfg(unix)]
fn spawn_native_pty(
    workspace_root: &Path,
    cols: u16,
    rows: u16,
    ring: Arc<Mutex<PtyRingBuffer>>,
) -> Result<Box<dyn PtyBackendHandle>, PtyError> {
    use std::ffi::CString;
    use std::io::{Read, Write};
    use std::os::unix::io::{FromRawFd, RawFd};
    use std::sync::atomic::{AtomicBool, Ordering};

    if !workspace_root.is_dir() {
        return Err(PtyError::InvalidParams(format!(
            "workspace root '{}' is not a directory",
            workspace_root.display()
        )));
    }
    let mut master_fd: RawFd = -1;
    let mut slave_fd: RawFd = -1;
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid pointers to stack-allocated fds and winsize.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws as *const libc::winsize as *mut libc::winsize,
        )
    };
    if rc != 0 {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    let c_shell = CString::new(shell).unwrap_or_else(|_| CString::new("/bin/sh").unwrap());
    let c_dir = CString::new(workspace_root.to_string_lossy().as_bytes())
        .map_err(|_| PtyError::InvalidParams("workspace path contains NUL byte".into()))?;
    // SAFETY: standard fork/setsid/dup2/execv into the allocated PTY slave.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        // SAFETY: closing fds owned by parent on fork failure.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::close(slave_fd);
        }
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    if pid == 0 {
        // SAFETY: child process setting up controlling PTY and exec'ing shell.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::setsid();
            libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave_fd, 0);
            libc::dup2(slave_fd, 1);
            libc::dup2(slave_fd, 2);
            if slave_fd > 2 {
                libc::close(slave_fd);
            }
            let _ = libc::chdir(c_dir.as_ptr());
            let argv = [c_shell.as_ptr(), std::ptr::null()];
            libc::execv(c_shell.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }
    // SAFETY: parent closes slave fd and duplicates master fd for reader thread.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let reader_fd = unsafe {
        libc::close(slave_fd);
        libc::dup(master_fd)
    };
    if reader_fd < 0 {
        // SAFETY: clean up master fd and child process group.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::killpg(pid, libc::SIGKILL);
        }
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    // SAFETY: both fds are owned exclusively by these File handles.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut reader = unsafe { std::fs::File::from_raw_fd(reader_fd) };
    // SAFETY: master_fd is owned exclusively by this File handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let writer = unsafe { std::fs::File::from_raw_fd(master_fd) };

    std::thread::Builder::new()
        .name(format!("pty-reader-{pid}"))
        .spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        ring.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(&buf[..n]);
                    }
                }
            }
        })
        .ok();

    struct UnixPtyHandle {
        pid: libc::pid_t,
        writer: Mutex<std::fs::File>,
        master_fd: RawFd,
        terminated: AtomicBool,
    }

    impl PtyBackendHandle for UnixPtyHandle {
        fn write_all(&self, data: &[u8]) -> Result<(), PtyError> {
            let mut f = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            f.write_all(data).map_err(|e| PtyError::Io(e.to_string()))
        }

        fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError> {
            let ws = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: valid master_fd and winsize pointer.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let rc = unsafe { libc::ioctl(self.master_fd, libc::TIOCSWINSZ as _, &ws) };
            if rc != 0 {
                return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
            }
            Ok(())
        }

        fn terminate(&self) {
            if !self.terminated.swap(true, Ordering::AcqRel) {
                // SAFETY: terminating child process group created by setsid().
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                unsafe {
                    libc::killpg(self.pid, libc::SIGHUP);
                    libc::killpg(self.pid, libc::SIGKILL);
                    let mut status: libc::c_int = 0;
                    libc::waitpid(self.pid, &mut status, libc::WNOHANG);
                }
            }
        }
    }

    Ok(Box::new(UnixPtyHandle {
        pid,
        writer: Mutex::new(writer),
        master_fd,
        terminated: AtomicBool::new(false),
    }))
}
