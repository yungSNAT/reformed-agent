//! Cleanup: stopping and killing what the sessions left, through pidfds.

use super::{members, parse_stat, read_procs};
use rustix::io::Errno;
use rustix::process::{pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal};
use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::{fs, io};

/// Reads of `/proc` at cleanup before the processes they found are killed.
const CLEANUP_READS: usize = 5;

/// What cleanup did: processes sent SIGKILL, signals not sent because the pid named another
/// process by then, and a `/proc` read that failed.
#[derive(Default)]
pub(super) struct Cleanup {
    pub(super) killed: usize,
    pub(super) reused: usize,
    pub(super) error: Option<io::Error>,
}

/// Kills what the sessions left: each process in `groups` (led by sessions not yet reaped,
/// so the ids cannot have been reused), each in `known` (pid to start time) that is still
/// the same process, and their descendants. Each read stops the processes it finds, so none
/// of them can start another fork, and finds what they forked before; reads repeat until one finds
/// nothing new, at most `CLEANUP_READS` times, and then every stopped process is killed.
/// When a read fails, only the leaders in `groups` can be found, and they are killed.
pub(super) fn clean_up(
    proc_root: &Path,
    groups: &[u32],
    mut known: HashMap<u32, u64>,
) -> io::Result<Cleanup> {
    let mut cleanup = Cleanup::default();
    let mut stopped: HashMap<u32, u64> = HashMap::new();
    for _ in 0..CLEANUP_READS {
        let procs = match read_procs(proc_root) {
            Ok(procs) => procs,
            Err(error) => {
                cleanup.error = Some(error);
                // Sessions not yet reaped keep their pids, so they need no start-time check.
                let leaders: Vec<u32> = groups.iter().copied().filter(|&pid| pid > 1).collect();
                for sig in [Signal::STOP, Signal::KILL] {
                    send(sig, &leaders)?;
                }
                stopped.retain(|pid, _| !leaders.contains(pid));
                cleanup.killed += leaders.len();
                break;
            }
        };
        let new: HashMap<u32, u64> = members(&procs, groups, &known)
            .into_iter()
            .filter(|pid| !stopped.contains_key(pid))
            .filter_map(|pid| Some((pid, procs.get(&pid)?.start)))
            .collect();
        if new.is_empty() {
            break;
        }
        let (sent, reused) = signal(proc_root, Signal::STOP, &new)?;
        cleanup.reused += reused;
        stopped.extend(sent.into_iter().map(|pid| (pid, new[&pid])));
        known.extend(new);
    }
    let (sent, reused) = signal(proc_root, Signal::KILL, &stopped)?;
    cleanup.reused += reused;
    cleanup.killed += sent.len();
    Ok(cleanup)
}

/// Sends `sig` to each of `targets` that is still the same process; returns the pids it was
/// sent to and how many named another process. A pidfd is taken on each pid before its start
/// time is checked, and the signal goes through it, so a pid reused after the check names a
/// process the signal does not reach. Whether the signal was delivered is not checked: a
/// target that exits in between is no failure.
pub(super) fn signal(
    proc_root: &Path,
    sig: Signal,
    targets: &HashMap<u32, u64>,
) -> io::Result<(Vec<u32>, usize)> {
    let mut handles = HashMap::new();
    for &pid in targets.keys() {
        if let Some(handle) = pidfd(pid)? {
            handles.insert(pid, handle);
        }
    }
    let (mut same, reused) = still_same(proc_root, targets);
    // A pid that named no process when the pidfds were taken is not signalled.
    same.retain(|pid| handles.contains_key(pid));
    for pid in &same {
        let _ = pidfd_send_signal(&handles[pid], sig);
    }
    Ok((same, reused))
}

/// Sends `sig` to `pids`, each a child not yet reaped, whose pid therefore still names it.
fn send(sig: Signal, pids: &[u32]) -> io::Result<()> {
    for &pid in pids {
        if let Some(handle) = pidfd(pid)? {
            let _ = pidfd_send_signal(&handle, sig);
        }
    }
    Ok(())
}

/// A pidfd on the process now at `pid`; none when no process has it.
fn pidfd(pid: u32) -> io::Result<Option<OwnedFd>> {
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return Ok(None);
    };
    match pidfd_open(pid, PidfdFlags::empty()) {
        Ok(handle) => Ok(Some(handle)),
        Err(Errno::SRCH) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The pids in `targets` (pid to start time) still running as that same process, and how
/// many now name another process; one that has exited is in neither. Pids below 2 are left
/// out: 0 and 1 would name this runner's own group and init.
pub(super) fn still_same(proc_root: &Path, targets: &HashMap<u32, u64>) -> (Vec<u32>, usize) {
    let (mut same, mut reused) = (Vec::new(), 0);
    for (&pid, &start) in targets.iter().filter(|&(&pid, _)| pid > 1) {
        let stat = fs::read(proc_root.join(pid.to_string()).join("stat")).unwrap_or_default();
        match parse_stat(&String::from_utf8_lossy(&stat)) {
            Some(process) if process.start == start => same.push(pid),
            Some(_) => reused += 1,
            None => {}
        }
    }
    (same, reused)
}
