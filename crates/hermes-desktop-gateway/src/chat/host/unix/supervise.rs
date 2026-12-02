use std::collections::BTreeMap;
use std::future::Future;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_intelligence::redact::redact_sensitive_text;
use tokio::process::Command;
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
static DEFERRED_FAILURES: AtomicUsize = AtomicUsize::new(0);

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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReapOutcome {
    Reaped,
    Deferred,
}

pub(super) type StreamHandles = (
    tokio::task::JoinHandle<String>,
    tokio::task::JoinHandle<String>,
    watch::Sender<()>,
);

pub(super) type WaitHandle = Option<tokio::task::JoinHandle<Result<bool, String>>>;

#[cfg(test)]
pub(super) fn deferred_failure_count() -> usize {
    DEFERRED_FAILURES.load(Ordering::Relaxed)
}

fn record_deferred_failure(stage: &str, err: &str) {
    DEFERRED_FAILURES.fetch_add(1, Ordering::Relaxed);
    tracing::error!(stage, error = %err, "deferred child cleanup failed");
}

/// How long output is still read after the child exits: a descendant that escaped the kill
/// can hold the pipes open, and the answer does not wait for it.
const DRAIN: Duration = Duration::from_secs(2);
const CLEANUP_GRACE: Duration = Duration::from_secs(2);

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
/// folder, under a supervisor task that owns it. The supervisor bounds cleanup and reap by
/// [`CLEANUP_GRACE`] so RPC deadlines do not stall indefinitely, whilst keeping [`Slot`] until
/// cleanup, waiting and reaping finish.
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
        let ended = finish_run_with(
            wait_res,
            slot,
            (stdout, stderr, stop),
            CLEANUP_GRACE,
            async move {
                tokio::task::spawn_blocking(move || kill_run(leader))
                    .await
                    .expect("cleanup task panicked")
            },
            async move { child.wait().await },
        )
        .await;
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
) -> (WaitResult, WaitHandle) {
    wait_leader_linux_with(answer, leader, limit, pidfd, wait_pidfd_exit).await
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_leader_linux_with<F, Fut>(
    answer: &mut oneshot::Sender<Ended>,
    leader: i32,
    limit: Duration,
    pidfd: Result<Option<OwnedFd>, String>,
    wait_pidfd: F,
) -> (WaitResult, WaitHandle)
where
    F: FnOnce(OwnedFd) -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    let fd = match pidfd {
        Ok(Some(fd)) => fd,
        Ok(None) => return wait_leader_polling(answer, leader, limit).await,
        Err(err) => return (WaitResult::Failed(err), None),
    };
    tokio::select! {
        res = wait_pidfd(fd) => match res {
            Ok(true) => (WaitResult::Exited, None),
            Ok(false) => wait_leader_polling(answer, leader, limit).await,
            Err(err) => (WaitResult::Failed(err), None),
        },
        () = tokio::time::sleep(limit) => (WaitResult::TimedOut, None),
        () = answer.closed() => (WaitResult::TimedOut, None),
    }
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_pidfd_exit(fd: OwnedFd) -> Result<bool, String> {
    wait_pidfd_exit_with(fd, try_wait_unreaped_kind).await
}

#[cfg(target_os = "linux")]
pub(super) async fn wait_pidfd_exit_with(
    fd: OwnedFd,
    mut try_wait: impl FnMut(libc::idtype_t, u32) -> Result<bool, (std::io::ErrorKind, String)>,
) -> Result<bool, String> {
    // SAFETY: `fd` is a valid, open pidfd owned by `AsyncFd` until dropped.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let async_fd = unsafe {
        tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
    }
    .map_err(|err| format!("register pidfd: {err}"))?;
    loop {
        match try_wait(libc::P_PIDFD, async_fd.get_ref().as_raw_fd().unsigned_abs()) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err((std::io::ErrorKind::InvalidInput, _)) => return Ok(false),
            Err((_, msg)) => return Err(msg),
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
) -> (WaitResult, WaitHandle) {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancel);
    let mut waiter = tokio::task::spawn_blocking(move || wait_unreaped_until(leader, &flag));
    tokio::select! {
        out = &mut waiter => {
            let res = match out.expect("waiter task panicked") {
                Ok(_) => WaitResult::Exited,
                Err(err) => WaitResult::Failed(err),
            };
            (res, None)
        }
        () = tokio::time::sleep(limit) => {
            cancel.store(true, Ordering::Relaxed);
            (WaitResult::TimedOut, Some(waiter))
        }
        () = answer.closed() => {
            cancel.store(true, Ordering::Relaxed);
            (WaitResult::TimedOut, Some(waiter))
        }
    }
}

