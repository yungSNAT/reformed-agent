use clap::Parser;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fmt, fs, io};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::time::{Instant, MissedTickBehavior};

const PROC: &str = "/proc";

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
pub fn run_cli(args: clap::error::Result<Args>) -> Result<Value, Failure> {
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
    let program = Path::new(&args.command[0]);
    let program = if program.components().count() > 1 {
        std::path::absolute(program)?
    } else {
        program.to_path_buf()
    };
    let path = std::env::var_os("PATH");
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
        let mut command = Command::new(&program);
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
        command.kill_on_drop(true).process_group(0);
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
    Ok(runtime.block_on(run(&args, listener, version, sessions))?)
}

async fn run(
    args: &Args,
    listener: std::net::TcpListener,
    mut version: Command,
    sessions: Vec<Command>,
) -> io::Result<Value> {
    let deadline = Instant::now() + Duration::from_millis(args.timeout_ms);
    let mock = Arc::new(Mock {
        delay: Duration::from_millis(args.delay_ms),
        requests: Mutex::new(Requests {
            chats: vec![0; sessions.len()],
            ..Requests::default()
        }),
    });
    tokio::spawn(serve(TcpListener::from_std(listener)?, mock.clone()));
    let mut timed_out = false;
    let version = version.spawn()?;
    let version_group = version.id();
    let version = match tokio::time::timeout_at(deadline, version.wait_with_output()).await {
        Ok(output) => output?.stdout,
        Err(_) => {
            timed_out = true;
            send_kill(version_group.as_slice(), &[]).await?;
            Vec::new()
        }
    };
    let version = String::from_utf8_lossy(&version);
    let start = Instant::now();
    let mut children = Vec::new();
    if !timed_out {
        for mut command in sessions {
            children.push(command.spawn()?);
        }
    }
    // Each session leads its own process group, so a descendant reparented after its
    // parent exits still counts. A group stays measured until it has no process left.
    let mut groups: Vec<u32> = children.iter().filter_map(Child::id).collect();
    // Processes counted in the last sample, by pid, with their start times.
    let mut carried: HashMap<u32, u64> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(args.interval_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let (mut rss, mut pss) = (Vec::new(), Vec::new());
    let (mut failed, mut pss_unreadable, mut peak_processes) = (0, 0, 0);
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
        let procs = read_procs(Path::new(PROC));
        // A group seen empty is dropped for good, so a process reusing its id after that is not counted.
        groups.retain(|group| {
            live.contains(group) || procs.values().any(|process| process.pgrp == *group)
        });
        if groups.is_empty() {
            break;
        }
        let found = members(&procs, &groups, &carried);
        let sample = sample_kib(Path::new(PROC), &found);
        rss.push(sample.rss);
        pss.push(sample.pss);
        pss_unreadable += sample.pss_unreadable;
        peak_processes = peak_processes.max(found.len());
        carried = found
            .iter()
            .filter_map(|pid| Some((*pid, procs.get(pid)?.start)))
            .collect();
    }
    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Counted processes outside every group that outlived the sessions are killed, so
    // they cannot weigh on the next run, and so are the groups a timed-out run leaves.
    let procs = read_procs(Path::new(PROC));
    let left: Vec<u32> = carried
        .iter()
        .filter(|&(pid, start)| {
            procs
                .get(pid)
                .is_some_and(|process| process.start == *start && !groups.contains(&process.pgrp))
        })
        .map(|(&pid, _)| pid)
        .collect();
    send_kill(&groups, &left).await?;
    let left_running = left.len();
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
    if requests.peak_in_flight < args.sessions {
        invalid.push(format!(
            "at most {} chat requests were in flight at once",
            requests.peak_in_flight
        ));
    }
    if pss_unreadable > 0 {
        invalid.push(format!(
            "PSS was unreadable for {pss_unreadable} process samples"
        ));
    }
    Ok(json!({
        "valid": invalid.is_empty(),
        "invalid": invalid,
        "command": args.command.iter().map(|part| part.to_string_lossy()).collect::<Vec<_>>(),
        "version": version.lines().next().unwrap_or("").trim(),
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
        "failed_sessions": failed,
        "left_running": left_running,
        "timed_out": timed_out,
    }))
}

/// SIGKILL, through `kill(1)`, to every process in `groups` and to each of `pids`. Ids below 2
/// are skipped: 0 and 1 would name this runner's own group and init. Its exit status is not
/// checked, as a target that has already exited is no failure here.
async fn send_kill(groups: &[u32], pids: &[u32]) -> io::Result<()> {
    let targets: Vec<String> = groups
        .iter()
        .filter(|&&id| id > 1)
        .map(|id| format!("-{id}"))
        .chain(pids.iter().filter(|&&id| id > 1).map(u32::to_string))
        .collect();
    if !targets.is_empty() {
        Command::new("kill")
            .args(["-KILL", "--"])
            .args(&targets)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await?;
    }
    Ok(())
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

/// Every live process under `proc_root`. Zombies are left out: they hold no memory and,
/// having exited, no children.
fn read_procs(proc_root: &Path) -> HashMap<u32, Process> {
    let mut procs = HashMap::new();
    for entry in fs::read_dir(proc_root).into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        // A process that exits between listing and reading is skipped.
        let stat = fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        if let Some(process) = parse_stat(&stat) {
            procs.insert(pid, process);
        }
    }
    procs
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

/// Every process in the groups or descended from one, and every process counted in the
/// last sample that is still the same process (`carried`: pid to start time) with its
/// descendants, so one that left its group and lost its parent stays counted.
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
            groups.contains(&process.pgrp) || carried.get(pid) == Some(&process.start)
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
            &fs::read_to_string(dir.join("status")).unwrap_or_default(),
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
