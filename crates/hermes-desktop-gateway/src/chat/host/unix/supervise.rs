use std::collections::BTreeMap;
use std::future::Future;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_intelligence::redact::redact_sensitive_text;
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

use super::super::RpcError;
use super::redact::read_capped;
#[cfg(target_os = "linux")]
use super::sweep::{open_pidfd, sweep_session, sweep_session_passes};
use super::BUSY;

const PER_CONNECTION: usize = 2;
const PER_PROCESS: usize = 4;

/// Environment names a child keeps; every other name the gateway holds is dropped.
const KEPT_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TERM",
    "SHELL",
    "TMPDIR",
    "LC_ALL",
    "LC_CTYPE",
    "LC_COLLATE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
];

/// The kept names of `vars`, without any value that looks like a credential.
pub(super) fn kept_env(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.filter(|(name, value)| {
        KEPT_ENV.contains(&name.as_str()) && redact_sensitive_text(value) == *value
    })
    .collect()
}

/// Running children, per connection and in all.
pub(super) static RUNNING: Mutex<BTreeMap<u64, usize>> = Mutex::new(BTreeMap::new());

/// One running child's place in [`RUNNING`], given back when dropped.
pub(super) struct Slot(u64);

impl Slot {
    pub(super) fn take(conn: u64) -> Result<Self, RpcError> {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        let mine = running.get(&conn).copied().unwrap_or(0);
        if mine >= PER_CONNECTION || running.values().sum::<usize>() >= PER_PROCESS {
            return Err((BUSY, "busy".into()));
        }
        running.insert(conn, mine + 1);
        Ok(Self(conn))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        match running.get_mut(&self.0) {
            Some(count) if *count > 1 => *count -= 1,
            _ => {
                running.remove(&self.0);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Exited {
        stdout: String,
        stderr: String,
        code: Option<i32>,
    },
    TimedOut,
    NotStarted(std::io::ErrorKind),
    CleanupIncomplete(String),
    WaitFailed(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum WaitResult {
    Exited,
    TimedOut,
    Failed(String),
}

/// How long output is still read after the child exits: a descendant that escaped the kill
/// can hold the pipes open, and the answer does not wait for it.
const DRAIN: Duration = Duration::from_secs(2);
const REAP_GRACE: Duration = Duration::from_secs(2);

/// Applies the filtered environment, working folder, pipes and session setup to `command`.
fn prepare_command(command: &mut Command, folder: PathBuf) {
    let env =
        kept_env(std::env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        }));
    // Clearing drops the names the caller set as well, so they are put back after.
    let set: Vec<_> = command
        .as_std()
        .get_envs()
        .filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())))
        .collect();
    command
        .env_clear()
        .envs(env)
        .envs(set)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // SAFETY: `new_session` calls only setsid, which is async-signal-safe.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        command.pre_exec(new_session);
    }
}

/// Starts `command` as the leader of its own session and process group, with stdin closed,
/// an environment of the kept names plus those `command` sets (which skip [`kept_env`]'s
/// filter, so a caller sets none that carries a credential), and `folder` as its working
/// folder, under a supervisor task that owns it. The supervisor ends the run when the child
/// exits, `limit` passes or this future is dropped. It then kills the group and, on Linux,
/// every process left in the session before reaping the child, so neither id can be reused
/// under the kill; reads output for at most [`DRAIN`] more; and gives the slot back. A
/// descendant that starts its own session (`setsid`), or on macOS its own process group,
/// survives the run.
pub(super) async fn supervise(
    mut command: Command,
    folder: PathBuf,
    limit: Duration,
    slot: Slot,
) -> Ended {
    // A request past the connection's waiting frames is polled once and, if pending,
    // dropped and answered 'send again'. Waiting here first means that poll starts nothing,
    // so a command that ran is never answered that way.
    tokio::task::yield_now().await;
    prepare_command(&mut command, folder);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => return Ended::NotStarted(err.kind()),
    };
    // A child not yet waited on has its id, and a pid fits in `pid_t`.
    let leader = child
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .expect("a child just started has a pid");
    #[cfg(target_os = "linux")]
    let pidfd = open_pidfd_for_wait_with(leader, open_pidfd);
    let (stop, stopped) = watch::channel(());
    let stdout = tokio::spawn(read_capped(child.stdout.take(), stopped.clone()));
    let stderr = tokio::spawn(read_capped(child.stderr.take(), stopped));
    let (mut answer, answered) = oneshot::channel();
    tokio::spawn(async move {
        #[cfg(target_os = "linux")]
        let wait_res = wait_leader_linux(&mut answer, leader, limit, pidfd).await;
        #[cfg(not(target_os = "linux"))]
        let wait_res = wait_leader_polling(&mut answer, leader, limit).await;
        let ended = finish_run(child, leader, slot, wait_res, stdout, stderr, stop).await;
        let _ = answer.send(ended);
    });
    answered
        .await
        .unwrap_or(Ended::NotStarted(std::io::ErrorKind::Other))
}

