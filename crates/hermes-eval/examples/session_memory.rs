//! Memory of N one-shot sessions running at once (Linux only: it samples `/proc`).
//!
//! Each session runs the given command with only `PATH`, its own `HOME` and its own
//! `HERMES_HOME` in its environment. `HERMES_HOME/config.yaml` is the `--config` template with
//! `{base_url}` replaced by that session's URL on a local mock provider, which answers
//! `POST .../chat/completions` with a fixed short reply after `--delay-ms` and anything else
//! with 404. Each session's stderr goes to `stderr.log` in its home.
//! Every `--interval-ms` the runner sums the resident set (RSS) and the proportional set
//! (PSS, which shares each shared page amongst the processes mapping it) over every process
//! of every session, until each session's process group is empty or `--timeout-ms` passes.
//! It then prints one JSON line; a run it marks `"valid": false` exits with status 1.
//!
//! ```text
//! cargo run --release -p hermes-eval --example session_memory -- --sessions 5 \
//!   --config config.yaml --work /tmp/sessions -- hermes-agent-ultra -z 'Reply with ok.'
//! ```

#[cfg(target_os = "linux")]
fn main() -> Result<std::process::ExitCode, linux::Failure> {
    let report = linux::run_cli(clap::Parser::try_parse())?;
    println!("{report}");
    Ok(if report["valid"] == true {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("session_memory samples /proc and runs on Linux only");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use clap::Parser;
    use serde_json::{json, Value};
    use std::collections::{HashMap, HashSet};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;
    use std::{fmt, fs, io};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::process::{Child, Command};
    use tokio::time::{Instant, MissedTickBehavior};

    const MODEL: &str = "mock";
    const REPLY: &str = "ok";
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
            fs::create_dir(&home)
                .map_err(|error| Failure(format!("{}: {error}", home.display())))?;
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
                if let Some(group) = version_group {
                    send_kill(group, true);
                }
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
        // Groups are left only when the run timed out.
        for &group in &groups {
            send_kill(group, true);
        }
        // Counted processes outside every group that outlived the sessions are killed, so
        // they cannot weigh on the next run.
        let procs = read_procs(Path::new(PROC));
        let mut left_running = 0;
        for (pid, start) in &carried {
            if procs
                .get(pid)
                .is_some_and(|process| process.start == *start && !groups.contains(&process.pgrp))
            {
                send_kill(*pid, false);
                left_running += 1;
            }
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

    /// SIGKILL to one process, or to every process in a group.
    fn send_kill(pid: u32, group: bool) {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        // 0 and 1 would name this process's own group and init, and -1 every process.
        if let Ok(pid @ 2..) = i32::try_from(pid) {
            // SAFETY: kill(2) takes two integers and reads no memory of this process.
            unsafe { kill(if group { -pid } else { pid }, 9) };
        }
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
            if let (Some(rss), Some(pss)) = (parse_kib(&rollup, "Rss:"), parse_kib(&rollup, "Pss:"))
            {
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

    /// Requests the mock provider has seen.
    #[derive(Default)]
    struct Requests {
        /// Chat requests by session index.
        chats: Vec<u64>,
        other: u64,
        in_flight: u64,
        peak_in_flight: u64,
    }

    struct Mock {
        delay: Duration,
        requests: Mutex<Requests>,
    }

    impl Mock {
        fn requests(&self) -> MutexGuard<'_, Requests> {
            self.requests.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    async fn serve(listener: TcpListener, mock: Arc<Mock>) {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, mock.clone()));
        }
    }

    async fn answer(mut stream: TcpStream, mock: Arc<Mock>) -> io::Result<()> {
        let (head, body) = read_request(&mut stream).await?;
        let session = chat_session(&head, mock.requests().chats.len());
        let Some(session) = session else {
            mock.requests().other += 1;
            return stream
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
        };
        {
            let mut guard = mock.requests();
            let requests = &mut *guard;
            requests.chats[session] += 1;
            requests.in_flight += 1;
            requests.peak_in_flight = requests.peak_in_flight.max(requests.in_flight);
        }
        tokio::time::sleep(mock.delay).await;
        mock.requests().in_flight -= 1;
        let (kind, text) = reply(&body);
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
            text.len()
        );
        stream.write_all(response.as_bytes()).await
    }

    /// The session index of a `POST /s<index>/.../chat/completions`; none for any other request.
    fn chat_session(head: &str, sessions: usize) -> Option<usize> {
        let mut request_line = head.split_whitespace();
        let (method, target) = (request_line.next()?, request_line.next()?);
        let path = target.split('?').next()?;
        let index: usize = path.strip_prefix("/s")?.split_once('/')?.0.parse().ok()?;
        (method == "POST" && path.ends_with("/chat/completions") && index < sessions)
            .then_some(index)
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    /// Reads more of the request into `buffer`; the stream ending first is an error.
    async fn fill(input: &mut (impl AsyncRead + Unpin), buffer: &mut Vec<u8>) -> io::Result<()> {
        let mut chunk = [0; 8192];
        let read = input.read(&mut chunk).await?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buffer.extend_from_slice(&chunk[..read]);
        Ok(())
    }

    /// Where the line starting at `at` ends, reading more as needed.
    async fn line_end(
        input: &mut (impl AsyncRead + Unpin),
        buffer: &mut Vec<u8>,
        at: usize,
    ) -> io::Result<usize> {
        loop {
            if let Some(end) = buffer.get(at..).and_then(|rest| find(rest, b"\r\n")) {
                return Ok(at + end);
            }
            fill(input, buffer).await?;
        }
    }

    /// The request head and its body, read as far as `content-length` says or decoded from
    /// `transfer-encoding: chunked`, trailers included, so nothing is left unread.
    async fn read_request(mut input: impl AsyncRead + Unpin) -> io::Result<(String, Vec<u8>)> {
        let mut buffer = Vec::new();
        let end = loop {
            if let Some(end) = find(&buffer, b"\r\n\r\n") {
                break end;
            }
            fill(&mut input, &mut buffer).await?;
        };
        let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
        let mut rest = buffer.split_off(end + 4);
        let chunked = header(&head, "transfer-encoding")
            .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
        if !chunked {
            let length = header(&head, "content-length")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0);
            while rest.len() < length {
                fill(&mut input, &mut rest).await?;
            }
            rest.truncate(length);
            return Ok((head, rest));
        }
        let bad_size = || io::Error::new(io::ErrorKind::InvalidData, "bad chunk size");
        let (mut body, mut at) = (Vec::new(), 0);
        loop {
            let end = line_end(&mut input, &mut rest, at).await?;
            let size = std::str::from_utf8(&rest[at..end])
                .ok()
                .and_then(|line| usize::from_str_radix(line.split(';').next()?.trim(), 16).ok())
                .ok_or_else(bad_size)?;
            at = end + 2;
            if size == 0 {
                break;
            }
            let next = at
                .checked_add(size)
                .and_then(|end| end.checked_add(2))
                .ok_or_else(bad_size)?;
            while rest.len() < next {
                fill(&mut input, &mut rest).await?;
            }
            body.extend_from_slice(&rest[at..at + size]);
            at = next;
        }
        // Trailer lines, then the empty line that ends the request.
        loop {
            let end = line_end(&mut input, &mut rest, at).await?;
            if end == at {
                return Ok((head, body));
            }
            at = end + 2;
        }
    }

    /// The value of the header `name` in a request head.
    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    }

    /// Content type and body of a chat completion, streamed when the request asks for it.
    fn reply(body: &[u8]) -> (&'static str, String) {
        let message = json!({"role": "assistant", "content": REPLY});
        let streamed =
            serde_json::from_slice::<Value>(body).is_ok_and(|request| request["stream"] == true);
        if !streamed {
            let completion = json!({
                "id": "mock", "object": "chat.completion", "created": 0, "model": MODEL,
                "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            });
            return ("application/json", completion.to_string());
        }
        let chunk = |delta: Value, finish: Value| {
            json!({
                "id": "mock", "object": "chat.completion.chunk", "created": 0, "model": MODEL,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            })
        };
        let first = chunk(message, Value::Null);
        let last = chunk(json!({}), json!("stop"));
        (
            "text/event-stream",
            format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n"),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{Read, Write};
        use std::os::unix::process::CommandExt;

        /// The test that acts as a session when this test binary is the session command.
        const CLIENT: &str = "linux::tests::session_client";
        /// How a config written by `run_mode` starts.
        const MARKER: &str = "session-memory-test ";

        fn cli(dir: &Path, template: &str, rest: &[&str]) -> Result<Value, Failure> {
            let config = dir.join("config.yaml");
            fs::write(&config, template).unwrap();
            let work = dir.join("work");
            let mut argv = vec![
                "session_memory",
                "--config",
                config.to_str().unwrap(),
                "--work",
                work.to_str().unwrap(),
            ];
            argv.extend(rest);
            run_cli(Args::try_parse_from(argv))
        }

        /// Two sessions of this test binary, each acting as `session_client` in `mode`.
        fn run_mode(dir: &Path, mode: &str, extra: &[&str]) -> Result<Value, Failure> {
            let exe = std::env::current_exe().unwrap();
            let mut rest = vec![
                "--sessions",
                "2",
                "--delay-ms",
                "1000",
                "--interval-ms",
                "10",
            ];
            rest.extend(extra);
            rest.extend(["--", exe.to_str().unwrap(), CLIENT, "--exact"]);
            cli(dir, &format!("{MARKER}{mode} {{base_url}}"), &rest)
        }

        /// A session in the end-to-end tests, not a test on its own: it acts only when
        /// `HERMES_HOME/config.yaml` was written by `run_mode`. Its helpers are left running
        /// on purpose, as an agent's would be.
        #[test]
        #[allow(clippy::zombie_processes)]
        fn session_client() {
            let home = PathBuf::from(std::env::var_os("HERMES_HOME").unwrap_or_default());
            let config = fs::read_to_string(home.join("config.yaml")).unwrap_or_default();
            let Some((mode, base_url)) = config
                .strip_prefix(MARKER)
                .and_then(|rest| rest.split_once(' '))
            else {
                return;
            };
            if let Ok(role) = std::env::var("SESSION_MEMORY_ROLE") {
                if role == "linger" {
                    fs::write(home.join("linger.pid"), std::process::id().to_string()).unwrap();
                }
                let millis = if role == "stay" { 2500 } else { 60_000 };
                std::thread::sleep(Duration::from_millis(millis));
                return;
            }
            let names: Vec<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
            assert!(
                names
                    .iter()
                    .all(|name| matches!(name.to_str(), Some("HERMES_HOME" | "HOME" | "PATH"))),
                "{names:?}"
            );
            let spawn = |role: &str, own_group: bool| {
                let mut command = std::process::Command::new(std::env::current_exe().unwrap());
                command
                    .args([CLIENT, "--exact"])
                    .env("SESSION_MEMORY_ROLE", role)
                    .stdout(Stdio::null());
                if own_group {
                    command.process_group(0);
                }
                command.spawn().unwrap();
            };
            match mode {
                "fail" => panic!("this session fails"),
                "hang" => {
                    spawn("linger", false);
                    std::thread::sleep(Duration::from_secs(60));
                }
                "escape" => {
                    // Kept in the group after this process exits.
                    spawn("stay", false);
                    // Leaves the group, then loses its parent when this process exits.
                    spawn("linger", true);
                    chat(base_url);
                    std::thread::sleep(Duration::from_millis(300));
                }
                _ => chat(base_url),
            }
        }

        /// A model-list probe, answered 404, and a chunked, streamed chat request.
        fn chat(base_url: &str) {
            let (address, path) = base_url
                .strip_prefix("http://")
                .and_then(|rest| rest.split_once('/'))
                .unwrap();
            let send = |request: String| {
                let mut stream = std::net::TcpStream::connect(address).unwrap();
                stream.write_all(request.as_bytes()).unwrap();
                let mut response = String::new();
                stream.read_to_string(&mut response).unwrap();
                response
            };
            let models = send(format!("GET /{path}/models HTTP/1.1\r\n\r\n"));
            assert!(models.starts_with("HTTP/1.1 404"), "{models}");
            let chat = send(format!(
                "POST /{path}/chat/completions HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n\
                 6\r\n{{\"stre\r\n9;x=1\r\nam\":true}}\r\n0\r\nx-trailer: 1\r\n\r\n"
            ));
            assert!(chat.ends_with("data: [DONE]\n\n"), "{chat}");
        }

        /// Waits up to 5 s for the process named in `pid_file` to be gone or a zombie.
        fn assert_ends(pid_file: &Path) {
            let pid = fs::read_to_string(pid_file).unwrap();
            for _ in 0..50 {
                let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
                if parse_stat(&stat).is_none() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            panic!("process {pid} is still running");
        }

        #[test]
        fn measures_sessions_that_reach_the_mock_provider() {
            let dir = tempfile::tempdir().unwrap();
            let report =
                run_mode(dir.path(), "chat", &[]).unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["valid"], true, "{report}");
            assert_eq!(report["invalid"], json!([]));
            assert_eq!(report["command"][1], CLIENT);
            assert_eq!(report["chat_requests"], json!([1, 1]));
            assert_eq!(report["other_requests"], 2);
            assert_eq!(report["peak_concurrent_requests"], 2);
            assert_eq!(report["failed_sessions"], 0);
            assert_eq!(report["pss_unreadable"], 0);
            assert_eq!(report["timed_out"], false);
            for size in ["rss", "pss"] {
                let peak = report[format!("peak_{size}_kib")].as_u64().unwrap();
                let median = report[format!("median_{size}_kib")].as_u64().unwrap();
                assert!(peak > 0 && median <= peak, "{report}");
            }
            assert!(report["samples"].as_u64().unwrap() > 0, "{report}");
            assert!(report["elapsed_ms"].as_u64().unwrap() >= 1000, "{report}");
        }

        #[test]
        fn keeps_counting_a_process_that_left_its_group_and_lost_its_parent() {
            let dir = tempfile::tempdir().unwrap();
            let report =
                run_mode(dir.path(), "escape", &[]).unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["valid"], true, "{report}");
            // Each session's escaped process was still counted when its group emptied.
            assert_eq!(report["left_running"], 2, "{report}");
            assert!(report["peak_processes"].as_u64().unwrap() >= 6, "{report}");
            for session in ["s0", "s1"] {
                assert_ends(
                    &dir.path()
                        .join(format!("work/{session}/.hermes/linger.pid")),
                );
            }
        }

        #[test]
        fn times_out_and_kills_every_session_process() {
            let dir = tempfile::tempdir().unwrap();
            let report = run_mode(dir.path(), "hang", &["--timeout-ms", "1500"])
                .unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["timed_out"], true, "{report}");
            assert_eq!(report["valid"], false, "{report}");
            assert_eq!(report["invalid"][0], "timed out after 1500 ms", "{report}");
            assert!(report["elapsed_ms"].as_u64().unwrap() < 10_000, "{report}");
            for session in ["s0", "s1"] {
                assert_ends(
                    &dir.path()
                        .join(format!("work/{session}/.hermes/linger.pid")),
                );
            }
        }

        #[test]
        fn marks_a_run_with_failed_or_silent_sessions_invalid() {
            let dir = tempfile::tempdir().unwrap();
            let report =
                run_mode(dir.path(), "fail", &[]).unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["valid"], false, "{report}");
            assert_eq!(report["failed_sessions"], 2, "{report}");
            assert_eq!(report["chat_requests"], json!([0, 0]));
            let invalid = report["invalid"].to_string();
            assert!(
                invalid.contains("2 sessions exited with failure")
                    && invalid.contains("2 sessions made no chat request")
                    && invalid.contains("at most 0 chat requests"),
                "{report}"
            );
        }

        #[test]
        fn refuses_arguments_and_set_ups_that_would_mislead() {
            let parse = |extra: &[&str]| {
                let mut argv = vec!["session_memory", "--config", "c", "--work", "w"];
                argv.extend(extra);
                argv.extend(["--", "agent"]);
                Args::try_parse_from(argv).map(|_| ())
            };
            assert!(parse(&[]).is_ok());
            for flag in ["--sessions", "--interval-ms", "--timeout-ms"] {
                assert!(parse(&[flag, "0"]).is_err(), "{flag} 0");
            }
            let literal = tempfile::tempdir().unwrap();
            let error = cli(
                literal.path(),
                "base_url: https://example.invalid/v1",
                &["--", "agent"],
            )
            .unwrap_err();
            assert!(
                format!("{error:?}").contains("has no {base_url}"),
                "{error:?}"
            );
            let reused = tempfile::tempdir().unwrap();
            fs::create_dir_all(reused.path().join("work/version")).unwrap();
            let error = run_mode(reused.path(), "chat", &[]).unwrap_err();
            assert!(format!("{error:?}").contains("File exists"), "{error:?}");
            let missing = tempfile::tempdir().unwrap();
            let error = cli(
                missing.path(),
                "{base_url}",
                &["--", "nonexistent/session-memory-command"],
            )
            .unwrap_err();
            assert!(format!("{error:?}").contains("No such file"), "{error:?}");
            assert!(format!(
                "{:?}",
                run_cli(Args::try_parse_from(["session_memory"])).unwrap_err()
            )
            .contains("--config"));
            // The test harness's own arguments never form a valid command line.
            assert!(super::super::main().is_err());
        }

        #[test]
        fn counts_groups_descendants_and_carried_processes_from_proc_fixtures() {
            let dir = tempfile::tempdir().unwrap();
            let write = |pid: u32, state: &str, ppid: u32, pgrp: u32, files: &[(&str, String)]| {
                let path = dir.path().join(pid.to_string());
                fs::create_dir(&path).unwrap();
                let zeros = " 0".repeat(16);
                let stat = format!(
                    "{pid} (tool (a) b) {state} {ppid} {pgrp}{zeros} {} 0",
                    pid + 100
                );
                fs::write(path.join("stat"), stat).unwrap();
                for (name, text) in files {
                    fs::write(path.join(name), text).unwrap();
                }
            };
            let rollup = |rss: u64, pss: u64| {
                let text = format!(
                    "00400000-ff r [rollup]\nRss: {rss} kB\nPss: {pss} kB\nPss_Anon: 1 kB\n"
                );
                ("smaps_rollup", text)
            };
            let status = |rss: u64| ("status", format!("Name:\tx\nVmRSS:\t {rss} kB\n"));
            // Session group 10: the rollup is read, not `status`.
            write(10, "S", 1, 10, &[rollup(4000, 3000), status(9)]);
            write(11, "S", 10, 10, &[rollup(500, 400)]);
            write(12, "Z", 11, 10, &[]);
            write(14, "S", 1, 10, &[rollup(7, 5)]);
            // A child of 11 in its own group whose rollup is unreadable.
            write(15, "S", 11, 15, &[status(100)]);
            // Left its group and lost its parent, with a child: found only when carried.
            write(16, "S", 1, 16, &[rollup(60, 50)]);
            write(17, "S", 16, 16, &[rollup(3, 2)]);
            write(20, "S", 1, 20, &[rollup(9999, 9999)]);
            fs::create_dir(dir.path().join("self")).unwrap();
            fs::write(dir.path().join("self/stat"), "1 (x) S 0").unwrap();
            fs::create_dir(dir.path().join("21")).unwrap();
            fs::write(dir.path().join("21/stat"), "garbage").unwrap();
            let procs = read_procs(dir.path());
            assert_eq!(procs.len(), 7);
            assert_eq!(
                procs[&11],
                Process {
                    ppid: 10,
                    pgrp: 10,
                    start: 111
                }
            );
            let sizes = |groups: &[u32], carried: &[(u32, u64)]| {
                let carried = carried.iter().copied().collect();
                sample_kib(dir.path(), &members(&procs, groups, &carried))
            };
            let session = Sample {
                rss: 4607,
                pss: 3405,
                pss_unreadable: 1,
            };
            assert_eq!(sizes(&[10], &[]), session);
            assert_eq!(
                sizes(&[10], &[(16, 116)]),
                Sample {
                    rss: 4670,
                    pss: 3457,
                    pss_unreadable: 1
                }
            );
            // A carried pid with another start time is a different process.
            assert_eq!(sizes(&[10], &[(16, 999)]), session);
            assert_eq!(
                sizes(&[10, 20, 99], &[]),
                Sample {
                    rss: 14606,
                    pss: 13404,
                    pss_unreadable: 1
                }
            );
            assert!(read_procs(&dir.path().join("absent")).is_empty());
        }

        #[test]
        fn median_is_the_upper_middle_value() {
            assert_eq!(median(vec![7]), Some(7));
            assert_eq!(median(vec![9, 1, 5, 3]), Some(5));
            assert_eq!(median(Vec::new()), None);
        }

        #[test]
        fn counts_only_chat_completions_of_known_sessions() {
            assert_eq!(
                chat_session("POST /s1/v1/chat/completions HTTP/1.1", 2),
                Some(1)
            );
            assert_eq!(
                chat_session("POST /s0/v1/chat/completions?x=1 HTTP/1.1", 2),
                Some(0)
            );
            for head in [
                "GET /s0/v1/chat/completions HTTP/1.1",
                "POST /s0/v1/responses HTTP/1.1",
                "POST /s2/v1/chat/completions HTTP/1.1",
                "POST /version/v1/chat/completions HTTP/1.1",
                "POST /api/show HTTP/1.1",
                "",
            ] {
                assert_eq!(chat_session(head, 2), None, "{head}");
            }
        }

        #[tokio::test]
        async fn reads_a_request_by_content_length_or_chunks() {
            let request =
                &b"POST /v1/chat/completions HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}extra"[..];
            assert_eq!(read_request(request).await.unwrap().1, b"{}");
            let chunked = &b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2;x=y\r\n{}\r\n1\r\n \r\n0\r\nTrailer: z\r\n\r\n"[..];
            let (head, body) = read_request(chunked).await.unwrap();
            assert!(head.starts_with("POST"));
            assert_eq!(body, b"{} ");
            for truncated in [
                &b"POST / HTTP/1.1\r\ncontent-length: 9\r\n\r\n{}"[..],
                &b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n2\r\n{}"[..],
            ] {
                let error = read_request(truncated).await.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
            }
            let bad = &b"POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\nzz\r\n"[..];
            let error = read_request(bad).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(header("GET / HTTP/1.1\r\nHost: x", "content-length"), None);
        }

        #[test]
        fn replies_with_a_completion_or_a_stream() {
            let (kind, body) = reply(br#"{"stream":false}"#);
            let completion: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                (kind, &completion["choices"][0]["message"]["content"]),
                ("application/json", &json!(REPLY))
            );
            let (kind, stream) = reply(br#"{"stream": true}"#);
            assert_eq!(kind, "text/event-stream");
            let first: Value = serde_json::from_str(
                stream
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("data: ")
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(first["choices"][0]["delta"]["content"], REPLY);
            assert!(stream.ends_with("data: [DONE]\n\n"));
        }
    }
}
