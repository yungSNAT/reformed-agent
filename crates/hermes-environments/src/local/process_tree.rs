//! A command's whole process tree: a process group on Unix, with the sessions
//! its members start on Linux; a job object on Windows. Ending the tree ends
//! every descendant the shell started, which ending the shell alone does not.
//!
//! Limits on Linux: a process is told from a later one given its pid by its
//! start time in clock ticks, so a pid freed and reused within the tick its
//! first holder started in is not told apart. A process started after the
//! last scan that leaves its group by `setsid` before that group's kill is
//! neither signalled nor seen, so `kill_process` can report it killed.

use std::io;

use tokio::process::{Child, Command};

#[cfg(unix)]
pub(super) struct ProcessTree {
    pgid: libc::pid_t,
    #[cfg(target_os = "linux")]
    tracked: std::sync::Mutex<Tracked>,
    /// Whether any scan for the tracked sessions failed, or forgot one with
    /// processes left in it, so a session of the command's may be untracked.
    #[cfg(target_os = "linux")]
    scan_failed: std::sync::atomic::AtomicBool,
}

/// What a scan for the sessions members started carries to the next.
#[cfg(target_os = "linux")]
#[derive(Default)]
struct Tracked {
    /// Sessions a member started, as `script` does for a PTY command: found
    /// whilst the leader's parent is still a member, and kept so they are
    /// still ended once that parent has gone.
    sessions: std::collections::HashSet<libc::pid_t>,
    /// Each member the last scan saw, by [`ProcStat::id`].
    members: std::collections::HashSet<(libc::pid_t, u64)>,
}

#[cfg(windows)]
pub(super) struct ProcessTree {
    job: std::os::windows::io::OwnedHandle,
}

/// Spawns `cmd` as the root of a new process tree.
#[cfg(unix)]
pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    use std::os::unix::process::CommandExt;

    cmd.as_std_mut().process_group(0);
    let child = cmd.spawn()?;
    let pid = child.id().expect("a child not yet waited on has a pid");
    Ok((
        child,
        ProcessTree {
            pgid: pid as libc::pid_t,
            #[cfg(target_os = "linux")]
            tracked: Default::default(),
            #[cfg(target_os = "linux")]
            scan_failed: Default::default(),
        },
    ))
}

