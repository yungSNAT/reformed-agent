//! Unix native PTY backend with coordinated child reaping, `EINTR`-safe shutdown wake,
//! non-blocking write primitives and deterministic reader-thread teardown (PR M4).

use std::ffi::CString;
use std::os::unix::io::RawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::pty_buffer::{PtyError, PtyRingBuffer};
use super::pty_manager::PtyBackendHandle;
use super::pty_unix_open::{
    close_fds, make_pipe_cloexec, normalize_fd_above_2, open_pty_cloexec, set_nonblock,
    write_child_errno_and_exit,
};

struct ChildState {
    pid: libc::pid_t,
    reaped: bool,
}

fn reap_child_blocking(pid: libc::pid_t) {
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: waiting on un-reaped child pid owned by this PTY handle.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
}

fn kill_and_reap_state(state: &Mutex<ChildState>) {
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    if guard.reaped {
        return;
    }
    let pid = guard.pid;
    // SAFETY: terminating un-reaped child process group (with direct pid fallback).
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        libc::killpg(pid, libc::SIGHUP);
        libc::killpg(pid, libc::SIGKILL);
        libc::kill(pid, libc::SIGKILL);
    }
    reap_child_blocking(pid);
    guard.reaped = true;
}

fn read_child_startup_error(read_fd: RawFd) -> Result<Option<i32>, PtyError> {
    let mut buf = [0u8; 4];
    let mut off = 0;
    loop {
        // SAFETY: reading child startup status from owned pipe read end.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let n = unsafe { libc::read(read_fd, buf[off..].as_mut_ptr().cast(), buf.len() - off) };
        if n == 0 {
            return Ok(if off == 0 {
                None
            } else {
                Some(if off == 4 {
                    i32::from_ne_bytes(buf)
                } else {
                    libc::EIO
                })
            });
        }
        if n > 0 {
            off += n as usize;
            if off == buf.len() {
                return Ok(Some(i32::from_ne_bytes(buf)));
            }
            continue;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(PtyError::Io(format!(
                "startup error pipe read failed: {err}"
            )));
        }
    }
}

struct UnixPtyHandle {
    child: Arc<Mutex<ChildState>>,
    master_fd: RawFd,
    shutdown_tx: RawFd,
    terminated: AtomicBool,
    reader_join: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for UnixPtyHandle {
    fn drop(&mut self) {
        self.terminate();
        close_fds(&[self.master_fd, self.shutdown_tx]);
    }
}

impl PtyBackendHandle for UnixPtyHandle {
    fn wait_writable(&self, timeout_ms: u32) -> Result<bool, PtyError> {
        if self.terminated.load(Ordering::Acquire) {
            return Err(PtyError::StaleAttachment {
                expected: 0,
                actual: 0,
            });
        }
        let mut pfd = libc::pollfd {
            fd: self.master_fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        // SAFETY: valid single pollfd pointer with bounded timeout.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let prc = unsafe { libc::poll(&mut pfd, 1, timeout_ms as libc::c_int) };
        if prc == 0 {
            return Ok(false);
        }
        if prc < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                return Ok(false);
            }
            return Err(PtyError::Io(err.to_string()));
        }
        Ok(true)
    }

    fn try_write_nonblock(&self, data: &[u8]) -> Result<usize, PtyError> {
        if self.terminated.load(Ordering::Acquire) {
            return Err(PtyError::StaleAttachment {
                expected: 0,
                actual: 0,
            });
        }
        // SAFETY: single non-blocking write to O_NONBLOCK master_fd.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let n = unsafe { libc::write(self.master_fd, data.as_ptr().cast(), data.len()) };
        if n > 0 {
            return Ok(n as usize);
        }
        let err = std::io::Error::last_os_error();
        if matches!(
            err.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        ) {
            return Ok(0);
        }
        Err(PtyError::Io(err.to_string()))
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
        if unsafe { libc::ioctl(self.master_fd, libc::TIOCSWINSZ as _, &ws) } != 0 {
            return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
        }
        Ok(())
    }

    fn terminate(&self) {
        if !self.terminated.swap(true, Ordering::AcqRel) {
            let wake = [1u8; 1];
            loop {
                // SAFETY: non-blocking EINTR-safe wake byte to owned shutdown_tx pipe.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                let n = unsafe { libc::write(self.shutdown_tx, wake.as_ptr().cast(), wake.len()) };
                if n > 0 {
                    break;
                }
                if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    break;
                }
            }
            kill_and_reap_state(&self.child);
            if let Some(handle) = self
                .reader_join
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
            {
                let _ = handle.join();
            }
        }
    }
}

fn run_reader_loop(
    reader_fd: RawFd,
    shutdown_rx: RawFd,
    child: Arc<Mutex<ChildState>>,
    ring: Arc<Mutex<PtyRingBuffer>>,
) {
    let mut buf = [0u8; 4096];
    let mut pfds = [
        libc::pollfd {
            fd: reader_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: shutdown_rx,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        pfds[0].revents = 0;
        pfds[1].revents = 0;
        // SAFETY: valid two-element pollfd array.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let prc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if prc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if pfds[1].revents != 0 {
            break;
        }
        if (pfds[0].revents & libc::POLLIN) != 0 {
            // SAFETY: reading from owned reader_fd.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let n = unsafe { libc::read(reader_fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                ring.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(&buf[..n as usize]);
                continue;
            }
            if n < 0
                && matches!(
                    std::io::Error::last_os_error().kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                )
            {
                continue;
            }
            break;
        }
        if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
            break;
        }
    }
    close_fds(&[reader_fd, shutdown_rx]);
    let mut guard = child.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.reaped {
        let mut status: libc::c_int = 0;
        // SAFETY: coordinated non-blocking reap under ChildState mutex.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::waitpid(guard.pid, &mut status, libc::WNOHANG) };
        if rc > 0
            || (rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD))
        {
            guard.reaped = true;
        }
    }
}

