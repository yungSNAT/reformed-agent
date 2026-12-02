use std::collections::BTreeMap;
use std::future::Future;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_intelligence::redact::redact_sensitive_text;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

use super::super::RpcError;
use super::BUSY;

/// Bytes read from each of a child's streams; the rest is drained and dropped.
const READ_CAP: usize = 1 << 20;
const REDACT_OVERLAP: usize = 512;
const REDACT_FLUSH_AT: usize = 4096;
const REDACT_NO_NL_FLUSH_AT: usize = 32 * 1024;
const PER_CONNECTION: usize = 2;
const PER_PROCESS: usize = 4;

const UNSAFE_PREFIX_WORDS: &[&[u8]] = &[
    b"bearer", b"basic", b"get", b"post", b"put", b"patch", b"delete", b"head", b"options",
    b"trace", b"connect",
];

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
        if let Some(count) = running.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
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
                Ok(true) => WaitResult::Exited,
                Ok(false) => WaitResult::TimedOut,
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

fn kill_group(leader: i32) -> Result<(), String> {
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

#[cfg(target_os = "linux")]
pub(super) fn sweep_session_passes(
    leader: i32,
    mut sweep: impl FnMut(i32) -> Result<usize, String>,
) -> Result<(), String> {
    for _ in 0..10 {
        if sweep(leader)? == 0 {
            return Ok(());
        }
    }
    Err(format!("session cleanup for {leader} exceeded 10 passes"))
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

/// Kills every live process in `leader`'s session but the leader; returns how many.
#[cfg(target_os = "linux")]
fn sweep_session(leader: i32) -> Result<usize, String> {
    sweep_proc_dir(Path::new("/proc"), leader, kill_if_in_session)
}

#[cfg(target_os = "linux")]
pub(super) fn next_dir_entry(
    entry: std::io::Result<std::fs::DirEntry>,
    dir: &Path,
) -> Result<std::fs::DirEntry, String> {
    entry.map_err(|err| format!("read {}: {err}", dir.display()))
}

#[cfg(target_os = "linux")]
pub(super) fn sweep_proc_dir(
    proc_root: &Path,
    leader: i32,
    mut kill_pid: impl FnMut(i32, &[u8]) -> Result<bool, String>,
) -> Result<usize, String> {
    let session = leader.to_string();
    let session = session.as_bytes();
    let entries = std::fs::read_dir(proc_root)
        .map_err(|err| format!("read {}: {err}", proc_root.display()))?;
    let mut killed = 0;
    for entry in entries {
        let entry = next_dir_entry(entry, proc_root)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<i32>().ok())
            .filter(|pid| *pid > 1 && *pid != leader)
        else {
            continue;
        };
        if pid_live_in_session_at(&entry.path(), session)? && kill_pid(pid, session)? {
            killed += 1;
        }
    }
    Ok(killed)
}

#[cfg(target_os = "linux")]
fn stat_fields(stat: &[u8]) -> Option<(&[u8], &[u8])> {
    let close = stat.iter().rposition(|&b| b == b')')?;
    let mut fields = stat[close + 1..]
        .split(u8::is_ascii_whitespace)
        .filter(|f| !f.is_empty());
    let state = fields.next()?;
    let _ppid = fields.next()?;
    let _pgrp = fields.next()?;
    let session = fields.next()?;
    Some((state, session))
}

/// True when `/proc/<pid>/stat` shows a live (non-zombie) process in `session`.
#[cfg(target_os = "linux")]
fn in_session(stat: &[u8], session: &[u8]) -> bool {
    stat_fields(stat).is_some_and(|(state, sess)| state != b"Z" && sess == session)
}

#[cfg(target_os = "linux")]
fn is_proc_gone(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH)
}

#[cfg(target_os = "linux")]
fn read_proc_optional(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if is_proc_gone(&err) => Ok(None),
        Err(err) => Err(format!("read {}: {err}", path.display())),
    }
}

#[cfg(target_os = "linux")]
pub(super) fn pid_live_in_session_at(proc_pid_dir: &Path, session: &[u8]) -> Result<bool, String> {
    let Some(stat) = read_proc_optional(&proc_pid_dir.join("stat"))? else {
        return Ok(false);
    };
    let Some((state, proc_session)) = stat_fields(&stat) else {
        return Ok(false);
    };
    if proc_session != session {
        return Ok(false);
    }
    if state != b"Z" {
        return Ok(true);
    }
    any_live_task_in_session(&proc_pid_dir.join("task"), session)
}