/// Waits until the child `pid` has exited, without reaping it, so its
/// process id, and the group id it leads, cannot be reused until the caller
/// reaps it. Returns false, without waiting, when `pid` cannot be waited on.
#[cfg(unix)]
pub(super) async fn wait_unreaped(pid: u32) -> bool {
    use tokio::signal::unix::{signal, SignalKind};

    // Listening before the first check means no exit is missed; without a
    // listener the check is repeated every 100 ms.
    let mut exits = signal(SignalKind::child()).ok();
    loop {
        match has_exited_unreaped(pid) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
        if let Some(listener) = exits.as_mut() {
            if listener.recv().await.is_none() {
                exits = None;
            }
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

/// Whether the child `pid` has exited, checked without waiting or reaping.
/// A function of its own because `siginfo_t` is not `Send` on macOS, so it
/// must not live across an await.
#[cfg(unix)]
fn has_exited_unreaped(pid: u32) -> io::Result<bool> {
    // SAFETY: an all-zero siginfo_t is a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: waitid writes only into `info`, and WNOWAIT leaves the child
    // unreaped.
    if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: waitid filled `info`, or left it zeroed under WNOHANG.
    Ok(unsafe { info.si_pid() } != 0)
}

/// Spawns `cmd` as the root of a new process tree. The child starts
/// suspended and runs only once it is in the job, so no descendant can start
/// outside it.
#[cfg(windows)]
pub(super) fn spawn(cmd: &mut Command) -> io::Result<(Child, ProcessTree)> {
    use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

    cmd.creation_flags(hermes_core::subprocess::windows_no_window_creation_flags(
        CREATE_SUSPENDED,
    ));
    let mut child = cmd.spawn()?;
    match ProcessTree::adopt(&child) {
        Ok(tree) => Ok((child, tree)),
        Err(err) => {
            let _ = child.start_kill();
            Err(err)
        }
    }
}

#[cfg(unix)]
impl ProcessTree {
    /// Asks every process in the tree to stop (SIGTERM), waking any that
    /// a terminal read has stopped so they receive it.
    pub(super) fn terminate(&self) -> io::Result<()> {
        self.signal(libc::SIGTERM)?;
        // SIGCONT only wakes stopped members; SIGTERM, whose failure is
        // returned above, is the stop. ESRCH: the group ended on SIGTERM.
        // EPERM (macOS): no member could be woken, which macOS answers whilst
        // every member is exiting; the exit check in `signal` can miss a
        // member part-way through exit, so the woken-nobody answer is not an
        // error.
        match self.signal(libc::SIGCONT) {
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => Ok(()),
            Err(err) if cfg!(target_os = "macos") && err.raw_os_error() == Some(libc::EPERM) => {
                Ok(())
            }
            result => result,
        }
    }

    /// Stops every process in the tree (SIGKILL).
    pub(super) fn kill(&self) -> io::Result<()> {
        self.signal(libc::SIGKILL)
    }

    /// Whether every member has ended within 2 seconds of a kill. kill(2)
    /// succeeds when any member takes the signal, so a member that refused
    /// it (one running as another user) is found only by looking. Where the
    /// group cannot be listed (Unix other than Linux and macOS) this is true.
    pub(super) async fn has_ended(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        for _ in 0..40 {
            if group_has_exited(self.pgid) && self.sessions_ended() {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        cfg!(not(any(target_os = "linux", target_os = "macos")))
    }

    fn signal(&self, signal: libc::c_int) -> io::Result<()> {
        // First, whilst `script` still runs and so names its session's leader.
        #[cfg(target_os = "linux")]
        self.signal_sessions(signal);
        let Err(err) = kill_group(self.pgid, signal) else {
            return Ok(());
        };
        // macOS signals neither zombies nor, at times, processes already in
        // exit, and answers EPERM when it signalled nobody; Linux counts a
        // zombie as signalled. The leader stays unreaped until the last
        // signal, so a group whose members have all exited or are exiting
        // gets EPERM there.
        #[cfg(target_os = "macos")]
        if err.raw_os_error() == Some(libc::EPERM) && group_has_exited(self.pgid) {
            return Ok(());
        }
        Err(err)
    }

    /// Signals each process group live in a session a member started, such
    /// as a `nohup` grandchild of a PTY command, which the terminal's hangup
    /// does not end. A group is signalled only when this scan sees a live
    /// process of a tracked session in it, and a session stays tracked from
    /// one scan to the next only whilst a process the last scan saw as a
    /// member, by pid and start time, is still in it, holding the id; so a
    /// session id freed and taken by an unrelated `setsid` between scans is
    /// never signalled. A process in a session already found counts as a
    /// member, so a session started from inside one is found too. The tree's
    /// own group gives `signal`'s result.
    #[cfg(target_os = "linux")]
    fn signal_sessions(&self, signal: libc::c_int) {
        self.signal_sessions_in(proc_stats(), signal);
    }

    /// [`Self::signal_sessions`] over the scan `procs`, None when it failed.
    /// A failure stays recorded: the session it missed may no longer be
    /// findable once its leader's parent has gone.
    #[cfg(target_os = "linux")]
    fn signal_sessions_in(&self, procs: Option<Vec<ProcStat>>, signal: libc::c_int) {
        use std::sync::atomic::Ordering::Relaxed;

        self.scan_failed.fetch_or(procs.is_none(), Relaxed);
        let Some(procs) = procs else { return };
        let mut tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        let Tracked {
            sessions,
            members: remembered,
        } = &mut *tracked;
        let held: std::collections::HashSet<libc::pid_t> = procs
            .iter()
            .filter(|p| p.id().is_some_and(|id| remembered.contains(&id)))
            .map(|p| p.session)
            .collect();
        // An id no remembered member holds may have been freed and reused,
        // so processes left in it cannot be told from a stranger's.
        sessions.retain(|&session| {
            let kept = held.contains(&session);
            if !kept && procs.iter().any(|p| p.live && p.session == session) {
                self.scan_failed.store(true, Relaxed);
            }
            kept
        });
        loop {
            let members: std::collections::HashSet<libc::pid_t> = procs
                .iter()
                .filter(|p| p.pgrp == self.pgid || sessions.contains(&p.session))
                .map(|p| p.pid)
                .collect();
            let known = sessions.len();
            for leader in procs
                .iter()
                .filter(|p| p.pid == p.session && members.contains(&p.ppid))
            {
                sessions.insert(leader.session);
            }
            if sessions.len() == known {
                break;
            }
        }
        sessions.retain(|&session| procs.iter().any(|p| p.live && p.session == session));
        *remembered = procs
            .iter()
            .filter(|p| p.pgrp == self.pgid || sessions.contains(&p.session))
            .filter_map(ProcStat::id)
            .collect();
        let mut groups: Vec<libc::pid_t> = procs
            .iter()
            .filter(|p| p.live && sessions.contains(&p.session))
            .map(|p| p.pgrp)
            .collect();
        groups.sort_unstable();
        groups.dedup();
        for group in groups {
            let _ = kill_group(group, signal);
        }
    }

    /// Whether no live process is left in the sessions members started and
    /// none of the members the last scan saw is alive, since one may have
    /// left its group or session by `setsid` after that scan. False when
    /// `/proc` cannot be listed, or when a scan for those sessions failed and
    /// so may have missed one.
    #[cfg(target_os = "linux")]
    fn sessions_ended(&self) -> bool {
        let tracked = self.tracked.lock().unwrap_or_else(|e| e.into_inner());
        if self.scan_failed.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        (tracked.sessions.is_empty() && tracked.members.is_empty())
            || proc_stats().is_some_and(|procs| {
                !procs.iter().any(|p| {
                    p.live
                        && (tracked.sessions.contains(&p.session)
                            || p.id().is_some_and(|id| tracked.members.contains(&id)))
                })
            })
    }

    /// Sessions are tracked only on Linux.
    #[cfg(target_os = "macos")]
    fn sessions_ended(&self) -> bool {
        true
    }
}

/// Sends `signal` to every process in group `group`.
#[cfg(unix)]
fn kill_group(group: libc::pid_t, signal: libc::c_int) -> io::Result<()> {
    // SAFETY: kill(2) with a negative pid signals a process group and
    // touches no memory.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::kill(-group, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The fields of `/proc/<pid>/stat` a process tree needs.
#[cfg(target_os = "linux")]
struct ProcStat {
    pid: libc::pid_t,
    ppid: libc::pid_t,
    pgrp: libc::pid_t,
    session: libc::pid_t,
    /// Clock ticks from boot to the process's start; None when its stat is
    /// hidden or gives none.
    start: Option<u64>,
    /// Neither a zombie nor dead.
    live: bool,
}

#[cfg(target_os = "linux")]
impl ProcStat {
    /// The process's pid and start time, which a process later given the
    /// same pid does not share unless it starts in the same clock tick; None
    /// when the start time is unknown.
    fn id(&self) -> Option<(libc::pid_t, u64)> {
        Some((self.pid, self.start?))
    }
}

/// Every process `/proc` lists; None when `/proc` cannot be listed or a
/// process cannot be placed.
#[cfg(target_os = "linux")]
fn proc_stats() -> Option<Vec<ProcStat>> {
    proc_stats_in(std::path::Path::new("/proc"))
}

/// [`proc_stats`] over a `/proc`-shaped directory.
#[cfg(target_os = "linux")]
fn proc_stats_in(proc: &std::path::Path) -> Option<Vec<ProcStat>> {
    let mut stats = Vec::new();
    for entry in std::fs::read_dir(proc).ok()? {
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        stats.extend(match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => Some(parse_proc_stat(pid, &stat)?),
            Err(err) => unreadable_stat(pid, &err)?,
        });
    }
    Some(stats)
}

/// What a failed read of `pid`'s stat leaves to count: nothing for a process
/// reaped since the listing (ENOENT) or since the stat was opened (ESRCH);
/// for one `hidepid=1` hides, a live process in the group and session
/// getpgid and getsid still report; None, failing the scan closed, when the
/// process cannot be placed.
#[cfg(target_os = "linux")]
fn unreadable_stat(pid: libc::pid_t, err: &io::Error) -> Option<Option<ProcStat>> {
    if err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ESRCH) {
        return Some(None);
    }
    if err.kind() != io::ErrorKind::PermissionDenied {
        return None;
    }
    // SAFETY: getpgid and getsid read no memory of ours.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let (pgrp, session) = unsafe { (libc::getpgid(pid), libc::getsid(pid)) };
    if pgrp == -1 || session == -1 {
        let gone = io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        return gone.then_some(None);
    }
    Some(Some(ProcStat {
        pid,
        // Unknown: the process is another user's, not the command's.
        ppid: 0,
        pgrp,
        session,
        start: None,
        live: true,
    }))
}

/// Parses `pid (comm) state ppid pgrp session ... starttime ...` (starttime is
/// field 22), reading only the ASCII suffix after the last `)`, since `comm`
/// may hold spaces, `)` and raw bytes.
#[cfg(target_os = "linux")]
fn parse_proc_stat(pid: libc::pid_t, stat: &[u8]) -> Option<ProcStat> {
    let close = stat.iter().rposition(|&byte| byte == b')')?;
    let suffix = std::str::from_utf8(&stat[close + 1..]).ok()?;
    let mut fields = suffix.split_whitespace();
    let state = fields.next()?;
    Some(ProcStat {
        pid,
        ppid: fields.next()?.parse().ok()?,
        pgrp: fields.next()?.parse().ok()?,
        session: fields.next()?.parse().ok()?,
        start: fields.nth(15).and_then(|field| field.parse().ok()),
        live: !matches!(state, "Z" | "X" | "x"),
    })
}

/// Whether every process left in group `pgid` is a zombie or in exit, which
/// it cannot leave. False when the group cannot be listed or a member's state
/// cannot be read (another user's process, for one), so a live member that
/// refused a signal is never taken for one that has ended.
#[cfg(target_os = "macos")]
pub(super) fn group_has_exited(pgid: libc::pid_t) -> bool {
    /// `PROC_FLAG_INEXIT` in `<sys/proc_info.h>`, which libc does not export.
    const PROC_FLAG_INEXIT: u32 = 4;
    use std::mem::size_of;

    let mut pids: Vec<libc::pid_t> = vec![0; 16];
    let count = loop {
        let bytes = (pids.len() * size_of::<libc::pid_t>()) as libc::c_int;
        // SAFETY: `pids` holds `bytes` bytes and the call writes at most
        // that many. It returns the number of pids, zombies included, and 0
        // on failure.
        let listed = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), bytes) };
        if listed <= 0 {
            return false;
        }
        let count = listed as usize;
        if count < pids.len() {
            break count;
        }
        pids.resize(pids.len() * 2, 0);
    };
    pids[..count].iter().all(|&pid| {
        // SAFETY: an all-zero proc_bsdinfo is a valid value.
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: the call writes at most `size` bytes into `info`; the
        // argument 1 asks it to describe a zombie too.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                1,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if written == size {
            info.pbi_status == libc::SZOMB || info.pbi_flags & PROC_FLAG_INEXIT != 0
        } else {
            // A member reaped since the listing has gone.
            written == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        }
    })
}