pub(super) async fn finish_run_with<K, W>(
    (wait_res, waiter): (WaitResult, WaitHandle),
    slot: Slot,
    streams: StreamHandles,
    grace: Duration,
    kill_fut: K,
    wait_child: W,
) -> Ended
where
    K: Future<Output = Result<(), String>> + Send + 'static,
    W: Future<Output = std::io::Result<ExitStatus>> + Send + 'static,
{
    if matches!(wait_res, WaitResult::Exited) {
        return finish_run_exited(slot, streams, grace, kill_fut, wait_child).await;
    }
    finish_run_aborted(wait_res, waiter, slot, streams, grace, kill_fut, wait_child).await
}

async fn finish_run_exited<K, W>(
    slot: Slot,
    (stdout, stderr, stop): StreamHandles,
    grace: Duration,
    kill_fut: K,
    wait_child: W,
) -> Ended
where
    K: Future<Output = Result<(), String>> + Send + 'static,
    W: Future<Output = std::io::Result<ExitStatus>> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let kill_res = kill_fut.await;
        if let Err((kill_res, wait_child, slot)) = tx.send((kill_res, wait_child, slot)) {
            if let Err(err) = kill_res {
                record_deferred_failure("kill", &err);
            }
            if let Err(err) = wait_child.await {
                record_deferred_failure("reap", &err.to_string());
            }
            drop(slot);
        }
    });
    let Ok(Ok((kill_res, wait_child, slot))) = tokio::time::timeout(grace, rx).await else {
        stdout.abort();
        stderr.abort();
        drop(stop);
        return Ended::CleanupIncomplete("cleanup timed out".into());
    };
    if kill_res.is_ok() {
        let status = wait_child.await;
        return finish_exited_run(status, stdout, stderr, stop, slot).await;
    }
    stdout.abort();
    stderr.abort();
    drop(stop);
    let reap_res = reap_with_grace(wait_child, slot, grace).await;
    resolve_cleanup_outcome(kill_res, WaitResult::Exited, reap_res)
}

async fn finish_run_aborted<K, W>(
    wait_res: WaitResult,
    waiter: WaitHandle,
    slot: Slot,
    (stdout, stderr, stop): StreamHandles,
    grace: Duration,
    kill_fut: K,
    wait_child: W,
) -> Ended
where
    K: Future<Output = Result<(), String>> + Send + 'static,
    W: Future<Output = std::io::Result<ExitStatus>> + Send + 'static,
{
    stdout.abort();
    stderr.abort();
    drop(stop);
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let kill_res = kill_fut.await;
        let reap_res = wait_child
            .await
            .map(|_| ReapOutcome::Reaped)
            .map_err(|err| format!("wait child: {err}"));
        if let Some(waiter) = waiter {
            let _ = waiter.await;
        }
        drop(slot);
        if let Err((kill_res, reap_res)) = tx.send((kill_res, reap_res)) {
            if let Err(err) = kill_res {
                record_deferred_failure("kill", &err);
            }
            if let Err(err) = reap_res {
                record_deferred_failure("reap", &err);
            }
        }
    });
    let (kill_res, reap_res) = tokio::time::timeout(grace, rx)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or((Ok(()), Ok(ReapOutcome::Deferred)));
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
    reap_res: Result<ReapOutcome, String>,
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
) -> Result<ReapOutcome, String>
where
    F: Future<Output = std::io::Result<ExitStatus>> + Send + 'static,
{
    let mut wait = Box::pin(wait_fut);
    match tokio::time::timeout(grace, &mut wait).await {
        Ok(res) => {
            drop(slot);
            res.map(|_| ReapOutcome::Reaped)
                .map_err(|err| format!("wait child: {err}"))
        }
        Err(_) => {
            tokio::spawn(async move {
                if let Err(err) = wait.await {
                    record_deferred_failure("reap", &err.to_string());
                }
                drop(slot);
            });
            Ok(ReapOutcome::Deferred)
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

fn try_wait_unreaped_kind(
    idtype: libc::idtype_t,
    id: u32,
) -> Result<bool, (std::io::ErrorKind, String)> {
    try_wait_unreaped_with_kind(id, || {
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

pub(super) fn try_wait_unreaped_with_kind(
    id: u32,
    mut wait: impl FnMut() -> (i32, bool, std::io::Error),
) -> Result<bool, (std::io::ErrorKind, String)> {
    loop {
        let (rc, exited, err) = wait();
        if rc == 0 {
            return Ok(exited);
        }
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err((err.kind(), format!("waitid({id}): {err}")));
        }
    }
}

#[cfg(test)]
pub(super) fn try_wait_unreaped_with(
    id: u32,
    wait: impl FnMut() -> (i32, bool, std::io::Error),
) -> Result<bool, String> {
    try_wait_unreaped_with_kind(id, wait).map_err(|(_, msg)| msg)
}

/// Polls until `pid` has exited, leaving it unreaped, or `cancel` turns true.
pub(super) fn wait_unreaped_until(pid: i32, cancel: &AtomicBool) -> Result<bool, String> {
    while !cancel.load(Ordering::Relaxed) {
        if try_wait_unreaped_kind(libc::P_PID, pid.unsigned_abs()).map_err(|(_, msg)| msg)? {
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
