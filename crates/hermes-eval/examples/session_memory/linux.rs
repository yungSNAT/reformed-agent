use clap::Parser;
use rustix::io::Errno;
use rustix::process::{pidfd_open, pidfd_send_signal, Pid, PidfdFlags, Signal};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fmt, fs, io};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::time::{Instant, MissedTickBehavior};

/// `read` error for a process that has exited between listing and reading.
const ESRCH: i32 = 3;

#[derive(Parser)]
pub struct Args {
    /// Sessions started at once.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..))]
    sessions: u64,
    /// Milliseconds the mock provider waits before each chat reply.
    #[arg(long, default_value_t = 2000)]
    delay_ms: u64,
    /// Milliseconds between samples.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u64).range(1..))]
    interval_ms: u64,
    /// Milliseconds after which every session is killed and the run marked invalid.
    #[arg(long, default_value_t = 600_000,
          value_parser = clap::value_parser!(u64).range(1..=86_400_000))]
    timeout_ms: u64,
    /// Config template; `{base_url}` becomes the session's URL on the mock provider.
    #[arg(long)]
    config: PathBuf,
    /// Directory for the session homes; a home already in it is refused.
    #[arg(long)]
    work: PathBuf,
    /// One session's command, such as `hermes-agent-ultra -z 'Reply with ok.'`.
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

/// An error printed as its plain message when `main` returns it.
pub struct Failure(String);

impl fmt::Debug for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<E: fmt::Display> From<E> for Failure {
    fn from(error: E) -> Self {
        Self(error.to_string())
    }
}

/// Prepares the session homes, then runs the sessions and the mock provider.
/// `proc_root` is where `/proc` is read.
pub fn run_cli(args: clap::error::Result<Args>, proc_root: &Path) -> Result<Value, Failure> {
    let args = args?;
    let template = fs::read_to_string(&args.config)?;
    if !template.contains("{base_url}") {
        return Err(Failure(format!(
            "{} has no {{base_url}}, so sessions would not use the mock provider",
            args.config.display()
        )));
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    // Sessions run in their own homes, so `--work`, `--config` and a command path with a
    // directory are resolved here first; the command's own arguments are passed unchanged.
    let work = std::path::absolute(&args.work)?;
    fs::create_dir_all(&work)?;
    let path = std::env::var_os("PATH");
    // `setsid(1)` starts the command, so one it cannot run is refused here, before any session.
    let runnable = |meta: fs::Metadata| meta.is_file() && meta.mode() & 0o111 != 0;
    let program = Path::new(&args.command[0]);
    let program = if program.components().count() > 1 {
        let program = std::path::absolute(program)?;
        let meta = fs::metadata(&program)
            .map_err(|error| Failure(format!("{}: {error}", program.display())))?;
        if !runnable(meta) {
            return Err(Failure(format!(
                "{} is not an executable file",
                program.display()
            )));
        }
        program
    } else {
        // A relative entry would be read from each session's home, not from here.
        std::env::split_paths(path.as_deref().unwrap_or_default())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(program))
            .find(|found| fs::metadata(found).is_ok_and(runnable))
            .ok_or_else(|| Failure(format!("{} is not on PATH", program.display())))?
    };
    let session = |name: &str| -> Result<Command, Failure> {
        let home = work.join(name);
        // A home left by an earlier run would carry its state into this one.
        fs::create_dir(&home).map_err(|error| Failure(format!("{}: {error}", home.display())))?;
        let hermes = home.join(".hermes");
        fs::create_dir(&hermes)?;
        let base_url = format!("http://{address}/{name}/v1");
        fs::write(
            hermes.join("config.yaml"),
            template.replace("{base_url}", &base_url),
        )?;
        // `setsid(1)` makes each session lead a POSIX session of its own, so no process outside
        // it can join its process group. It does not fork: the child is no group leader.
        let mut command = Command::new("setsid");
        command.arg("--").arg(&program);
        // Nothing else from the runner's environment (a model override, a provider key,
        // a proxy) can change what is measured.
        command.env_clear();
        if let Some(path) = &path {
            command.env("PATH", path);
        }
        command
            .env("HOME", &home)
            .env("HERMES_HOME", &hermes)
            .current_dir(&home);
        command.stdin(Stdio::null()).stdout(Stdio::null());
        command.stderr(fs::File::create(home.join("stderr.log"))?);
        command.kill_on_drop(true);
        Ok(command)
    };
    let mut version = session("version")?;
    version.arg("--version").stdout(Stdio::piped());
    let sessions = (0..args.sessions)
        .map(|index| {
            let mut command = session(&format!("s{index}"))?;
            command.args(&args.command[1..]);
            Ok(command)
        })
        .collect::<Result<Vec<Command>, Failure>>()?;
    let runtime = tokio::runtime::Runtime::new()?;
    Ok(runtime.block_on(run(&args, proc_root, listener, version, sessions))?)
}