/// Whether every process left in group `pgid` is a zombie or dead. False when
/// `/proc` cannot be listed or a member's state cannot be read, so a live
/// member is never taken for one that has ended. A process hidden by a
/// `hidepid` mount of `/proc` is not seen.
#[cfg(target_os = "linux")]
pub(super) fn group_has_exited(pgid: libc::pid_t) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let Some(pid) = entry
            .file_name()
            .to_str()
            .filter(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|name| name.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        let stat = match std::fs::read(entry.path().join("stat")) {
            Ok(stat) => stat,
            // Reaped since the listing.
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            // `hidepid=1` lists another user's process but hides its stat;
            // getpgid still answers. Its state is unknown, so a member of
            // the group counts as live.
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                // SAFETY: getpgid reads no memory of ours.
                match unsafe { libc::getpgid(pid) } {
                    -1 if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) => {
                        continue
                    }
                    group if group == pgid => return false,
                    -1 => return false,
                    _ => continue,
                }
            }
            Err(_) => return false,
        };
        if proc_stat_live_in_group(&stat, pgid) {
            return false;
        }
    }
    true
}

/// Whether a Linux `/proc/<pid>/stat` payload describes a live member of
/// `pgid`. Reads only the ASCII suffix after the last `)` so raw non-UTF-8
/// bytes in `comm` never hide group exit; fails closed on malformed fields.
#[cfg(target_os = "linux")]
fn proc_stat_live_in_group(stat: &[u8], pgid: libc::pid_t) -> bool {
    parse_proc_stat(0, stat).is_none_or(|member| member.pgrp == pgid && member.live)
}

