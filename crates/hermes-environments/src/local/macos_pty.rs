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

    pub(super) async fn close(self) -> io::Result<()> {
        let master = Arc::clone(&self.master);
        let slave_path = self.slave_path;
        let last_byte = self.last_byte;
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
                return;
            }
            // SAFETY: `sfd` is a newly opened descriptor owned by this scope.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let slave = unsafe { OwnedFd::from_raw_fd(sfd) };
            send_silent_pty_eof_fd(master.as_fd(), slave.as_raw_fd(), last_byte);
        })
        .await
        .map_err(|err| io::Error::other(format!("PTY stdin close task failed: {err}")))?;
        Ok(())
    }
}

pub(super) fn spawn(
    cmd: &mut TokioCommand,
    piped_stdin: bool,
    mut on_chunk: impl FnMut(&[u8]) + Send + 'static,
) -> io::Result<(Child, ProcessTree, JoinHandle<()>, Option<MacosPtyStdin>)> {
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
    name_buf[name_buf.len() - 1] = 0;
    // SAFETY: `name_buf` is NUL-terminated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let slave_path = unsafe { CStr::from_ptr(name_buf.as_ptr()) }.to_owned();

    set_cloexec(master.as_raw_fd())?;
    set_cloexec(slave.as_raw_fd())?;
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

    let spawned = process_tree::spawn(cmd);
    // Clear the parent's `Stdio::Fd(slave)` copies held on `cmd` so only the
    // child keeps the slave open once `spawn` returns.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (child, tree) = spawned?;

    let pty_stdin = if let Some(keepalive) = slave_keepalive {
        send_silent_pty_eof_fd(master.as_fd(), keepalive.as_raw_fd(), None);
        drop(keepalive);
        None
    } else {
        Some(MacosPtyStdin {
            master: Arc::clone(&master),
            slave_path,
            last_byte: None,
        })
    };

    let mut reader_file = std::fs::File::from(reader_fd);
    let blocking = tokio::task::spawn_blocking(move || {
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
    });
    let stdout_task = tokio::spawn(async move {
        let _cancel = cancel_tx;
        let _ = blocking.await;
    });

    Ok((child, tree, stdout_task, pty_stdin))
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

fn send_silent_pty_eof_fd(master: BorrowedFd<'_>, slave_fd: RawFd, last_byte: Option<u8>) {
    // SAFETY: zeroed `termios` is immediately populated by `tcgetattr`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut orig: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: `slave_fd` is an open PTY slave descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::tcgetattr(slave_fd, &mut orig) } != 0 {
        return;
    }
    let disabled = libc::_POSIX_VDISABLE as libc::cc_t;
    let veof = orig.c_cc[libc::VEOF];
    if (orig.c_lflag & libc::ICANON) == 0 || veof == disabled {
        return;
    }
    let echo_mask = libc::ECHO | libc::ECHONL;
    let had_echo = (orig.c_lflag & echo_mask) != 0;
    if had_echo {
        let mut silent = orig;
        silent.c_lflag &= !echo_mask;
        // SAFETY: `slave_fd` and `silent` are valid; `TCSANOW` leaves queued bytes intact.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let _ = unsafe { libc::tcsetattr(slave_fd, libc::TCSANOW, &silent) };
    }
    if let Ok(cloned) = master.try_clone_to_owned() {
        let mut master_file = std::fs::File::from(cloned);
        // Canonical mode treats one VEOF after a partial line as flush-only; send
        // a second VEOF when the last stdin byte did not terminate the line.
        let double_eof = last_byte.is_some_and(|b| !matches!(b, b'\n' | b'\r') && b != veof);
        let count = if double_eof { 2 } else { 1 };
        for _ in 0..count {
            let _ = master_file.write_all(std::slice::from_ref(&veof));
        }
    }
    if had_echo {
        // SAFETY: restores original `termios` flags after `veof` was processed.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let _ = unsafe { libc::tcsetattr(slave_fd, libc::TCSANOW, &orig) };
    }
}
