//! Resident memory of N one-shot sessions running at once (Linux only: it samples `/proc`).
//!
//! Each session runs the given command with its own `HOME` and `HERMES_HOME`, whose
//! `config.yaml` is the `--config` template with `{base_url}` replaced by a local mock
//! provider. The mock answers every chat request with a fixed short reply after `--delay-ms`.
//! Each session's stderr goes to `stderr.log` in its home.
//! Every `--interval-ms` the runner sums the resident set (RSS) and the proportional set
//! (PSS, which shares each shared page amongst the processes mapping it) over every process
//! in each session's process group or descended from it, until none is left. It then prints
//! one JSON line with the peak and median of both sums.
//!
//! ```text
//! cargo run --release -p hermes-eval --example session_memory -- --sessions 5 \
//!   --config config.yaml --work /tmp/sessions -- hermes-agent-ultra -z 'Reply with ok.'
//! ```

#[cfg(target_os = "linux")]
fn main() -> Result<(), linux::Failure> {
    linux::run_cli(clap::Parser::try_parse()).map(|report| println!("{report}"))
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
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use std::{fmt, fs, io};
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::process::{Child, Command};
    use tokio::time::MissedTickBehavior;

    const MODEL: &str = "mock";
    const REPLY: &str = "ok";

    #[derive(Parser)]
    pub struct Args {
        /// Sessions started at once.
        #[arg(long, default_value_t = 1)]
        sessions: usize,
        /// Milliseconds the mock provider waits before each chat reply.
        #[arg(long, default_value_t = 2000)]
        delay_ms: u64,
        /// Milliseconds between samples.
        #[arg(long, default_value_t = 50)]
        interval_ms: u64,
        /// Config template; `{base_url}` becomes the mock provider's URL.
        #[arg(long)]
        config: PathBuf,
        /// Directory for the session homes.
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
    pub fn run_cli(args: clap::error::Result<Args>) -> Result<String, Failure> {
        let args = args?;
        let template = fs::read_to_string(&args.config)?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let config = template.replace(
            "{base_url}",
            &format!("http://{}/v1", listener.local_addr()?),
        );
        // Sessions run in their own homes, so relative paths are resolved here first.
        let work = std::path::absolute(&args.work)?;
        let program = Path::new(&args.command[0]);
        let program = if program.components().count() > 1 {
            std::path::absolute(program)?
        } else {
            program.to_path_buf()
        };
        let session = |name: &str| -> io::Result<Command> {
            let home = work.join(name);
            let hermes = home.join(".hermes");
            fs::create_dir_all(&hermes)?;
            fs::write(hermes.join("config.yaml"), &config)?;
            let mut command = Command::new(&program);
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
            .collect::<io::Result<Vec<Command>>>()?;
        let runtime = tokio::runtime::Runtime::new()?;
        Ok(runtime
            .block_on(run(&args, listener, version, sessions))?
            .to_string())
    }

    async fn run(
        args: &Args,
        listener: std::net::TcpListener,
        mut version: Command,
        sessions: Vec<Command>,
    ) -> io::Result<Value> {
        let chats = Arc::new(AtomicU64::new(0));
        let delay = Duration::from_millis(args.delay_ms);
        tokio::spawn(serve(
            TcpListener::from_std(listener)?,
            delay,
            chats.clone(),
        ));
        let version = version.output().await?;
        let version = String::from_utf8_lossy(&version.stdout);
        let mut children = sessions
            .into_iter()
            .map(|mut command| command.spawn())
            .collect::<io::Result<Vec<Child>>>()?;
        // Each session leads its own process group, so a descendant reparented after its
        // parent exits still counts. A group stays measured until it has no process left.
        let mut groups: Vec<u32> = children.iter().filter_map(Child::id).collect();
        let mut ticker = tokio::time::interval(Duration::from_millis(args.interval_ms));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (mut rss, mut pss, mut failed) = (Vec::new(), Vec::new(), 0);
        loop {
            ticker.tick().await;
            let mut running = Vec::new();
            for mut child in children {
                match child.try_wait()? {
                    Some(status) => failed += usize::from(!status.success()),
                    None => running.push(child),
                }
            }
            children = running;
            let live: Vec<u32> = children.iter().filter_map(Child::id).collect();
            let procs = read_procs(Path::new("/proc"));
            // An emptied group is dropped for good, so a later process reusing its id is never counted.
            groups.retain(|group| {
                live.contains(group) || procs.values().any(|process| process.pgrp == *group)
            });
            if groups.is_empty() {
                break;
            }
            let found = members(&procs, &groups);
            rss.push(found.iter().map(|pid| procs[pid].rss).sum::<u64>());
            pss.push(found.iter().map(|pid| procs[pid].pss).sum::<u64>());
        }
        Ok(json!({
            "command": args.command[0].to_string_lossy(),
            "version": version.lines().next().unwrap_or("").trim(),
            "sessions": args.sessions,
            "delay_ms": args.delay_ms,
            "interval_ms": args.interval_ms,
            "samples": rss.len(),
            "peak_rss_kib": rss.iter().max(),
            "median_rss_kib": median(rss),
            "peak_pss_kib": pss.iter().max(),
            "median_pss_kib": median(pss),
            "chat_requests": chats.load(Ordering::SeqCst),
            "failed_sessions": failed,
        }))
    }

    /// The upper median, so a single sample is its own median; none without samples.
    fn median(mut values: Vec<u64>) -> Option<u64> {
        values.sort_unstable();
        values.get(values.len() / 2).copied()
    }

    /// One process: parent, process group, and resident and proportional set sizes in KiB.
    #[derive(Debug, PartialEq)]
    struct Proc {
        ppid: u32,
        pgrp: u32,
        rss: u64,
        pss: u64,
    }

    /// Every process under `proc_root`. Sizes are 0 where unreadable: kernel threads,
    /// zombies and processes that exit between listing and reading.
    fn read_procs(proc_root: &Path) -> HashMap<u32, Proc> {
        let mut procs = HashMap::new();
        for entry in fs::read_dir(proc_root).into_iter().flatten().flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok())
            else {
                continue;
            };
            let read = |name: &str| fs::read_to_string(entry.path().join(name)).unwrap_or_default();
            if let Some((ppid, pgrp)) = parse_stat(&read("stat")) {
                let rss = parse_kib(&read("status"), "VmRSS:").unwrap_or(0);
                let pss = parse_kib(&read("smaps_rollup"), "Pss:").unwrap_or(0);
                procs.insert(
                    pid,
                    Proc {
                        ppid,
                        pgrp,
                        rss,
                        pss,
                    },
                );
            }
        }
        procs
    }

    /// Parent pid and process group: the 2nd and 3rd fields after the command name,
    /// which may hold spaces or ')'.
    fn parse_stat(stat: &str) -> Option<(u32, u32)> {
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
        Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
    }

    /// The KiB value of a `field` line in `status` or `smaps_rollup`.
    fn parse_kib(text: &str, field: &str) -> Option<u64> {
        let line = text.lines().find_map(|line| line.strip_prefix(field))?;
        line.split_whitespace().next()?.parse().ok()
    }

    /// Every process in the groups, and every descendant of one, even in another group.
    fn members(procs: &HashMap<u32, Proc>, groups: &[u32]) -> HashSet<u32> {
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&pid, process) in procs {
            children.entry(process.ppid).or_default().push(pid);
        }
        let mut pending: Vec<u32> = procs
            .iter()
            .filter(|(_, process)| groups.contains(&process.pgrp))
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

    async fn serve(listener: TcpListener, delay: Duration, chats: Arc<AtomicU64>) {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, delay, chats.clone()));
        }
    }

    async fn answer(
        mut stream: TcpStream,
        delay: Duration,
        chats: Arc<AtomicU64>,
    ) -> io::Result<()> {
        let (head, body) = read_request(&mut stream).await?;
        if head.starts_with("POST") {
            chats.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(delay).await;
        }
        let (kind, text) = reply(&head, &body);
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
            text.len()
        );
        stream.write_all(response.as_bytes()).await
    }

    /// The request head and its body, read as far as `content-length` says.
    async fn read_request(mut input: impl AsyncRead + Unpin) -> io::Result<(String, Vec<u8>)> {
        let mut buffer = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
                let total = end + 4 + content_length(&head);
                if buffer.len() >= total {
                    return Ok((head, buffer[end + 4..total].to_vec()));
                }
            }
            let read = input.read(&mut chunk).await?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn content_length(head: &str) -> usize {
        head.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
            .and_then(|(_, value)| value.trim().parse().ok())
            .unwrap_or(0)
    }

    /// Content type and body: a model list for a GET, otherwise a chat completion,
    /// streamed when the request asks for it.
    fn reply(head: &str, body: &[u8]) -> (&'static str, String) {
        if head.starts_with("GET") {
            let models = json!({"object": "list", "data": [{"id": MODEL, "object": "model"}]});
            return ("application/json", models.to_string());
        }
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

        fn run_args(dir: &Path, extra: &[&str]) -> Result<Value, Failure> {
            let config = dir.join("config.yaml");
            fs::write(&config, "{base_url}").unwrap();
            let (config, work) = (config.to_str().unwrap(), dir.join("work"));
            let mut argv = vec![
                "session_memory",
                "--config",
                config,
                "--work",
                work.to_str().unwrap(),
            ];
            argv.extend([
                "--sessions",
                "2",
                "--delay-ms",
                "100",
                "--interval-ms",
                "10",
            ]);
            argv.extend(extra);
            Ok(serde_json::from_str(&run_cli(Args::try_parse_from(argv))?).unwrap())
        }

        #[test]
        fn measures_sessions_that_reach_the_mock_provider() {
            let dir = tempfile::tempdir().unwrap();
            // The backgrounded sleep is reparented when its subshell exits, and still counted.
            let script = r#"(sleep 0.5 &); curl -sf -d '{"stream":true}' "$(cat "$HERMES_HOME/config.yaml")/chat/completions" | grep -q 'data: \[DONE\]'"#;
            let report = run_args(dir.path(), &["--", "sh", "-c", script])
                .unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["command"], "sh");
            assert_eq!(report["sessions"], 2);
            assert_eq!(report["chat_requests"], 2);
            assert_eq!(report["failed_sessions"], 0);
            for size in ["rss", "pss"] {
                let peak = report[format!("peak_{size}_kib")].as_u64().unwrap();
                let median = report[format!("median_{size}_kib")].as_u64().unwrap();
                assert!(peak > 0 && median <= peak, "{report}");
            }
            assert!(
                report["samples"].as_u64().unwrap() >= 25,
                "a 500 ms reparented sleep sampled every 10 ms: {report}"
            );
        }

        #[test]
        fn counts_failed_sessions_and_reports_the_version_line() {
            let dir = tempfile::tempdir().unwrap();
            let report =
                run_args(dir.path(), &["--", "false"]).unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["failed_sessions"], 2);
            assert_eq!(report["chat_requests"], 0);
            assert!(
                report["version"].as_str().unwrap().contains("false"),
                "{report}"
            );
        }

        #[test]
        fn reports_errors_as_plain_messages() {
            let dir = tempfile::tempdir().unwrap();
            let missing =
                run_args(dir.path(), &["--", "nonexistent/session-memory-command"]).unwrap_err();
            assert!(
                format!("{missing:?}").contains("No such file"),
                "{missing:?}"
            );
            assert!(format!(
                "{:?}",
                run_cli(Args::try_parse_from(["session_memory"])).unwrap_err()
            )
            .contains("--config"));
            // The test harness's own arguments never form a valid command line.
            assert!(super::super::main().is_err());
        }

        #[test]
        fn counts_process_groups_and_their_descendants_from_proc_fixtures() {
            let dir = tempfile::tempdir().unwrap();
            let write = |pid: &str, stat: &str, kib: Option<(u64, u64)>| {
                let path = dir.path().join(pid);
                fs::create_dir(&path).unwrap();
                fs::write(path.join("stat"), stat).unwrap();
                if let Some((rss, pss)) = kib {
                    let status = format!("Name:\tx\nVmRSS:\t {rss} kB\n");
                    fs::write(path.join("status"), status).unwrap();
                    let rollup = format!("Rss: {rss} kB\nPss: {pss} kB\n");
                    fs::write(path.join("smaps_rollup"), rollup).unwrap();
                }
            };
            write("10", "10 (agent) S 1 10 10", Some((4000, 3000)));
            write("11", "11 (tool (a) b) S 10 10 10", Some((500, 400)));
            write("12", "12 (zombie) Z 11 10 10", None);
            write("14", "14 (reparented) S 1 10 10", Some((7, 5)));
            write("15", "15 (own group) S 11 15 15", Some((100, 90)));
            write("20", "20 (other) S 1 20 20", Some((9999, 9999)));
            write("self", "1 (x) S 0", None);
            write("21", "garbage", None);
            let procs = read_procs(dir.path());
            assert_eq!(procs.len(), 6);
            let tool = Proc {
                ppid: 10,
                pgrp: 10,
                rss: 500,
                pss: 400,
            };
            assert_eq!(procs[&11], tool);
            assert_eq!((procs[&12].rss, procs[&12].pss), (0, 0));
            let sum = |found: HashSet<u32>| {
                let rss = found.iter().map(|pid| procs[pid].rss).sum::<u64>();
                (rss, found.iter().map(|pid| procs[pid].pss).sum::<u64>())
            };
            assert_eq!(sum(members(&procs, &[10])), (4607, 3495));
            assert_eq!(sum(members(&procs, &[10, 20, 99])), (14606, 13494));
            assert!(read_procs(&dir.path().join("absent")).is_empty());
        }

        #[test]
        fn median_is_the_upper_middle_value() {
            assert_eq!(median(vec![7]), Some(7));
            assert_eq!(median(vec![9, 1, 5, 3]), Some(5));
            assert_eq!(median(Vec::new()), None);
        }

        #[tokio::test]
        async fn reads_a_request_up_to_its_content_length() {
            let request: &[u8] =
                b"POST /v1/chat/completions HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}extra";
            let (head, body) = read_request(request).await.unwrap();
            assert!(head.starts_with("POST"));
            assert_eq!(body, b"{}");
            let truncated: &[u8] = b"POST / HTTP/1.1\r\ncontent-length: 9\r\n\r\n{}";
            let error = read_request(truncated).await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
            assert_eq!(content_length("GET / HTTP/1.1\r\nHost: x"), 0);
        }

        #[test]
        fn replies_with_models_a_completion_or_a_stream() {
            let (kind, models) = reply("GET /v1/models HTTP/1.1", b"");
            assert_eq!(kind, "application/json");
            assert!(models.contains("\"mock\""));
            let (kind, body) = reply("POST /v1/chat/completions HTTP/1.1", br#"{"stream":false}"#);
            let completion: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(
                (kind, &completion["choices"][0]["message"]["content"]),
                ("application/json", &json!(REPLY))
            );
            let (kind, stream) =
                reply("POST /v1/chat/completions HTTP/1.1", br#"{"stream": true}"#);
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