#[cfg(target_os = "linux")]
fn any_live_task_in_session(task_dir: &Path, session: &[u8]) -> Result<bool, String> {
    let entries = match std::fs::read_dir(task_dir) {
        Ok(entries) => entries,
        Err(err) if is_proc_gone(&err) => return Ok(false),
        Err(err) => return Err(format!("read {}: {err}", task_dir.display())),
    };
    for entry in entries {
        let entry = next_dir_entry(entry, task_dir)?;
        let Some(stat) = read_proc_optional(&entry.path().join("stat"))? else {
            continue;
        };
        if in_session(&stat, session) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Pins `pid` with a Linux pidfd (`OwnedFd`), or `Ok(None)` if it exited (`ESRCH`).
#[cfg(target_os = "linux")]
pub(super) fn open_pidfd(pid: i32) -> std::io::Result<Option<OwnedFd>> {
    if pid <= 0 {
        return Ok(None);
    }
    // SAFETY: pidfd_open takes plain integers (pid, flags=0) and returns a new fd or -1.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
    pidfd_open_result(fd, std::io::Error::last_os_error())
}

#[cfg(target_os = "linux")]
pub(super) fn pidfd_open_result(
    fd: libc::c_long,
    err: std::io::Error,
) -> std::io::Result<Option<OwnedFd>> {
    if fd < 0 {
        return match err.raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(err),
        };
    }
    // SAFETY: `fd` is a newly opened, non-negative descriptor owned exclusively by us.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) }))
}

/// Sends `SIGKILL` to the process pinned by `pidfd`; returns `Ok(false)` only on `ESRCH`.
#[cfg(target_os = "linux")]
pub(super) fn kill_pidfd(pidfd: &OwnedFd) -> std::io::Result<bool> {
    // SAFETY: pidfd_send_signal takes a valid owned fd, signal number, null siginfo and 0.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0 as libc::c_uint,
        )
    };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::ESRCH) => Ok(false),
        _ => Err(err),
    }
}

/// Pins `pid` via pidfd, re-verifies `/proc/<pid>/stat` (and tasks if zombie) after pinning
/// so a PID reused before `pidfd_open` is never signalled, and sends `SIGKILL` via pidfd.
#[cfg(target_os = "linux")]
fn kill_if_in_session(pid: i32, session: &[u8]) -> Result<bool, String> {
    kill_pinned_if_in_session(
        pid,
        session,
        open_pidfd,
        |p, sess| pid_live_in_session_at(Path::new(&format!("/proc/{p}")), sess),
        kill_pidfd,
    )
}

#[cfg(target_os = "linux")]
pub(super) fn kill_pinned_if_in_session(
    pid: i32,
    session: &[u8],
    pin: impl FnOnce(i32) -> std::io::Result<Option<OwnedFd>>,
    is_live: impl FnOnce(i32, &[u8]) -> Result<bool, String>,
    signal: impl FnOnce(&OwnedFd) -> std::io::Result<bool>,
) -> Result<bool, String> {
    let Some(pidfd) = pin(pid).map_err(|err| format!("pidfd_open({pid}): {err}"))? else {
        return Ok(false);
    };
    if !is_live(pid, session)? {
        return Ok(false);
    }
    signal(&pidfd).map_err(|err| format!("pidfd_send_signal({pid}): {err}"))
}

pub(super) fn utf8_floor(bytes: &[u8], mut limit: usize) -> usize {
    let min = limit.saturating_sub(3);
    while limit > min && (bytes[limit] & 0b1100_0000) == 0b1000_0000 {
        limit -= 1;
    }
    limit
}

fn unclosed_pem_start(buf: &[u8]) -> Option<usize> {
    let begin = b"-----BEGIN";
    let end = b"-----END";
    let start = buf.windows(begin.len()).rposition(|w| w == begin)?;
    let closed = buf[start..].windows(end.len()).any(|w| w == end);
    (!closed).then_some(start)
}

fn ends_with_prefix_word(left: &[u8]) -> bool {
    let start = left
        .iter()
        .rposition(|b| !b.is_ascii_alphanumeric())
        .map_or(0, |i| i + 1);
    UNSAFE_PREFIX_WORDS
        .iter()
        .any(|kw| left[start..].eq_ignore_ascii_case(kw))
}