#[cfg(all(target_os = "linux", test))]
mod tests {
    use super::{
        parse_proc_stat, proc_stat_live_in_group, proc_stats, proc_stats_in, unreadable_stat,
        ProcStat, ProcessTree,
    };
    use std::io;

    /// A tree whose own group is `pgid`, tracking nothing yet.
    fn tree_of(pgid: libc::pid_t) -> ProcessTree {
        ProcessTree {
            pgid,
            tracked: Default::default(),
            scan_failed: Default::default(),
        }
    }

    /// Makes `tree` track `session`, as if a scan had found it.
    fn track(tree: &ProcessTree, session: libc::pid_t) {
        tree.tracked.lock().unwrap().sessions.insert(session);
    }

    /// The sessions `tree` tracks, sorted.
    fn tracked(tree: &ProcessTree) -> Vec<libc::pid_t> {
        let mut tracked: Vec<_> = tree
            .tracked
            .lock()
            .unwrap()
            .sessions
            .iter()
            .copied()
            .collect();
        tracked.sort_unstable();
        tracked
    }

    /// A process as `/proc/<pid>/stat` lists it, started `start` clock ticks
    /// after boot.
    fn row(
        pid: libc::pid_t,
        ppid: libc::pid_t,
        pgrp: libc::pid_t,
        session: libc::pid_t,
        start: u64,
    ) -> ProcStat {
        let stat = format!(
            "{pid} (fake) S {ppid} {pgrp} {session} 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {start}\n"
        );
        parse_proc_stat(pid, stat.as_bytes()).unwrap()
    }

