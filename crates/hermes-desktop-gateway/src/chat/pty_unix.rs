//! Unix native PTY backend with `O_CLOEXEC` startup error propagation, propagated reader-thread
//! creation errors and `EINTR`-safe blocking child reaping (PR M4).

use std::ffi::CString;
use std::io::{Read, Write};
use std::os::unix::io::{FromRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::pty_buffer::{PtyError, PtyRingBuffer};
use super::pty_manager::PtyBackendHandle;

fn reap_child_blocking(pid: libc::pid_t) {
    let mut status: libc::c_int = 0;
    loop {
        // SAFETY: waiting on child pid owned by this PTY handle.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::waitpid(pid, &mut status, 0) };
        if rc >= 0 {
            break;
        }
        if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
    }
}

fn kill_and_reap(pid: libc::pid_t) {
    // SAFETY: terminating child process group created by setsid() and reaping it.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        libc::killpg(pid, libc::SIGHUP);
        libc::killpg(pid, libc::SIGKILL);
    }
    reap_child_blocking(pid);
}

fn set_cloexec(fd: RawFd) -> Result<(), PtyError> {
    // SAFETY: valid pipe fd owned by current process.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    // SAFETY: setting FD_CLOEXEC on owned pipe fd.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    Ok(())
}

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
            kill_and_reap(self.pid);
        }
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

    let mut err_pipe: [RawFd; 2] = [-1, -1];
    // SAFETY: valid two-element fd array for startup error pipe.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::pipe(err_pipe.as_mut_ptr()) } != 0 {
        let err = std::io::Error::last_os_error().to_string();
        // SAFETY: closing owned PTY fds on pipe failure.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::close(slave_fd);
        }
        return Err(PtyError::Io(err));
    }
    if let Err(err) = set_cloexec(err_pipe[0]).and_then(|()| set_cloexec(err_pipe[1])) {
        // SAFETY: closing owned fds on fcntl failure.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::close(slave_fd);
            libc::close(err_pipe[0]);
            libc::close(err_pipe[1]);
        }
        return Err(err);
    }

    // SAFETY: standard fork/setsid/dup2/execv into the allocated PTY slave.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let err = std::io::Error::last_os_error().to_string();
        // SAFETY: closing fds owned by parent on fork failure.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::close(slave_fd);
            libc::close(err_pipe[0]);
            libc::close(err_pipe[1]);
        }
        return Err(PtyError::Io(err));
    }
    if pid == 0 {
        // SAFETY: child process setting up controlling PTY and exec'ing shell.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(master_fd);
            libc::close(err_pipe[0]);
            libc::setsid();
            libc::ioctl(slave_fd, libc::TIOCSCTTY as _, 0);
            libc::dup2(slave_fd, 0);
            libc::dup2(slave_fd, 1);
            libc::dup2(slave_fd, 2);
            if slave_fd > 2 {
                libc::close(slave_fd);
            }
            if libc::chdir(c_dir.as_ptr()) != 0 {
                let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(1);
                let bytes = code.to_ne_bytes();
                let _ = libc::write(err_pipe[1], bytes.as_ptr().cast(), bytes.len());
                libc::_exit(126);
            }
            let argv = [c_shell.as_ptr(), std::ptr::null()];
            libc::execv(c_shell.as_ptr(), argv.as_ptr());
            let code = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(127);
            let bytes = code.to_ne_bytes();
            let _ = libc::write(err_pipe[1], bytes.as_ptr().cast(), bytes.len());
            libc::_exit(127);
        }
    }

    // SAFETY: parent closes slave fd and write end of error pipe.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        libc::close(slave_fd);
        libc::close(err_pipe[1]);
    }
    let mut child_err = [0u8; 4];
    // SAFETY: reading child startup status from owned pipe read end.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let n = unsafe { libc::read(err_pipe[0], child_err.as_mut_ptr().cast(), child_err.len()) };
    // SAFETY: closing pipe read end after checking child startup status.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { libc::close(err_pipe[0]) };
    if n > 0 {
        let errno = if n == 4 {
            i32::from_ne_bytes(child_err)
        } else {
            libc::EIO
        };
        // SAFETY: closing master fd before reaping failed child.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::close(master_fd) };
        reap_child_blocking(pid);
        return Err(PtyError::Io(format!(
            "PTY child startup failed: {}",
            std::io::Error::from_raw_os_error(errno)
        )));
    }

    // SAFETY: duplicating master fd for reader thread.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let reader_fd = unsafe { libc::dup(master_fd) };
    if reader_fd < 0 {
        let err = std::io::Error::last_os_error().to_string();
        // SAFETY: closing master fd on dup failure before reaping child.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::close(master_fd) };
        kill_and_reap(pid);
        return Err(PtyError::Io(err));
    }
    // SAFETY: both fds are owned exclusively by these File handles.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut reader = unsafe { std::fs::File::from_raw_fd(reader_fd) };
    // SAFETY: master_fd is owned exclusively by this File handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let writer = unsafe { std::fs::File::from_raw_fd(master_fd) };

    if let Err(err) = std::thread::Builder::new()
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
    {
        drop(writer);
        kill_and_reap(pid);
        return Err(PtyError::Io(format!(
            "failed to spawn PTY reader thread: {err}"
        )));
    }

    Ok(Arc::new(UnixPtyHandle {
        pid,
        writer: Mutex::new(writer),
        master_fd,
        terminated: AtomicBool::new(false),
    }))
}
