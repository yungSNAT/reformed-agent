//! Runs a cron script so that abandoning the run ends every process it
//! started, not only the script.
//!
//! On Unix the script leads its own process group. Its process id, which is
//! also the group's id, stays reserved until the script is reaped, and it is
//! reaped only once the run has finished or its processes have been
//! signalled, so no signal can reach a process that reused the id. On Linux
//! the processes that left the group are found as well, before any is
//! killed: descendants by their parent links, and any process still holding
//! the script's output pipes, which is what keeps an unfinished run open.
//! Each is pinned with a pidfd and checked against the start time it was
//! listed with, so a pid freed and reused in between is not signalled.
//!
//! Not found: a process that left the group, closed or redirected the output
//! pipes and is no longer below the script, such as a daemon that detached
//! itself. That work outlives the run, as it did before this guard existed;
//! only cgroups could reach it, which a cron script is not given.

use std::io;
use std::process::Output;

#[cfg(unix)]
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Spawns `command`, waits for it to exit and its output pipes to close, and
/// returns what it wrote. Dropping the returned future ends the script's
/// whole tree on Unix, and the script itself elsewhere.
pub(crate) async fn run(mut command: Command) -> io::Result<Output> {
    #[cfg(not(unix))]
    {
        command.kill_on_drop(true).output().await
    }
    #[cfg(unix)]
    {
        // The guard kills and reaps the script; tokio must not kill it first,
        // which would orphan its children before they are listed.
        command.process_group(0).kill_on_drop(false);
        let mut child = command.spawn()?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let mut guard = ScriptTreeGuard::new(child, &stdout, &stderr);
        let (stdout, stderr, ()) =
            tokio::try_join!(read_all(stdout), read_all(stderr), guard.exited())?;
        // The script has exited but is not yet reaped: reaping it now only
        // collects its status.
        let status = guard.disarm().wait().await?;
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }
}

#[cfg(unix)]
async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// Owns the unreaped script and kills its tree on drop unless disarmed.
#[cfg(unix)]
struct ScriptTreeGuard {
    child: Option<tokio::process::Child>,
    /// Inodes of the script's output pipes.
    #[cfg(target_os = "linux")]
    pipes: Vec<u64>,
}

#[cfg(unix)]
impl ScriptTreeGuard {
    fn new(
        child: tokio::process::Child,
        stdout: &Option<tokio::process::ChildStdout>,
        stderr: &Option<tokio::process::ChildStderr>,
    ) -> Self {
        #[cfg(target_os = "linux")]
        let pipes = {
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::MetadataExt;
            let fds = [
                stdout.as_ref().map(AsRawFd::as_raw_fd),
                stderr.as_ref().map(AsRawFd::as_raw_fd),
            ];
            fds.into_iter()
                .flatten()
                .filter_map(|fd| std::fs::metadata(format!("/proc/self/fd/{fd}")).ok())
                .map(|meta| meta.ino())
                .collect()
        };
        #[cfg(not(target_os = "linux"))]
        let _ = (stdout, stderr);
        Self {
            child: Some(child),
            #[cfg(target_os = "linux")]
            pipes,
        }
    }

    fn pid(&self) -> Option<rustix::process::Pid> {
        let pid = self.child.as_ref()?.id()?;
        rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)
    }

    /// Waits until the script has exited, leaving it unreaped.
    async fn exited(&self) -> io::Result<()> {
        use tokio::signal::unix::{signal, SignalKind};

        let Some(pid) = self.pid() else {
            return Ok(());
        };
        // Listening before the first check means no exit is missed; without
        // a listener the check is repeated every 100 ms.
        let mut exits = signal(SignalKind::child()).ok();
        loop {
            match has_exited_unreaped(pid) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(rustix::io::Errno::INTR) => continue,
                Err(err) => return Err(err.into()),
            }
            let notified = match exits.as_mut() {
                Some(listener) => listener.recv().await.is_some(),
                None => false,
            };
            if !notified {
                exits = None;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }

    /// The script finished on its own; hand it back to be reaped and leave
    /// whatever it left running alone.
    fn disarm(&mut self) -> tokio::process::Child {
        self.child.take().expect("the guard is disarmed only once")
    }
}