    /// A failed scan may have missed a session whose leader's parent has
    /// since gone, which no later scan can find, so the sessions never read
    /// as ended after one, even once a later scan succeeds.
    #[test]
    fn a_failed_session_scan_does_not_read_as_ended() {
        let tree = tree_of(libc::pid_t::MAX);
        tree.signal_sessions_in(Some(Vec::new()), 0);
        assert!(tree.sessions_ended());
        tree.signal_sessions_in(None, 0);
        assert!(!tree.sessions_ended());
        tree.signal_sessions_in(Some(Vec::new()), 0);
        assert!(!tree.sessions_ended());
    }

    /// Only a session whose leader's parent is a member, or is in a session
    /// already found, is tracked; one an unrelated process leads is not.
    /// The pids are above any kernel's pid_max, and signal 0 sends nothing.
    #[test]
    fn signal_sessions_tracks_only_sessions_members_started() {
        let max = libc::pid_t::MAX;
        let stat = |pid, ppid, pgrp, session| row(pid, ppid, pgrp, session, 100);
        let tree = tree_of(max);
        tree.signal_sessions_in(
            Some(vec![
                // The tree's shell, in its own group.
                stat(max, 1, max, max - 9),
                // A session the shell started, and one started inside it.
                stat(max - 1, max, max - 1, max - 1),
                stat(max - 2, max - 1, max - 2, max - 2),
                // An unrelated leader, and a member of the shell's session
                // outside its group, which counts for nothing.
                stat(max - 3, 1, max - 3, max - 3),
                stat(max - 4, 1, max - 4, max - 9),
                stat(max - 5, max - 4, max - 5, max - 5),
            ]),
            0,
        );
        assert_eq!(tracked(&tree), [max - 2, max - 1]);
    }

    /// A tracked session's id may be freed between scans and taken by an
    /// unrelated process that runs `setsid`. The session is then forgotten
    /// without signalling its groups, and the tree does not read as ended,
    /// since processes left in it cannot be told from the command's. The
    /// pids are above any kernel's pid_max, and signal 0 sends nothing.
    #[test]
    fn a_session_id_reused_between_scans_is_not_signalled() {
        let max = libc::pid_t::MAX;
        let tree = tree_of(max);
        // The shell, and a session it started.
        tree.signal_sessions_in(
            Some(vec![
                row(max, 1, max, max - 9, 100),
                row(max - 1, max, max - 1, max - 1, 200),
            ]),
            0,
        );
        assert_eq!(tracked(&tree), [max - 1]);
        // That session's processes have gone; a stranger given its id leads
        // a session of its own, with a child in a group of its own.
        tree.signal_sessions_in(
            Some(vec![
                row(max, 1, max, max - 9, 100),
                row(max - 1, 1, max - 1, max - 1, 900),
                row(max - 2, max - 1, max - 2, max - 1, 901),
            ]),
            0,
        );
        assert!(tracked(&tree).is_empty());
        assert!(!tree.sessions_ended());
    }

