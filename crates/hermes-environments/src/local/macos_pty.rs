use std::ffi::{CStr, CString};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::process::Stdio;
use std::sync::Arc;

use tokio::process::{Child, Command as TokioCommand};
use tokio::task::JoinHandle;

use super::process_tree::{self, ProcessTree};

pub(super) struct MacosPtyStdin {
    master: Arc<OwnedFd>,
    slave_path: CString,
    last_byte: Option<u8>,
    #[cfg(test)]
    close_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl MacosPtyStdin {
    pub(super) async fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        let master = self.master.try_clone()?;
        let bytes = data.to_vec();
        tokio::task::spawn_blocking(move || std::fs::File::from(master).write_all(&bytes))
            .await
            .map_err(|err| io::Error::other(format!("PTY stdin write task failed: {err}")))??;
        if let Some(&last) = data.last() {
            self.last_byte = Some(last);
        }
        Ok(())
    }

    pub(super) async fn close(&self) -> io::Result<()> {
        let master = Arc::clone(&self.master);
        let slave_path = self.slave_path.clone();
        let last_byte = self.last_byte;
        #[cfg(test)]
        let close_hook = self.close_hook.clone();
        tokio::task::spawn_blocking(move || {
            // SAFETY: `slave_path` is NUL-terminated; O_NOCTTY avoids acquiring
            // a controlling terminal, O_NONBLOCK avoids blocking if closed and
            // O_CLOEXEC prevents concurrent `fork`+`exec` children inheriting `sfd`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let sfd = unsafe {
                libc::open(
                    slave_path.as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if sfd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `sfd` is a newly opened descriptor owned by this scope.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let slave = unsafe { OwnedFd::from_raw_fd(sfd) };
            #[cfg(test)]
            if let Some(hook) = close_hook {
                hook();
            }
            send_silent_pty_eof_fd(master.as_fd(), slave.as_raw_fd(), last_byte)
        })
        .await
        .map_err(|err| io::Error::other(format!("PTY stdin close task failed: {err}")))?
    }
}

pub(super) fn spawn(
    cmd: &mut TokioCommand,
    piped_stdin: bool,
    mut on_chunk: impl FnMut(&[u8]) + Send + 'static,
) -> io::Result<(Child, ProcessTree, JoinHandle<()>, Option<MacosPtyStdin>)> {
    use std::os::unix::process::CommandExt;

    let (master, slave, slave_path) = openpty_cloexec()?;
    let (cancel_rx, cancel_tx) = pipe_cloexec()?;
    // Clone before spawning so an `EMFILE` failure cannot leak an unreaped
    // child; `OwnedFd::try_clone` sets `FD_CLOEXEC`.
    let reader_fd = master.try_clone()?;

    let slave_keepalive = if !piped_stdin {
        Some(slave.try_clone()?)
    } else {
        None
    };
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));

    // Attach the PTY slave as the child's controlling terminal in a new
    // session and foreground process group so `/dev/tty` opens cleanly.
    // `spawn_in_own_session` skips `.process_group(0)` so `setsid()` will not
    // fail with `EPERM` on an already group-leading child.
    // SAFETY: `setsid`, `ioctl(TIOCSCTTY)` and `tcsetpgrp` are async-signal-safe
    // on macOS and run between `fork` and `exec` after FD 0 is duped to `slave`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        cmd.as_std_mut().pre_exec(|| {
            let sid = libc::setsid();
            if sid == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_ulong, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::tcsetpgrp(libc::STDIN_FILENO, sid) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let spawned = process_tree::spawn_in_own_session(cmd);
    // Clear the parent's `Stdio::Fd(slave)` copies held on `cmd` so only the
    // child keeps the slave open once `spawn` returns.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (mut child, tree) = spawned?;

    let pty_stdin = if let Some(keepalive) = slave_keepalive {
        if let Err(err) = send_silent_pty_eof_fd(master.as_fd(), keepalive.as_raw_fd(), None) {
            let _ = tree.kill();
            let _ = child.start_kill();
            return Err(err);
        }
        drop(keepalive);
        None
    } else {
        Some(MacosPtyStdin {
            master: Arc::clone(&master),
            slave_path,
            last_byte: None,
            #[cfg(test)]
            close_hook: None,
        })
    };

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let mut reader_file = std::fs::File::from(reader_fd);
    if let Err(err) = std::thread::Builder::new()
        .name("macos-pty-reader".into())
        .spawn(move || {
            read_pty_output(&mut reader_file, &cancel_rx, &mut on_chunk);
            drop(reader_file);
            drop(cancel_rx);
            let _ = done_tx.send(());
        })
    {
        let _ = tree.kill();
        let _ = child.start_kill();
        return Err(err);
    }
    let stdout_task = tokio::spawn(async move {
        let _cancel = cancel_tx;
        let _ = done_rx.await;
    });

    Ok((child, tree, stdout_task, pty_stdin))
}

fn read_pty_output(
    reader_file: &mut std::fs::File,
    cancel_rx: &OwnedFd,
    on_chunk: &mut impl FnMut(&[u8]),
) {
    let mut buf = [0_u8; 4096];
    loop {
        let mut fds = [
            libc::pollfd {
                fd: reader_file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: cancel_rx.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: valid two-element `pollfd` array with open descriptors.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let polled = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) };
        if polled < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            let note = format!("\n[stream read error: {err}]");
            on_chunk(note.as_bytes());
            break;
        }
        if fds[1].revents != 0 {
            break;
        }
        if fds[0].revents != 0 {
            match reader_file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => on_chunk(&buf[..n]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.raw_os_error() == Some(libc::EIO) => break,
                Err(err) => {
                    let note = format!("\n[stream read error: {err}]");
                    on_chunk(note.as_bytes());
                    break;
                }
            }
        }
    }
}

