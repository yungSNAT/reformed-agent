//! Low-level Unix PTY open, atomic `CLOEXEC` pipe creation and child FD normalization (PR M4).

use std::os::unix::io::RawFd;
#[cfg(not(target_os = "linux"))]
use std::sync::Mutex;

use super::pty_buffer::PtyError;

/// Serializes macOS/other Unix `pipe`+`FD_CLOEXEC` setup (which lacks `pipe2`) against `fork()`
/// in `pty_unix.rs` so no concurrent PTY fork can observe an inheritable pipe descriptor.
#[cfg(not(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
pub(super) static FORK_LOCK: Mutex<()> = Mutex::new(());

#[cfg(not(target_os = "linux"))]
static PTSNAME_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn close_fds(fds: &[RawFd]) {
    for &fd in fds {
        if fd >= 0 {
            // SAFETY: closing owned raw fd.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { libc::close(fd) };
        }
    }
}

pub(super) fn set_fd_flag(
    fd: RawFd,
    get_cmd: libc::c_int,
    set_cmd: libc::c_int,
    bit: libc::c_int,
) -> Result<(), PtyError> {
    // SAFETY: valid owned fd for fcntl flag read.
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

pub(super) fn set_nonblock(fd: RawFd) -> Result<(), PtyError> {
    set_fd_flag(fd, libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn set_cloexec(fd: RawFd) -> Result<(), PtyError> {
    set_fd_flag(fd, libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC)
}

pub(super) fn make_pipe_cloexec() -> Result<[RawFd; 2], PtyError> {
    let mut fds: [RawFd; 2] = [-1, -1];
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        // SAFETY: valid two-element fd array for atomic CLOEXEC pipe2.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
        }
        return Ok(fds);
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        // macOS lacks pipe2; serialize pipe + FD_CLOEXEC under FORK_LOCK.
        let _guard = FORK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: valid two-element fd array for pipe serialized against PTY fork.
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

fn slave_pty_path(master_fd: RawFd) -> Result<std::ffi::CString, PtyError> {
    #[cfg(target_os = "linux")]
    {
        let mut buf = [0 as libc::c_char; 256];
        // SAFETY: valid master_fd and stack buffer for ptsname_r.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe { libc::ptsname_r(master_fd, buf.as_mut_ptr(), buf.len()) };
        if rc != 0 {
            return Err(PtyError::Io(
                std::io::Error::from_raw_os_error(rc).to_string(),
            ));
        }
        // SAFETY: ptsname_r NUL-terminates buf on success.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let cstr = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
        Ok(cstr.to_owned())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _guard = PTSNAME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: ptsname serialized under PTSNAME_LOCK and immediately copied.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ptr = unsafe { libc::ptsname(master_fd) };
        if ptr.is_null() {
            return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
        }
        // SAFETY: non-null NUL-terminated string from ptsname under lock.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let cstr = unsafe { std::ffi::CStr::from_ptr(ptr) };
        Ok(cstr.to_owned())
    }
}

/// Opens a Unix PTY master/slave pair with atomic `O_CLOEXEC` on both descriptors and
/// `O_NONBLOCK` on the master descriptor, then sets initial window dimensions.
pub(super) fn open_pty_cloexec(cols: u16, rows: u16) -> Result<(RawFd, RawFd), PtyError> {
    // SAFETY: posix_openpt with O_CLOEXEC and O_NONBLOCK opens a new master PTY atomically.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let master_fd = unsafe {
        libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC | libc::O_NONBLOCK)
    };
    if master_fd < 0 {
        return Err(PtyError::Io(std::io::Error::last_os_error().to_string()));
    }
    // SAFETY: grantpt/unlockpt on newly opened master_fd.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::grantpt(master_fd) } != 0 || unsafe { libc::unlockpt(master_fd) } != 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd]);
        return Err(PtyError::Io(err));
    }
    let slave_path = match slave_pty_path(master_fd) {
        Ok(p) => p,
        Err(err) => {
            close_fds(&[master_fd]);
            return Err(err);
        }
    };
    // SAFETY: opening slave PTY device with O_NOCTTY | O_CLOEXEC.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let slave_fd = unsafe {
        libc::open(
            slave_path.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
        )
    };
    if slave_fd < 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd]);
        return Err(PtyError::Io(err));
    }
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: setting initial window size on owned master_fd.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::ioctl(master_fd, libc::TIOCSWINSZ as _, &ws) } != 0 {
        let err = std::io::Error::last_os_error().to_string();
        close_fds(&[master_fd, slave_fd]);
        return Err(PtyError::Io(err));
    }
    Ok((master_fd, slave_fd))
}

pub(super) unsafe fn write_child_errno_and_exit(fd: RawFd, exit_code: libc::c_int) -> ! {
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

/// Ensures `fd > 2` in the child before `dup2(..., 0..=2)` so `dup2(fd, target)` never sees
/// `fd == target` (which would preserve `FD_CLOEXEC` on standard descriptors).
pub(super) unsafe fn normalize_fd_above_2(fd: RawFd, err_fd: RawFd) -> RawFd {
    if fd <= 2 {
        let moved = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if moved < 0 {
            write_child_errno_and_exit(err_fd, 126);
        }
        libc::close(fd);
        moved
    } else {
        fd
    }
}