#[cfg(target_os = "linux")]
pub(super) fn open_pidfd_for_wait_with(
    leader: i32,
    pin: impl FnOnce(i32) -> std::io::Result<Option<OwnedFd>>,
) -> Result<Option<OwnedFd>, String> {
    match pin(leader) {
        Ok(Some(fd)) => Ok(Some(fd)),
        Ok(None) => Err(format!("child {leader} missing before wait")),
        Err(err) if err.raw_os_error() == Some(libc::ENOSYS) => Ok(None),
        Err(err) => Err(format!("pidfd_open({leader}): {err}")),
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_leader_linux(
    answer: &mut oneshot::Sender<Ended>,
    leader: i32,
    limit: Duration,
    pidfd: Result<Option<OwnedFd>, String>,
) -> WaitResult {
    let fd = match pidfd {
        Ok(Some(fd)) => fd,
        Ok(None) => return wait_leader_polling(answer, leader, limit).await,
        Err(err) => return WaitResult::Failed(err),
    };
    tokio::select! {
        res = wait_pidfd_exit(fd) => match res {
            Ok(()) => WaitResult::Exited,
            Err(err) => WaitResult::Failed(err),
        },
        () = tokio::time::sleep(limit) => WaitResult::TimedOut,
        () = answer.closed() => WaitResult::TimedOut,
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_pidfd_exit(fd: OwnedFd) -> Result<(), String> {
    // SAFETY: `fd` is a valid, open pidfd owned by `AsyncFd` until dropped.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let async_fd = unsafe {
        tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
    }
    .map_err(|err| format!("register pidfd: {err}"))?;
    loop {
        if try_wait_unreaped(libc::P_PIDFD, async_fd.get_ref().as_raw_fd().unsigned_abs())? {
            return Ok(());
        }
        let mut guard = async_fd
            .readable()
            .await
            .expect("tokio IO reactor active while awaiting pidfd");
        guard.clear_ready();
    }
}

pub(super) async fn wait_leader_polling(
    answer: &mut oneshot::Sender<Ended>,
    leader: i32,
    limit: Duration,
) -> WaitResult {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let mut waiter = tokio::task::spawn_blocking(move || wait_unreaped_until(leader, &flag));
    let mut joined = false;
    let res = tokio::select! {
        out = &mut waiter => {
            joined = true;
            match out.expect("waiter task panicked") {
                Ok(_) => WaitResult::Exited,
                Err(err) => WaitResult::Failed(err),
            }
        }
        () = tokio::time::sleep(limit) => WaitResult::TimedOut,
        () = answer.closed() => WaitResult::TimedOut,
    };
    if !joined {
        cancel.store(true, Ordering::Relaxed);
        let _ = waiter.await;
    }
    res
}

async fn finish_run(
    mut child: Child,
    leader: i32,
    slot: Slot,
    wait_res: WaitResult,
    stdout: tokio::task::JoinHandle<String>,
    stderr: tokio::task::JoinHandle<String>,
    stop: watch::Sender<()>,
) -> Ended {
    // The leader is not reaped yet, so its pid, group and session ids are still taken.
    let kill_res = tokio::task::spawn_blocking(move || kill_run(leader))
        .await
        .expect("cleanup task panicked");
    if matches!(wait_res, WaitResult::Exited) && kill_res.is_ok() {
        let status = child.wait().await;
        return finish_exited_run(status, stdout, stderr, stop, slot).await;
    }
    stdout.abort();
    stderr.abort();
    drop(stop);
    let reap_res = reap_with_grace(async move { child.wait().await }, slot, REAP_GRACE).await;
    resolve_cleanup_outcome(kill_res, wait_res, reap_res)
}

pub(super) async fn finish_exited_run(
    status: std::io::Result<ExitStatus>,
    stdout: tokio::task::JoinHandle<String>,
    stderr: tokio::task::JoinHandle<String>,
    stop: watch::Sender<()>,
    slot: Slot,
) -> Ended {
    match status {
        Ok(status) => {
            let ended = collect_exited(stdout, stderr, status, stop).await;
            drop(slot);
            ended
        }
        Err(err) => {
            stdout.abort();
            stderr.abort();
            drop(stop);
            drop(slot);
            Ended::WaitFailed(format!("wait child: {err}"))
        }
    }
}

pub(super) fn resolve_cleanup_outcome(
    kill_res: Result<(), String>,
    wait_res: WaitResult,
    reap_res: Result<(), String>,
) -> Ended {
    if let Err(err) = kill_res {
        Ended::CleanupIncomplete(err)
    } else if let WaitResult::Failed(err) = wait_res {
        Ended::WaitFailed(err)
    } else if let Err(err) = reap_res {
        Ended::WaitFailed(err)
    } else {
        Ended::TimedOut
    }
}

pub(super) async fn reap_with_grace<F>(
    wait_fut: F,
    slot: Slot,
    grace: Duration,
) -> Result<(), String>
where
    F: Future<Output = std::io::Result<ExitStatus>> + Send + 'static,
{
    let mut wait = Box::pin(wait_fut);
    match tokio::time::timeout(grace, &mut wait).await {
        Ok(res) => {
            drop(slot);
            res.map(|_| ()).map_err(|err| format!("wait child: {err}"))
        }
        Err(_) => {
            tokio::spawn(async move {
                let _ = wait.await;
                drop(slot);
            });
            Ok(())
        }
    }
}

async fn collect_exited(
    stdout: tokio::task::JoinHandle<String>,
    stderr: tokio::task::JoinHandle<String>,
    status: ExitStatus,
    stop: watch::Sender<()>,
) -> Ended {
    let stopper = tokio::spawn(async move {
        tokio::time::sleep(DRAIN).await;
        drop(stop);
    });
    let ended = Ended::Exited {
        stdout: stdout.await.unwrap_or_default(),
        stderr: stderr.await.unwrap_or_default(),
        code: status.code(),
    };
    stopper.abort();
    ended
}

/// Makes the calling process the leader of a new session and process group. Runs in the
/// forked child before exec, so it calls only setsid.
pub(super) fn new_session() -> std::io::Result<()> {
    // SAFETY: setsid takes no arguments and touches no memory of ours.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::setsid() } == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn try_wait_unreaped(idtype: libc::idtype_t, id: u32) -> Result<bool, String> {
    try_wait_unreaped_with(id, || {
        // SAFETY: waitid writes only into `info`, which lives on this stack.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let rc = libc::waitid(
                idtype,
                id,
                &mut info,
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            );
            (
                rc,
                rc == 0 && info.si_pid() != 0,
                std::io::Error::last_os_error(),
            )
        }
    })
}

pub(super) fn try_wait_unreaped_with(
    id: u32,
    mut wait: impl FnMut() -> (i32, bool, std::io::Error),
) -> Result<bool, String> {
    loop {
        let (rc, exited, err) = wait();
        if rc == 0 {
            return Ok(exited);
        }
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("waitid({id}): {err}"));
        }
    }
}