async fn run(
    args: &Args,
    proc_root: &Path,
    listener: std::net::TcpListener,
    mut version: Command,
    sessions: Vec<Command>,
) -> io::Result<Value> {
    let deadline = Instant::now() + Duration::from_millis(args.timeout_ms);
    let mock = Arc::new(Mock {
        delay: Duration::from_millis(args.delay_ms),
        requests: Mutex::new(Requests::new(sessions.len())),
    });
    tokio::spawn(serve(TcpListener::from_std(listener)?, mock.clone()));
    let mut timed_out = false;
    // The command was found before, so a failure here is `setsid(1)`'s own.
    let mut version = version
        .spawn()
        .map_err(|error| io::Error::new(error.kind(), format!("setsid: {error}")))?;
    let stdout = version.stdout.take();
    let mut output = Vec::new();
    let finished = tokio::time::timeout_at(deadline, async {
        if let Some(mut stdout) = stdout {
            // Only the first 64 KiB are kept. The rest is read and dropped, so a long output
            // cannot fill the pipe and block the command; one without end meets the timeout.
            (&mut stdout).take(65536).read_to_end(&mut output).await?;
            tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
        }
        version.wait().await
    })
    .await;
    match finished {
        Ok(status) => {
            status?;
        }
        Err(_) => timed_out = true,
    }
    let version_line = String::from_utf8_lossy(&output);
    let start = Instant::now();
    let mut children = Vec::new();
    if !timed_out {
        for mut command in sessions {
            children.push(command.spawn()?);
        }
    }
    // Each session leads its own process group, so a descendant reparented after its
    // parent exits still counts. A session's group id is trusted only whilst the session is
    // unreaped, as until then its pid, and so the id, cannot be reused; after that a process
    // counts only if it was counted in the last sample or descends from one that was. A group
    // stays measured until no counted process is left in it.
    let ids: Vec<u32> = children.iter().filter_map(Child::id).collect();
    let mut groups = ids.clone();
    // Processes counted in the last sample, by pid, with their start times.
    let mut carried: HashMap<u32, u64> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(args.interval_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut rss, mut pss) = (Vec::new(), Vec::new());
    let (mut failed, mut pss_unreadable, mut peak_processes) = (0, 0, 0);
    let (mut peak_sessions, mut hidden) = (0, 0);
    // Reasons found whilst sampling or cleaning up, reported after the others.
    let mut notes = Vec::new();
    while !timed_out {
        if tokio::time::timeout_at(deadline, ticker.tick())
            .await
            .is_err()
        {
            timed_out = true;
            break;
        }
        let mut running = Vec::new();
        for mut child in children {
            match child.try_wait()? {
                Some(status) => failed += usize::from(!status.success()),
                None => running.push(child),
            }
        }
        children = running;
        let live: Vec<u32> = children.iter().filter_map(Child::id).collect();
        // A session not yet reaped here has a `/proc` entry, as a zombie if it has exited.
        hidden += live
            .iter()
            .filter(|pid| !proc_root.join(pid.to_string()).exists())
            .count();
        let procs = match read_procs(proc_root) {
            Ok(procs) => procs,
            Err(error) => {
                notes.push(format!("could not read {}: {error}", proc_root.display()));
                break;
            }
        };
        let found = members(&procs, &live, &carried);
        groups.retain(|group| {
            live.contains(group) || found.iter().any(|pid| procs[pid].pgrp == *group)
        });
        if groups.is_empty() {
            break;
        }
        // Nothing found whilst a group is live (a session leader that has just exited, or
        // one counted in `hidden`), or found processes that all exited before their sizes
        // were read, gives no sample, never a zero one.
        if found.is_empty() {
            continue;
        }
        let sample = sample_kib(proc_root, &found);
        if sample.rss == 0 && sample.pss_unreadable == 0 {
            continue;
        }
        rss.push(sample.rss);
        pss.push(sample.pss);
        pss_unreadable += sample.pss_unreadable;
        peak_processes = peak_processes.max(found.len());
        // A session counts only when its chat request is in flight and this sample measured
        // the session itself or a process of its group.
        let measured = mock
            .requests()
            .busy()
            .filter(|&index| {
                let id = ids[index];
                found.iter().any(|pid| *pid == id || procs[pid].pgrp == id)
            })
            .count();
        peak_sessions = peak_sessions.max(measured);
        carried = found
            .iter()
            .filter_map(|pid| Some((*pid, procs.get(pid)?.start)))
            .collect();
    }
    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    // What the sessions left is killed, so it cannot weigh on the next run. Sessions not yet
    // reaped (a timed-out run's) keep their pids, and so their group ids, from being reused.
    let leaders: Vec<u32> = children
        .iter()
        .chain(std::iter::once(&version))
        .filter_map(Child::id)
        .collect();
    let cleanup = clean_up(proc_root, &leaders, carried)?;
    if let Some(error) = cleanup.error {
        notes.push(format!(
            "could not read {} at cleanup: {error}; only the sessions not yet reaped were killed",
            proc_root.display()
        ));
    }
    let requests = mock.requests();
    let silent = requests.chats.iter().filter(|&&count| count == 0).count();
    let mut invalid = Vec::new();
    if timed_out {
        invalid.push(format!("timed out after {} ms", args.timeout_ms));
    }
    if failed > 0 {
        invalid.push(format!("{failed} sessions exited with failure"));
    }
    if rss.is_empty() {
        invalid.push("no sample was taken".to_owned());
    }
    if silent > 0 {
        invalid.push(format!("{silent} sessions made no chat request"));
    }
    if u64::try_from(peak_sessions).unwrap_or(u64::MAX) < args.sessions {
        invalid.push(format!(
            "at most {peak_sessions} sessions were measured with a chat request in flight at one sample"
        ));
    }
    if pss_unreadable > 0 {
        invalid.push(format!(
            "PSS was unreadable for {pss_unreadable} process samples"
        ));
    }
    if hidden > 0 {
        invalid.push(format!(
            "a running session was missing from {} at {hidden} reads",
            proc_root.display()
        ));
    }
    invalid.extend(notes);
    Ok(json!({
        "valid": invalid.is_empty(),
        "invalid": invalid,
        "command": args.command.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>(),
        "version": version_line.lines().next().unwrap_or("").trim(),
        "sessions": args.sessions,
        "delay_ms": args.delay_ms,
        "interval_ms": args.interval_ms,
        "timeout_ms": args.timeout_ms,
        "elapsed_ms": elapsed_ms,
        "samples": rss.len(),
        "peak_rss_kib": rss.iter().max(),
        "median_rss_kib": median(rss),
        "peak_pss_kib": pss.iter().max(),
        "median_pss_kib": median(pss),
        "peak_processes": peak_processes,
        "pss_unreadable": pss_unreadable,
        "chat_requests": requests.chats,
        "other_requests": requests.other,
        "peak_concurrent_requests": requests.peak_in_flight,
        "peak_concurrent_sessions": peak_sessions,
        "failed_sessions": failed,
        "left_running": cleanup.killed,
        "reused_ids_skipped": cleanup.reused,
        "timed_out": timed_out,
    }))
}