    /// A tracked session stays tracked whilst a process an earlier scan saw
    /// in it is still listed with the same start time, and processes started
    /// in it since, and the sessions they start, count as the command's.
    #[test]
    fn a_session_held_by_a_member_seen_before_stays_tracked() {
        let max = libc::pid_t::MAX;
        let tree = tree_of(max);
        let shell = || row(max, 1, max, max - 9, 100);
        tree.signal_sessions_in(
            Some(vec![shell(), row(max - 1, max, max - 1, max - 1, 200)]),
            0,
        );
        tree.signal_sessions_in(
            Some(vec![
                shell(),
                row(max - 1, max, max - 1, max - 1, 200),
                row(max - 2, max - 1, max - 2, max - 1, 300),
                row(max - 3, max - 2, max - 3, max - 3, 400),
            ]),
            0,
        );
        assert_eq!(tracked(&tree), [max - 3, max - 1]);
        // The leader has gone; the child seen at the last scan holds the id.
        tree.signal_sessions_in(
            Some(vec![
                shell(),
                row(max - 2, 1, max - 2, max - 1, 300),
                row(max - 3, 1, max - 3, max - 3, 400),
            ]),
            0,
        );
        assert_eq!(tracked(&tree), [max - 3, max - 1]);
        assert!(tree.sessions_ended());
    }

    /// A member that leaves its session by `setsid` after the last scan is
    /// still seen live, so the tree does not read as ended. This test's own
    /// process plays the member, listed in a session the shell started whose
    /// ids are above any kernel's pid_max; signal 0 sends nothing.
    #[test]
    fn a_member_that_leaves_by_setsid_after_the_last_scan_does_not_read_as_ended() {
        let max = libc::pid_t::MAX;
        let me = std::process::id() as libc::pid_t;
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        let (_, suffix) = stat.rsplit_once(')').unwrap();
        let mut fields: Vec<&str> = suffix.split_whitespace().collect();
        // Parent, group and session: the session's leader.
        let leader = (max - 1).to_string();
        fields[1..4].fill(leader.as_str());
        let member = format!("{me} (me) {}\n", fields.join(" "));
        let tree = tree_of(max);
        tree.signal_sessions_in(
            Some(vec![
                row(max, 1, max, max - 9, 100),
                row(max - 1, max, max - 1, max - 1, 200),
                parse_proc_stat(me, member.as_bytes()).unwrap(),
            ]),
            0,
        );
        assert_eq!(tracked(&tree), [max - 1]);
        // The live process table has nothing in that session: every other
        // member has gone, and this one is in a session of its own.
        assert!(!tree.sessions_ended());
    }

    /// A tracked session reads as ended only once no live process is left in
    /// it: this test's own session has one, an unused session id has none.
    #[test]
    fn a_session_with_a_live_member_does_not_read_as_ended() {
        let me = std::process::id() as libc::pid_t;
        let own = proc_stats()
            .unwrap()
            .into_iter()
            .find(|p| p.pid == me)
            .unwrap()
            .session;
        let tree = tree_of(libc::pid_t::MAX);
        track(&tree, own);
        assert!(!tree.sessions_ended());
        let tree = tree_of(libc::pid_t::MAX);
        track(&tree, libc::pid_t::MAX);
        assert!(tree.sessions_ended());
    }