fn is_unsafe_ws(buf: &[u8], pos: usize) -> bool {
    let left = buf[..pos].trim_ascii_end();
    let right = buf[pos + 1..].trim_ascii_start();
    let unsafe_left = left
        .last()
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\'') || b.is_ascii_digit())
        || ends_with_prefix_word(left);
    let unsafe_right = right
        .first()
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\''));
    unsafe_left || unsafe_right
}

fn flush_cut(pending: &[u8], force_no_nl: bool) -> Option<usize> {
    let limit = pending.len() - REDACT_OVERLAP;
    let safe_end = unclosed_pem_start(&pending[..limit]).unwrap_or(limit);
    if let Some(pos) = pending[..safe_end].iter().rposition(|&b| b == b'\n') {
        return Some(pos + 1);
    }
    if !force_no_nl {
        return None;
    }
    pending[..safe_end]
        .iter()
        .enumerate()
        .rev()
        .find(|&(pos, b)| b.is_ascii_whitespace() && !is_unsafe_ws(pending, pos))
        .map(|(pos, _)| pos + 1)
}

fn truncation_cut(pending: &[u8], safe_end: usize) -> usize {
    if safe_end == 0 {
        return 0;
    }
    if let Some(pos) = pending[..safe_end]
        .iter()
        .rposition(u8::is_ascii_whitespace)
    {
        return pos + 1;
    }
    utf8_floor(pending, safe_end)
}

/// Bounded streaming redactor with an overlap window so credentials across chunk, cap or
/// drain boundaries never leak unredacted.
pub(super) struct RedactedCapture {
    out: String,
    pending: Vec<u8>,
    raw_len: usize,
    cap: usize,
}

impl RedactedCapture {
    pub(super) fn new() -> Self {
        Self::with_cap(READ_CAP)
    }

    pub(super) fn with_cap(cap: usize) -> Self {
        Self {
            out: String::new(),
            pending: Vec::new(),
            raw_len: 0,
            cap,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> bool {
        let room = self.cap.saturating_sub(self.raw_len).min(bytes.len());
        self.raw_len += room;
        self.pending.extend_from_slice(&bytes[..room]);
        self.flush_ready();
        room < bytes.len()
    }

    fn flush_ready(&mut self) {
        while self.pending.len() >= REDACT_FLUSH_AT {
            let force = self.pending.len() >= REDACT_NO_NL_FLUSH_AT;
            if let Some(cut) = flush_cut(&self.pending, force) {
                self.emit_prefix(cut);
                continue;
            }
            if !force {
                break;
            }
            let redacted = redact_sensitive_text(String::from_utf8_lossy(&self.pending));
            self.pending = redacted.into_bytes();
            if self.pending.len() < REDACT_FLUSH_AT {
                break;
            }
            let cut = utf8_floor(&self.pending, self.pending.len() - REDACT_OVERLAP);
            self.emit_prefix(cut);
        }
    }

    fn emit_prefix(&mut self, cut: usize) {
        let chunk = String::from_utf8_lossy(&self.pending[..cut]);
        self.out.push_str(&redact_sensitive_text(chunk));
        self.pending.drain(..cut);
    }

    pub(super) fn finish(mut self, truncated: bool) -> String {
        if !truncated {
            if !self.pending.is_empty() {
                let tail = String::from_utf8_lossy(&self.pending);
                self.out.push_str(&redact_sensitive_text(tail));
            }
            return self.out;
        }
        let limit = self.pending.len().saturating_sub(REDACT_OVERLAP);
        let safe_end = unclosed_pem_start(&self.pending[..limit]).unwrap_or(limit);
        let cut = truncation_cut(&self.pending, safe_end);
        if cut > 0 {
            self.emit_prefix(cut);
        }
        self.pending.clear();
        self.out.push_str("\n[output truncated]");
        self.out
    }
}

/// Up to [`READ_CAP`] bytes of `stream`, streamed through [`RedactedCapture`] until EOF or
/// `stop`'s sender is dropped.
pub(super) async fn read_capped(
    stream: Option<impl AsyncRead + Unpin>,
    mut stop: watch::Receiver<()>,
) -> String {
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut capture = RedactedCapture::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => {
                truncated = true;
                break;
            }
            read = stream.read(&mut buf) => match read {
                Ok(0) => break,
                Err(_) => {
                    truncated = true;
                    break;
                }
                Ok(read) => {
                    if capture.push(&buf[..read]) {
                        truncated = true;
                    }
                }
            },
        }
    }
    capture.finish(truncated)
}
