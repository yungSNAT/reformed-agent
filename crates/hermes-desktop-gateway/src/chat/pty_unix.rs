//! Unix native PTY backend with atomic `CLOEXEC` descriptors, checked child setup,
//! `O_CLOEXEC` startup error propagation, non-blocking cancellable writes and deterministic
//! reader-thread teardown (PR M4).

use std::ffi::CString;
use std::os::unix::io::RawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::pty_buffer::{PtyError, PtyRingBuffer};
use super::pty_manager::PtyBackendHandle;

fn close_fds(fds: &[RawFd]) {
    for &fd in fds {
        if fd >= 0 {
            // SAFETY: closing owned raw fd.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { libc::close(fd) };
        }
    }
}

fn reap_child_blocking(pid: libc::pid_t) {
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: waiting on child pid owned by this PTY handle.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
}

fn kill_and_reap(pid: libc::pid_t) {
    // SAFETY: terminating child process group (and direct pid fallback if setsid failed).
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        libc::killpg(pid, libc::SIGHUP);
        libc::killpg(pid, libc::SIGKILL);
        libc::kill(pid, libc::SIGKILL);
    }
    reap_child_blocking(pid);
}

fn set_fd_flag(
    fd: RawFd,
    get_cmd: libc::c_int,
    set_cmd: libc::c_int,
    bit: libc::c_int,
) -> Result<(), PtyError> {
    // SAFETY: valid owned fd for fcntl flag update.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let flags = unsafe { libc::fcntl(fd, get_cmd) };
    if flags < 0 {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    // SAFETY: setting requested flag bit on owned fd.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::fcntl(fd, set_cmd, flags | bit) } < 0 {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    Ok(())
}

fn set_cloexec(fd: RawFd) -> Result<(), PtyError> {
    set_fd_flag(fd, libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC)
}

fn set_nonblock(fd: RawFd) -> Result<(), PtyError> {
    set_fd_flag(fd, libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK)
}

fn make_pipe_cloexec() -> Result<[RawFd; 2], PtyError> {
    let mut fds: [RawFd; 2] = [-1, -1];
    #[cfg(target_os = "linux")]
    {
        // SAFETY: valid two-element fd array for atomic CLOEXEC pipe2.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
        }
        return Ok(fds);
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: valid two-element fd array for pipe.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
        }
        if let Err(err) = set_cloexec(fds[0]).and_then(|()| set_cloexec(fds[1])) {
            close_fds(&fds);
            return Err(err);
        }
        Ok(fds)
    }
}

unsafe fn write_child_errno_and_exit(fd: RawFd, exit_code: libc::c_int) -> ! {
    let code = std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO);
    let bytes = code.to_ne_bytes();
    let mut off = 0;
    while off < bytes.len() {
        let n = libc::write(fd, bytes[off..].as_ptr().cast(), bytes.len() - off);
        if n > 0 {
            off += n as usize;
        } else if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
    libc::_exit(exit_code);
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
    pid: libc::pid_t,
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
    fn write_all(
        &self,
        data: &[u8],
        is_still_valid: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<(), PtyError> {
        let mut off = 0;
        while off < data.len() {
            if self.terminated.load(Ordering::Acquire) || !is_still_valid() {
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
            // SAFETY: valid single pollfd pointer with bounded 25ms timeout.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let prc = unsafe { libc::poll(&mut pfd, 1, 25) };
            if prc == 0 {
                continue;
            }
            if prc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(PtyError::Io(err.to_string()));
            }
            if self.terminated.load(Ordering::Acquire) || !is_still_valid() {
                return Err(PtyError::StaleAttachment {
                    expected: 0,
                    actual: 0,
                });
            }
            // SAFETY: non-blocking write to owned master_fd.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let n = unsafe {
                libc::write(
                    self.master_fd,
                    data[off..].as_ptr().cast(),
                    data.len() - off,
                )
            };
            if n > 0 {
                off += n as usize;
                continue;
            }
            let err = std::io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(libc::EAGAIN | libc::EWOULDBLOCK | libc::EINTR)
            ) {
                continue;
            }
            return Err(PtyError::Io(err.to_string()));
        }
        Ok(())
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
            // SAFETY: non-blocking wake byte to owned shutdown_tx pipe.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                let _ = libc::write(self.shutdown_tx, wake.as_ptr().cast(), wake.len());
            }
            kill_and_reap(self.pid);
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
    pid: libc::pid_t,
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
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EINTR | libc::EAGAIN | libc::EWOULDBLOCK)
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
    // SAFETY: best-effort non-blocking reap if child already exited naturally.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let mut status: libc::c_int = 0;
        let _ = libc::waitpid(pid, &mut status, libc::WNOHANG);
    }
}