/// Reads of `/proc` at cleanup before the processes they found are killed.
const CLEANUP_READS: usize = 5;

/// What cleanup did: processes sent SIGKILL, signals not sent because the pid named another
/// process by then, and a `/proc` read that failed.
#[derive(Default)]
struct Cleanup {
    killed: usize,
    reused: usize,
    error: Option<io::Error>,
}

/// Kills what the sessions left: each process in `groups` (led by sessions not yet reaped,
/// so the ids cannot have been reused), each in `known` (pid to start time) that is still
/// the same process, and their descendants. Each read stops the processes it finds, so none
/// of them can start another fork, and finds what they forked before; reads repeat until one finds
/// nothing new, at most `CLEANUP_READS` times, and then every stopped process is killed.
/// When a read fails, only the leaders in `groups` can be found, and they are killed.
fn clean_up(proc_root: &Path, groups: &[u32], mut known: HashMap<u32, u64>) -> io::Result<Cleanup> {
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
fn signal(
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
fn still_same(proc_root: &Path, targets: &HashMap<u32, u64>) -> (Vec<u32>, usize) {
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

/// Whether `status`, read from `/proc/self/status`, gives `pid` as this process's only pid.
/// `NSpid` lists its pid in the pid namespace of that `/proc` and in each one nested below,
/// so a `/proc` of an ancestor namespace lists 2 or more and one of an unrelated namespace
/// does not show this process at all: either way its pids are not the ones signalled.
pub fn same_pid_namespace(status: io::Result<Vec<u8>>, pid: u32) -> bool {
    status.is_ok_and(|status| {
        String::from_utf8_lossy(&status)
            .lines()
            .find_map(|line| line.strip_prefix("NSpid:"))
            .is_some_and(|ids| ids.split_whitespace().eq([pid.to_string().as_str()]))
    })
}

/// The upper median, so a single sample is its own median; none without samples.
fn median(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// A live process's parent, group and start time (clock ticks after boot); the start
/// time tells it apart from a later process given the same pid.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Process {
    ppid: u32,
    pgrp: u32,
    start: u64,
}

/// Every live process under `proc_root`; an error when it cannot be listed or a process's
/// `stat` cannot be read for a reason other than its exit. Zombies are left out: they hold
/// no memory and, having exited, no children.
fn read_procs(proc_root: &Path) -> io::Result<HashMap<u32, Process>> {
    let mut procs = HashMap::new();
    for entry in fs::read_dir(proc_root)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let path = entry.path().join("stat");
        // The command name's bytes are printed raw, so they need not be UTF-8.
        let stat = match fs::read(&path) {
            Ok(stat) => stat,
            // A process that exits between listing and reading is skipped.
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(ESRCH) =>
            {
                continue
            }
            Err(error) => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{}: {error}", path.display()),
                ))
            }
        };
        if let Some(process) = parse_stat(&String::from_utf8_lossy(&stat)) {
            procs.insert(pid, process);
        }
    }
    Ok(procs)
}

