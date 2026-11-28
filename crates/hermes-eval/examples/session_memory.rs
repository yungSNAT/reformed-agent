//! Resident memory of N one-shot sessions running at once (Linux only: it samples `/proc`).
//!
//! Each session runs the given command with its own `HOME` and `HERMES_HOME`, whose
//! `config.yaml` is the `--config` template with `{base_url}` replaced by a local mock
//! provider. The mock answers every chat request with a fixed short reply after `--delay-ms`.
//! Each session's stderr goes to `stderr.log` in its home.
//! Every `--interval-ms` the runner sums the resident set of each session's process tree,
//! until all sessions exit, then prints one JSON line with the peak and median of that sum.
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
    use std::collections::HashMap;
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
        let session = |name: &str| -> io::Result<Command> {
            let home = args.work.join(name);
            let hermes = home.join(".hermes");
            fs::create_dir_all(&hermes)?;
            fs::write(hermes.join("config.yaml"), &config)?;
            let mut command = Command::new(&args.command[0]);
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
        let mut samples = Vec::new();
        let mut failed = 0;
        loop {
            // A reaped child has no id, so a reused pid is never counted.
            let roots: Vec<u32> = children.iter().filter_map(Child::id).collect();
            samples.push(tree_rss_kib(&read_procs(Path::new("/proc")), &roots));
            children.retain_mut(|child| match child.try_wait() {
                Ok(Some(status)) => {
                    failed += usize::from(!status.success());
                    false
                }
                _ => true,
            });
            if children.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(args.interval_ms)).await;
        }
        Ok(json!({
            "command": args.command[0].to_string_lossy(),
            "version": version.lines().next().unwrap_or("").trim(),
            "sessions": args.sessions,
            "delay_ms": args.delay_ms,
            "interval_ms": args.interval_ms,
            "samples": samples.len(),
            "peak_rss_kib": samples.iter().max(),
            "median_rss_kib": median(samples),
            "chat_requests": chats.load(Ordering::SeqCst),
            "failed_sessions": failed,
        }))
    }

    /// The upper median, so a single sample is its own median.
    fn median(mut values: Vec<u64>) -> u64 {
        values.sort_unstable();
        values[values.len() / 2]
    }

    /// Parent pid and resident set in KiB of each process under `proc_root`.
    fn read_procs(proc_root: &Path) -> HashMap<u32, (u32, u64)> {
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
            let status = fs::read_to_string(entry.path().join("status")).unwrap_or_default();
            if let Some(ppid) = parse_ppid(&stat) {
                procs.insert(pid, (ppid, parse_rss_kib(&status).unwrap_or(0)));
            }
        }
        procs
    }

    /// The parent pid: the second field after the command name, which may hold spaces or ')'.
    fn parse_ppid(stat: &str) -> Option<u32> {
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    /// `VmRSS` in KiB; kernel threads and zombies have none.
    fn parse_rss_kib(status: &str) -> Option<u64> {
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?;
        line.split_whitespace().next()?.parse().ok()
    }

    /// Summed resident set of the roots and all their descendants.
    fn tree_rss_kib(procs: &HashMap<u32, (u32, u64)>, roots: &[u32]) -> u64 {
        let mut total = 0;
        let mut pending = roots.to_vec();
        while let Some(pid) = pending.pop() {
            total += procs.get(&pid).map_or(0, |&(_, rss)| rss);
            pending.extend(
                procs
                    .iter()
                    .filter(|(_, (ppid, _))| *ppid == pid)
                    .map(|(child, _)| *child),
            );
        }
        total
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
            let script = r#"curl -sf -d '{"stream":true}' "$(cat "$HERMES_HOME/config.yaml")/chat/completions" | grep -q 'data: \[DONE\]'"#;
            let report = run_args(dir.path(), &["--", "sh", "-c", script])
                .unwrap_or_else(|error| panic!("{error:?}"));
            assert_eq!(report["command"], "sh");
            assert_eq!(report["sessions"], 2);
            assert_eq!(report["chat_requests"], 2);
            assert_eq!(report["failed_sessions"], 0);
            let peak = report["peak_rss_kib"].as_u64().unwrap();
            let median = report["median_rss_kib"].as_u64().unwrap();
            assert!(peak > 0 && median <= peak, "{report}");
            assert!(
                report["samples"].as_u64().unwrap() >= 5,
                "a 100 ms reply sampled every 10 ms: {report}"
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
                run_args(dir.path(), &["--", "/nonexistent/session-memory-command"]).unwrap_err();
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
        fn reads_parent_and_resident_set_from_proc_fixtures() {
            let dir = tempfile::tempdir().unwrap();
            let write = |pid: &str, stat: &str, status: Option<&str>| {
                let path = dir.path().join(pid);
                fs::create_dir(&path).unwrap();
                fs::write(path.join("stat"), stat).unwrap();
                if let Some(status) = status {
                    fs::write(path.join("status"), status).unwrap();
                }
            };
            write(
                "10",
                "10 (agent) S 1 10 10",
                Some("Name:\tagent\nVmRSS:\t   4000 kB\n"),
            );
            write("11", "11 (tool (a) b) S 10 10 10", Some("VmRSS:\t500 kB\n"));
            write("12", "12 (zombie) Z 11 10 10", None);
            write("13", "13 (grandchild) S 12 10 10", Some("VmRSS:\t25 kB\n"));
            write("20", "20 (other) S 1 20 20", Some("VmRSS:\t9999 kB\n"));
            write("self", "1 (x) S 0", None);
            write("21", "garbage", None);
            let procs = read_procs(dir.path());
            assert_eq!(procs.len(), 5);
            assert_eq!(procs[&11], (10, 500));
            assert_eq!(procs[&12], (11, 0));
            assert_eq!(tree_rss_kib(&procs, &[10]), 4525);
            assert_eq!(tree_rss_kib(&procs, &[10, 20, 99]), 14524);
            assert!(read_procs(&dir.path().join("absent")).is_empty());
        }

        #[test]
        fn median_is_the_upper_middle_value() {
            assert_eq!(median(vec![7]), 7);
            assert_eq!(median(vec![9, 1, 5, 3]), 5);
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