pub(super) fn spawn_native_pty(
    workspace_root: &Path,
    cols: u16,
    rows: u16,
    ring: Arc<Mutex<PtyRingBuffer>>,
) -> Result<Arc<dyn PtyBackendHandle>, PtyError> {
    if !workspace_root.is_dir() {
        return Err(PtyError::InvalidParams(format!(
            "workspace root '{}' is not a directory",
            workspace_root.display()
        )));
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    let c_shell = CString::new(shell)
        .map_err(|_| PtyError::InvalidParams("SHELL contains NUL byte".into()))?;
    let c_dir = CString::new(workspace_root.to_string_lossy().as_bytes())
        .map_err(|_| PtyError::InvalidParams("workspace path contains NUL byte".into()))?;

    let (mut master_fd, mut slave_fd): (RawFd, RawFd) = (-1, -1);
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: valid pointers to stack-allocated fds and winsize.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &ws as *const libc::winsize as *mut libc::winsize,
        )
    } != 0
    {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    if let Err(err) = set_cloexec(master_fd)
        .and_then(|()| set_cloexec(slave_fd))
        .and_then(|()| set_nonblock(master_fd))
    {
        close_fds(&[master_fd, slave_fd]);
        return Err(err);
    }
    let err_pipe = match make_pipe_cloexec() {
        Ok(fds) => fds,
        Err(err) => {
            close_fds(&[master_fd, slave_fd]);
            return Err(err);
        }
    };

    // SAFETY: standard fork/setsid/dup2/execv into allocated PTY slave.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd, slave_fd, err_pipe[0], err_pipe[1]]);
        return Err(PtyError::Io(err));
    }
    if pid == 0 {
        // SAFETY: child process setting up controlling PTY and exec'ing shell.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            close_fds(&[master_fd, err_pipe[0]]);
            if libc::setsid() < 0 || libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0) < 0 {
                write_child_errno_and_exit(err_pipe[1], 126);
            }
            for target_fd in [0, 1, 2] {
                if libc::dup2(slave_fd, target_fd) < 0 {
                    write_child_errno_and_exit(err_pipe[1], 126);
                }
            }
            if slave_fd > 2 {
                libc::close(slave_fd);
            }
            if libc::chdir(c_dir.as_ptr()) != 0 {
                write_child_errno_and_exit(err_pipe[1], 126);
            }
            let argv = [c_shell.as_ptr(), std::ptr::null()];
            libc::execv(c_shell.as_ptr(), argv.as_ptr());
            write_child_errno_and_exit(err_pipe[1], 127);
        }
    }

    close_fds(&[slave_fd, err_pipe[1]]);
    let startup_res = read_child_startup_error(err_pipe[0]);
    close_fds(&[err_pipe[0]]);
    match startup_res {
        Ok(None) => {}
        Ok(Some(errno)) => {
            close_fds(&[master_fd]);
            kill_and_reap(pid);
            return Err(PtyError::Io(format!(
                "PTY child startup failed: {}",
                std::io::Error::from_raw_os_error(errno)
            )));
        }
        Err(err) => {
            close_fds(&[master_fd]);
            kill_and_reap(pid);
            return Err(err);
        }
    }

    // SAFETY: atomic CLOEXEC duplicate of master_fd for reader thread.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let reader_fd = unsafe { libc::fcntl(master_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if reader_fd < 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd]);
        kill_and_reap(pid);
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
            kill_and_reap(pid);
            return Err(err);
        }
    };

    let (shutdown_rx, shutdown_tx) = (shutdown_pipe[0], shutdown_pipe[1]);
    let reader_join = match std::thread::Builder::new()
        .name(format!("pty-reader-{pid}"))
        .spawn(move || run_reader_loop(reader_fd, shutdown_rx, pid, ring))
    {
        Ok(handle) => handle,
        Err(err) => {
            close_fds(&[reader_fd, shutdown_rx, shutdown_tx, master_fd]);
            kill_and_reap(pid);
            return Err(PtyError::Io(format!(
                "failed to spawn PTY reader thread: {err}"
            )));
        }
    };

    Ok(Arc::new(UnixPtyHandle {
        pid,
        master_fd,
        shutdown_tx,
        terminated: AtomicBool::new(false),
        reader_join: Mutex::new(Some(reader_join)),
    }))
}