fn openpty_cloexec() -> io::Result<(Arc<OwnedFd>, OwnedFd, CString)> {
    let _guard = process_tree::lock_fd_allocation();
    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;
    let mut name_buf = [0 as libc::c_char; 128];
    // SAFETY: valid pointers and sized buffer for macOS `openpty(3)`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe {
        libc::openpty(
            &mut master_raw,
            &mut slave_raw,
            name_buf.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openpty` returned two new open file descriptors.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let master = Arc::new(unsafe { OwnedFd::from_raw_fd(master_raw) });
    // SAFETY: `slave_raw` is owned until dropped after child spawn.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };
    set_cloexec(master.as_raw_fd())?;
    set_cloexec(slave.as_raw_fd())?;
    name_buf[name_buf.len() - 1] = 0;
    // SAFETY: `name_buf` is NUL-terminated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let slave_path = unsafe { CStr::from_ptr(name_buf.as_ptr()) }.to_owned();
    Ok((master, slave, slave_path))
}

fn set_cloexec(fd: RawFd) -> io::Result<()> {
    // SAFETY: `fcntl(F_SETFD)` operates only on an open descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn pipe_cloexec() -> io::Result<(OwnedFd, OwnedFd)> {
    let _guard = process_tree::lock_fd_allocation();
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` has space for two `c_int` descriptors.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe` returned two new open file descriptors.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rx = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `pipe` returned two new open file descriptors.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let tx = unsafe { OwnedFd::from_raw_fd(fds[1]) };
    set_cloexec(rx.as_raw_fd())?;
    set_cloexec(tx.as_raw_fd())?;
    Ok((rx, tx))
}

fn get_termios(slave_fd: RawFd) -> io::Result<libc::termios> {
    // SAFETY: zeroed `termios` is immediately populated by `tcgetattr`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut attrs: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `slave_fd` is an open PTY slave descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::tcgetattr(slave_fd, &mut attrs) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(attrs)
}

fn set_termios(slave_fd: RawFd, attrs: &libc::termios) -> io::Result<()> {
    // SAFETY: `slave_fd` and `attrs` are valid; `TCSANOW` leaves queued bytes intact.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::tcsetattr(slave_fd, libc::TCSANOW, attrs) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Restores `cleared_echo` (`ECHO` / `ECHONL`) onto the live slave termios
/// after writing `VEOF`, preserving transitions out of canonical mode (`stty
/// -icanon -echo`) and non-`ECHO` child edits (`stty -echoe`, `VINTR`,
/// `OPOST`, `ISIG`).
///
/// Best-effort POSIX `termios` contract: because `ECHO | ECHONL` must be
/// cleared briefly across the microsecond `VEOF` write window on the shared
/// canonical PTY slave (`[ -t 0 ]`) to avoid echoing `^D\x08\x08`, `tcgetattr`
/// cannot distinguish `ECHO` still being suppressed by us from a concurrent
/// canonical `stty -echo` inside that EOF write window.
fn restore_echo_preserving_child_termios(
    slave_fd: RawFd,
    cleared_echo: libc::tcflag_t,
) -> io::Result<()> {
    let mut live = get_termios(slave_fd)?;
    if (live.c_lflag & libc::ICANON) == 0 || (live.c_lflag & cleared_echo) == cleared_echo {
        return Ok(());
    }
    live.c_lflag |= cleared_echo;
    set_termios(slave_fd, &live)
}

/// Sends canonical `VEOF` to `master` whilst briefly suppressing `ECHO | ECHONL`
/// on `slave_fd` so `^D\x08\x08` is not echoed, then restores echo under the
/// best-effort POSIX `termios` contract in
/// [`restore_echo_preserving_child_termios`].
fn send_silent_pty_eof_fd(
    master: BorrowedFd<'_>,
    slave_fd: RawFd,
    last_byte: Option<u8>,
) -> io::Result<()> {
    send_silent_pty_eof_with_hook(master, slave_fd, last_byte, || {})
}

fn send_silent_pty_eof_with_hook(
    master: BorrowedFd<'_>,
    slave_fd: RawFd,
    last_byte: Option<u8>,
    between_eof_and_restore: impl FnOnce(),
) -> io::Result<()> {
    let orig = get_termios(slave_fd)?;
    let disabled = libc::_POSIX_VDISABLE as libc::cc_t;
    let veof = orig.c_cc[libc::VEOF];
    if (orig.c_lflag & libc::ICANON) == 0 || veof == disabled {
        return Ok(());
    }
    let echo_mask = libc::ECHO | libc::ECHONL;
    let cleared_echo = orig.c_lflag & echo_mask;
    if cleared_echo != 0 {
        let mut silent = orig;
        silent.c_lflag &= !echo_mask;
        set_termios(slave_fd, &silent)?;
    }
    let write_result = (|| -> io::Result<()> {
        let cloned = master.try_clone_to_owned()?;
        let mut master_file = std::fs::File::from(cloned);
        // Canonical mode treats one VEOF after a partial line as flush-only; send
        // a second VEOF when the last stdin byte did not terminate the line.
        let double_eof = last_byte.is_some_and(|b| !matches!(b, b'\n' | b'\r') && b != veof);
        let count = if double_eof { 2 } else { 1 };
        for _ in 0..count {
            master_file.write_all(std::slice::from_ref(&veof))?;
        }
        Ok(())
    })();
    between_eof_and_restore();
    let restore_result = if cleared_echo != 0 {
        restore_echo_preserving_child_termios(slave_fd, cleared_echo)
    } else {
        Ok(())
    };
    write_result?;
    restore_result
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_terminal;