pub(super) fn spawn_native_pty(
    workspace_root: &Path,
    cols: u16,
    rows: u16,
    ring: Arc<Mutex<PtyRingBuffer>>,
    shell_override: Option<&str>,
) -> Result<Arc<dyn PtyBackendHandle>, PtyError> {
    if !workspace_root.is_dir() {
        return Err(PtyError::InvalidParams(format!(
            "workspace root '{}' is not a directory",
            workspace_root.display()
        )));
    }
    let shell = match shell_override {
        Some(s) => s.to_owned(),
        None => std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned()),
    };
    let c_shell = CString::new(shell)
        .map_err(|_| PtyError::InvalidParams("SHELL contains NUL byte".into()))?;
    let c_dir = CString::new(workspace_root.to_string_lossy().as_bytes())
        .map_err(|_| PtyError::InvalidParams("workspace path contains NUL byte".into()))?;

    let (master_fd, slave_fd) = open_pty_cloexec(cols, rows)?;
    let err_pipe = match make_pipe_cloexec() {
        Ok(fds) => fds,
        Err(err) => {
            close_fds(&[master_fd, slave_fd]);
            return Err(err);
        }
    };

    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    let fork_guard = super::pty_unix_open::FORK_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // SAFETY: standard fork/setsid/dup2/execv into allocated PTY slave.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let pid = unsafe { libc::fork() };
    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    drop(fork_guard);

    if pid < 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd, slave_fd, err_pipe[0], err_pipe[1]]);
        return Err(PtyError::Io(err));
    }
    if pid == 0 {
        // SAFETY: child process normalizes fds > 2, attaches controlling PTY and execs shell.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            close_fds(&[master_fd, err_pipe[0]]);
            let err_write = normalize_fd_above_2(err_pipe[1], err_pipe[1]);
            let slave_fd = normalize_fd_above_2(slave_fd, err_write);
            if libc::setsid() < 0 || libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) < 0 {
                write_child_errno_and_exit(err_write, 126);
            }
            for target_fd in [0, 1, 2] {
                if libc::dup2(slave_fd, target_fd) < 0 {
                    write_child_errno_and_exit(err_write, 126);
                }
            }
            libc::close(slave_fd);
            if libc::chdir(c_dir.as_ptr()) != 0 {
                write_child_errno_and_exit(err_write, 126);
            }
            let argv = [c_shell.as_ptr(), std::ptr::null()];
            libc::execv(c_shell.as_ptr(), argv.as_ptr());
            write_child_errno_and_exit(err_write, 127);
        }
    }

    let child = Arc::new(Mutex::new(ChildState { pid, reaped: false }));
    close_fds(&[slave_fd, err_pipe[1]]);
    let startup_res = read_child_startup_error(err_pipe[0]);
    close_fds(&[err_pipe[0]]);
    match startup_res {
        Ok(None) => {}
        Ok(Some(errno)) => {
            close_fds(&[master_fd]);
            kill_and_reap_state(&child);
            return Err(PtyError::Io(format!(
                "PTY child startup failed: {}",
                std::io::Error::from_raw_os_error(errno)
            )));
        }
        Err(err) => {
            close_fds(&[master_fd]);
            kill_and_reap_state(&child);
            return Err(err);
        }
    }

    // SAFETY: atomic CLOEXEC duplicate of master_fd for reader thread.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let reader_fd = unsafe { libc::fcntl(master_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if reader_fd < 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd]);
        kill_and_reap_state(&child);
        return Err(PtyError::Io(err));
    }
    let shutdown_pipe = match make_pipe_cloexec().and_then(|fds| {
        if let Err(e) = set_nonblock(fds[1]) {
            close_fds(&fds);
            return Err(e);
        }
        Ok(fds)
    }) {
        Ok(fds) => fds,
        Err(err) => {
            close_fds(&[reader_fd, master_fd]);
            kill_and_reap_state(&child);
            return Err(err);
        }
    };

    let (shutdown_rx, shutdown_tx) = (shutdown_pipe[0], shutdown_pipe[1]);
    let child_for_reader = Arc::clone(&child);
    let reader_join = match std::thread::Builder::new()
        .name(format!("pty-reader-{pid}"))
        .spawn(move || run_reader_loop(reader_fd, shutdown_rx, child_for_reader, ring))
    {
        Ok(handle) => handle,
        Err(err) => {
            close_fds(&[reader_fd, shutdown_rx, shutdown_tx, master_fd]);
            kill_and_reap_state(&child);
            return Err(PtyError::Io(format!(
                "failed to spawn PTY reader thread: {err}"
            )));
        }
    };

    Ok(Arc::new(UnixPtyHandle {
        child,
        master_fd,
        shutdown_tx,
        terminated: AtomicBool::new(false),
        reader_join: Mutex::new(Some(reader_join)),
    }))
}