/// Whether `pid` has exited, checked without waiting or reaping. A function
/// of its own so the wait status, which is not `Send` everywhere, is never
/// held across an await.
#[cfg(unix)]
fn has_exited_unreaped(pid: rustix::process::Pid) -> rustix::io::Result<bool> {
    use rustix::process::{waitid, WaitId, WaitIdOptions};

    let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    Ok(waitid(WaitId::Pid(pid), options)?.is_some())
}

#[cfg(unix)]
impl Drop for ScriptTreeGuard {
    fn drop(&mut self) {
        let Some(leader) = self.pid() else {
            return;
        };
        // Listed and pinned first: once the script dies its children are
        // reparented and the links that lead to them are gone.
        #[cfg(target_os = "linux")]
        let escaped = pin_escaped(leader, &self.pipes);
        if let Some(child) = self.child.as_mut() {
            // Reaches the script even if it moved into another group.
            let _ = child.start_kill();
        }
        if let Err(err) = rustix::process::kill_process_group(leader, rustix::process::Signal::KILL)
        {
            if err != rustix::io::Errno::SRCH {
                tracing::warn!(%err, "failed to kill the process group of a cron script");
            }
        }
        #[cfg(target_os = "linux")]
        for pidfd in escaped {
            // Already gone is the expected outcome for group members.
            let _ = rustix::process::pidfd_send_signal(&pidfd, rustix::process::Signal::KILL);
        }
        // Dropping the child hands it to tokio, which reaps it once it has
        // died.
    }
}

/// A process as `/proc/<pid>/stat` describes it.
#[cfg(target_os = "linux")]
struct ProcStat {
    pid: i32,
    parent: i32,
    /// Clock ticks after boot; tells a process from a later one given its pid.
    start: u64,
}

#[cfg(target_os = "linux")]
fn proc_stat(pid: i32) -> Option<ProcStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and parentheses; the fields that
    // matter follow its closing parenthesis: state, parent, then start time
    // as the twentieth.
    let fields: Vec<&str> = stat.rsplit_once(") ")?.1.split(' ').collect();
    Some(ProcStat {
        pid,
        parent: fields.get(1)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

/// Whether `pid` holds one of `pipes` open.
#[cfg(target_os = "linux")]
fn holds_pipe(pid: i32, pipes: &[u64]) -> bool {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    fds.filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
        .any(|target| {
            target
                .to_str()
                .and_then(|t| t.strip_prefix("pipe:[")?.strip_suffix(']')?.parse().ok())
                .is_some_and(|inode: u64| pipes.contains(&inode))
        })
}

/// Pins every process below `leader`, and every process holding its output
/// pipes, with a pidfd.
#[cfg(target_os = "linux")]
fn pin_escaped(leader: rustix::process::Pid, pipes: &[u64]) -> Vec<std::os::fd::OwnedFd> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let me = i32::try_from(std::process::id()).unwrap_or(0);
    let all: Vec<ProcStat> = entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&pid| pid != me)
        .filter_map(proc_stat)
        .collect();
    let leader = leader.as_raw_nonzero().get();
    let mut found: Vec<&ProcStat> = Vec::new();
    let mut parents = vec![leader];
    while let Some(parent) = parents.pop() {
        for process in all.iter().filter(|p| p.parent == parent) {
            if process.pid != leader && !found.iter().any(|f| f.pid == process.pid) {
                found.push(process);
                parents.push(process.pid);
            }
        }
    }
    if !pipes.is_empty() {
        for process in &all {
            if process.pid != leader
                && !found.iter().any(|f| f.pid == process.pid)
                && holds_pipe(process.pid, pipes)
            {
                found.push(process);
            }
        }
    }
    found
        .into_iter()
        .filter_map(|process| {
            let pid = rustix::process::Pid::from_raw(process.pid)?;
            let pidfd =
                rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).ok()?;
            // Pinned now; the start time shows it is still the process that
            // was listed, not a later one given the same pid.
            (proc_stat(process.pid)?.start == process.start).then_some(pidfd)
        })
        .collect()
}