/// The fields of `stat` after the command name, which may hold spaces or ')'; none for
/// a zombie or an unreadable line.
fn parse_stat(stat: &str) -> Option<Process> {
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    if *fields.first()? == "Z" {
        return None;
    }
    Some(Process {
        ppid: fields.get(1)?.parse().ok()?,
        pgrp: fields.get(2)?.parse().ok()?,
        start: fields.get(19)?.parse().ok()?,
    })
}

/// The KiB value of a `field` line in `status` or `smaps_rollup`.
fn parse_kib(text: &str, field: &str) -> Option<u64> {
    let line = text.lines().find_map(|line| line.strip_prefix(field))?;
    line.split_whitespace().next()?.parse().ok()
}

/// Every process in the groups, whose pid is a group id or descended from one, and every
/// process counted in the last sample that is still the same process (`carried`: pid to
/// start time) with its descendants, so one that left its group and lost its parent stays
/// counted.
fn members(
    procs: &HashMap<u32, Process>,
    groups: &[u32],
    carried: &HashMap<u32, u64>,
) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&pid, process) in procs {
        children.entry(process.ppid).or_default().push(pid);
    }
    let mut pending: Vec<u32> = procs
        .iter()
        .filter(|&(pid, process)| {
            // A session is in the runner's group until `setsid(1)` calls `setsid(2)`; its
            // pid stays reserved whilst it is unreaped or leads a group.
            groups.contains(&process.pgrp)
                || groups.contains(pid)
                || carried.get(pid) == Some(&process.start)
        })
        .map(|(&pid, _)| pid)
        .collect();
    let mut found = HashSet::new();
    while let Some(pid) = pending.pop() {
        if found.insert(pid) {
            pending.extend(children.get(&pid).into_iter().flatten());
        }
    }
    found
}

/// One sample's sums, in KiB.
#[derive(Debug, Default, PartialEq)]
struct Sample {
    rss: u64,
    pss: u64,
    pss_unreadable: u64,
}

/// Sums `Rss` and `Pss` over `pids`, both from one `smaps_rollup` read per process. A
/// process whose rollup cannot be read (one that is not dumpable) adds its `VmRSS` from
/// `status` and counts in `pss_unreadable`; one with neither (it has exited) adds nothing.
fn sample_kib(proc_root: &Path, pids: &HashSet<u32>) -> Sample {
    let mut sample = Sample::default();
    for pid in pids {
        let dir = proc_root.join(pid.to_string());
        let rollup = fs::read_to_string(dir.join("smaps_rollup")).unwrap_or_default();
        if let (Some(rss), Some(pss)) = (parse_kib(&rollup, "Rss:"), parse_kib(&rollup, "Pss:")) {
            sample.rss += rss;
            sample.pss += pss;
        } else if let Some(rss) = parse_kib(
            // `status` prints the command name raw, so it need not be UTF-8.
            &String::from_utf8_lossy(&fs::read(dir.join("status")).unwrap_or_default()),
            "VmRSS:",
        ) {
            sample.rss += rss;
            sample.pss_unreadable += 1;
        }
    }
    sample
}

mod mock;
use mock::{serve, Mock, Requests};

#[cfg(test)]
mod tests;