/// Polls until `pid` has exited, leaving it unreaped, or `cancel` turns true.
pub(super) fn wait_unreaped_until(pid: i32, cancel: &AtomicBool) -> Result<bool, String> {
    while !cancel.load(Ordering::Relaxed) {
        if try_wait_unreaped(libc::P_PID, pid.unsigned_abs())? {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(false)
}

pub(super) fn kill_group(leader: i32) -> Result<(), String> {
    kill_group_with(leader, |pgid| {
        // SAFETY: killpg takes plain integers and touches no memory of ours.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::killpg(pgid, libc::SIGKILL) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

pub(super) fn kill_group_with(
    leader: i32,
    killpg_fn: impl FnOnce(i32) -> std::io::Result<()>,
) -> Result<(), String> {
    match killpg_fn(leader) {
        Ok(()) => Ok(()),
        Err(err) if err.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        Err(err) => Err(format!("killpg({leader}): {err}")),
    }
}

/// Kills the process group led by `leader` and, on Linux, every process in its session.
pub(super) fn kill_run(leader: i32) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return kill_run_with(leader, kill_group, |p| {
        sweep_session_passes(p, sweep_session)
    });
    #[cfg(not(target_os = "linux"))]
    kill_run_with(leader, kill_group, |_| Ok(()))
}

pub(super) fn kill_run_with(
    leader: i32,
    group_fn: impl FnOnce(i32) -> Result<(), String>,
    sweep_fn: impl FnOnce(i32) -> Result<(), String>,
) -> Result<(), String> {
    if leader <= 1 {
        return Ok(());
    }
    group_fn(leader).and(sweep_fn(leader))
}