    /// A stat that cannot be parsed makes the scan fail closed; a name that
    /// is not a pid, or a pid whose stat has gone, is skipped.
    #[test]
    fn proc_stats_fails_closed_on_a_stat_it_cannot_parse() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["self", "123", "125"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("123/stat"), "123 (ok) S 1 123 123\n").unwrap();
        assert_eq!(proc_stats_in(dir.path()).unwrap().len(), 1);
        std::fs::create_dir(dir.path().join("124")).unwrap();
        std::fs::write(dir.path().join("124/stat"), "124 (truncated").unwrap();
        assert!(proc_stats_in(dir.path()).is_none());
    }

    /// A remembered session with no process left in it is forgotten, and
    /// the tree reads as ended.
    #[test]
    fn signal_sessions_forgets_a_session_with_no_live_member() {
        let tree = tree_of(libc::pid_t::MAX);
        track(&tree, libc::pid_t::MAX);
        tree.signal_sessions(0);
        assert!(tracked(&tree).is_empty());
        assert!(tree.sessions_ended());
    }

    /// A stat hidden from this user (`hidepid=1`) counts as a live process in
    /// the group and session getpgid and getsid report; a read that fails
    /// otherwise makes the scan fail closed.
    #[test]
    fn an_unreadable_stat_counts_as_live_or_fails_the_scan() {
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        let me = std::process::id() as libc::pid_t;
        let hidden = unreadable_stat(me, &denied).unwrap().unwrap();
        // SAFETY: getpgrp and getsid read no memory of ours.
        assert_eq!(hidden.pgrp, unsafe { libc::getpgrp() });
        assert_eq!(hidden.session, unsafe { libc::getsid(0) });
        assert!(hidden.live);
        // Reaped since the listing.
        assert!(unreadable_stat(libc::pid_t::MAX, &denied)
            .unwrap()
            .is_none());
        let gone = io::Error::from(io::ErrorKind::NotFound);
        assert!(unreadable_stat(me, &gone).unwrap().is_none());
        // Reaped between the open and the read of its stat.
        let reaped = io::Error::from_raw_os_error(libc::ESRCH);
        assert!(unreadable_stat(me, &reaped).unwrap().is_none());
        let other = io::Error::from(io::ErrorKind::Other);
        assert!(unreadable_stat(me, &other).is_none());
    }

    #[test]
    fn proc_stat_parser_skips_non_utf8_comm_and_fails_closed() {
        assert!(!proc_stat_live_in_group(
            b"123 (bad\xff)name) S 1 999 999\n",
            42
        ));
        assert!(proc_stat_live_in_group(
            b"123 (bad\xff)name) S 1 42 42\n",
            42
        ));
        assert!(!proc_stat_live_in_group(
            b"123 (bad\xff)name) Z 1 42 42\n",
            42
        ));
        assert!(proc_stat_live_in_group(b"123 (truncated", 42));
        assert!(proc_stat_live_in_group(b"123 (bad) S 1 badpgrp\n", 42));
    }
}

#[cfg(windows)]
impl ProcessTree {
    /// Stops every process in the job. Windows has no polite stop for a
    /// console tree, so this is the same as [`ProcessTree::kill`].
    pub(super) fn terminate(&self) -> io::Result<()> {
        self.kill()
    }

    /// Stops every process in the job.
    pub(super) fn kill(&self) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;

        // SAFETY: the job handle is owned by `self` and open.
        if unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Puts a child spawned with `CREATE_SUSPENDED` into a new job, then
    /// resumes it.
    fn adopt(child: &Child) -> io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};

        let process = child
            .raw_handle()
            .ok_or_else(|| io::Error::other("the new process has no handle"))?;
        // SAFETY: null attributes and name ask for an unnamed job with
        // default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `job` is a new, open handle that nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        // SAFETY: both handles are open for the duration of the call.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let pid = child
            .id()
            .ok_or_else(|| io::Error::other("the new process has no id"))?;
        let tree = Self { job };
        if let Err(err) = resume_threads(pid) {
            // A thread resumed before the failure may have started children.
            let _ = tree.kill();
            return Err(err);
        }
        Ok(tree)
    }
}

/// Resumes every thread of process `pid`. Rust's `Command` keeps the handle
/// of the suspended main thread to itself, so the threads are found by
/// snapshot.
#[cfg(windows)]
fn resume_threads(pid: u32) -> io::Result<()> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

    // SAFETY: a thread snapshot takes no pointers.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `snapshot` is a new, open handle that nothing else owns.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut resumed = false;
    // SAFETY: `entry` is a writable THREADENTRY32 with `dwSize` set.
    let mut more = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: OpenThread takes no pointers.
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `thread` is a new, open handle that nothing else owns.
            let thread = unsafe { OwnedHandle::from_raw_handle(thread) };
            // SAFETY: `thread` is open with THREAD_SUSPEND_RESUME access.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            resumed = true;
        }
        // SAFETY: as for Thread32First.
        more = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) } != 0;
    }
    if resumed {
        Ok(())
    } else {
        Err(io::Error::other(
            "no thread of the new process was found to resume",
        ))
    }
}
