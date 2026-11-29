use super::mock::{chat_session, header, read_request, reply, REPLY};
use super::*;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;

/// The test that acts as a session when this test binary is the session command.
const CLIENT: &str = "linux::tests::session_client";
/// How a config written by `run_mode` starts.
const MARKER: &str = "session-memory-test ";

/// This test binary.
fn test_binary() -> PathBuf {
    fs::read_link("/proc/self/exe").unwrap()
}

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
    let exe = test_binary();
    let mut rest = vec!["--sessions", "2"];
    for (flag, value) in [("--delay-ms", "1000"), ("--interval-ms", "10")] {
        if !extra.contains(&flag) {
            rest.extend([flag, value]);
        }
    }
    rest.extend(extra);
    rest.extend([
        "--",
        exe.to_str().unwrap(),
        CLIENT,
        "--exact",
        "--nocapture",
    ]);
    cli(dir, &format!("{MARKER}{mode} {{base_url}}"), &rest)
}

/// A session in the end-to-end tests, not a test on its own: it acts only when
/// `HERMES_HOME/config.yaml` was written by `run_mode`. Its helpers are left running
/// on purpose, as an agent's would be.
#[test]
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
        if role != "stay" {
            fs::write(
                home.join(format!("{role}.pid")),
                std::process::id().to_string(),
            )
            .unwrap();
        }
        if role == "forker" {
            // Forks after the runner's sample at 1 s and before its next one.
            std::thread::sleep(Duration::from_millis(1500));
            let child = spawn_role("linger", false);
            fs::write(home.join("child.pid"), child.to_string()).unwrap();
        }
        let millis = if role == "stay" { 2500 } else { 60_000 };
        std::thread::sleep(Duration::from_millis(millis));
        return;
    }
    // A coverage build's profiling runtime sets its own marker in this process at start-up.
    let names: Vec<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
    assert!(
        names.iter().all(|name| matches!(
            name.to_str(),
            Some("HERMES_HOME" | "HOME" | "PATH" | "__LLVM_PROFILE_RT_INIT_ONCE")
        )),
        "{names:?}"
    );
    match mode {
        "fail" => panic!("this session fails"),
        "hang" => {
            spawn_role("linger", false);
            std::thread::sleep(Duration::from_secs(60));
        }
        "escape" => {
            // Kept in the group after this process exits.
            spawn_role("stay", false);
            // Leaves the group, then loses its parent when this process exits.
            spawn_role("linger", true);
            chat(base_url);
            std::thread::sleep(Duration::from_millis(300));
        }
        "fork" => {
            // Leaves the group and forks a child after the last sample.
            spawn_role("forker", true);
            chat(base_url);
            std::thread::sleep(Duration::from_millis(500));
        }
        "burst" => {
            // s0 sends 2 chat requests at once; s1 sends its own only after both are answered.
            let done = home.parent().unwrap().parent().unwrap().join("s0.done");
            if home.ends_with("s0/.hermes") {
                std::thread::scope(|scope| {
                    scope.spawn(|| chat(base_url));
                    chat(base_url);
                });
                fs::write(&done, "").unwrap();
            } else {
                for _ in 0..200 {
                    if done.exists() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                chat(base_url);
            }
        }
        _ => chat(base_url),
    }
}

/// Starts this test binary as a helper acting as `role`, in its own process group if
/// `own_group`, and leaves it running; returns its pid.
#[allow(clippy::zombie_processes)]
fn spawn_role(role: &str, own_group: bool) -> u32 {
    let mut command = std::process::Command::new(test_binary());
    command
        .args([CLIENT, "--exact", "--nocapture"])
        .env("SESSION_MEMORY_ROLE", role)
        .stdout(Stdio::null());
    if own_group {
        command.process_group(0);
    }
    command.spawn().unwrap().id()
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

/// The report with the first session's stderr, for assertion messages.
fn explain(dir: &Path, report: &Value) -> String {
    let log = fs::read_to_string(dir.join("work/s0/stderr.log")).unwrap_or_default();
    format!(
        "{report}
s0 stderr:
{log}"
    )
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
    let report = run_mode(dir.path(), "chat", &[]).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(report["valid"], true, "{}", explain(dir.path(), &report));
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
    let report = run_mode(dir.path(), "escape", &[]).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(report["valid"], true, "{}", explain(dir.path(), &report));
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
fn kills_a_child_forked_after_the_last_sample() {
    let dir = tempfile::tempdir().unwrap();
    let report = run_mode(dir.path(), "fork", &["--interval-ms", "1000"])
        .unwrap_or_else(|error| panic!("{error:?}"));
    // Each session's forker and the child it forked after the sample at 1 s.
    assert_eq!(
        report["left_running"],
        4,
        "{}",
        explain(dir.path(), &report)
    );
    for session in ["s0", "s1"] {
        for role in ["forker", "child"] {
            assert_ends(
                &dir.path()
                    .join(format!("work/{session}/.hermes/{role}.pid")),
            );
        }
    }
}

#[test]
fn marks_a_run_whose_sessions_never_overlapped_invalid() {
    let dir = tempfile::tempdir().unwrap();
    let report = run_mode(dir.path(), "burst", &[]).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        report["chat_requests"],
        json!([2, 1]),
        "{}",
        explain(dir.path(), &report)
    );
    // Two requests were in flight at once, but from one session only.
    assert_eq!(report["peak_concurrent_requests"], 2, "{report}");
    assert_eq!(report["valid"], false, "{report}");
    assert_eq!(report["peak_concurrent_sessions"], 1, "{report}");
    assert!(
        report["invalid"]
            .to_string()
            .contains("at most 1 sessions had a chat request in flight at one sample"),
        "{report}"
    );
}

#[test]
fn a_proc_scan_that_cannot_list_or_read_a_process_fails() {
    let dir = tempfile::tempdir().unwrap();
    let scan = |root: &Path| format!("{:?}", read_procs(root));
    assert!(scan(&dir.path().join("absent")).starts_with("Err"));
    // A process that exited between listing and reading is skipped.
    fs::create_dir(dir.path().join("6")).unwrap();
    assert!(
        scan(dir.path()).starts_with("Ok({})"),
        "{}",
        scan(dir.path())
    );
    fs::create_dir_all(dir.path().join("5/stat")).unwrap();
    assert!(scan(dir.path()).starts_with("Err"), "{}", scan(dir.path()));
}

#[test]
fn times_out_and_kills_every_session_process() {
    let dir = tempfile::tempdir().unwrap();
    let report = run_mode(dir.path(), "hang", &["--timeout-ms", "1500"])
        .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(
        report["timed_out"],
        true,
        "{}",
        explain(dir.path(), &report)
    );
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
    let report = run_mode(dir.path(), "fail", &[]).unwrap_or_else(|error| panic!("{error:?}"));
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
        let text =
            format!("00400000-ff r [rollup]\nRss: {rss} kB\nPss: {pss} kB\nPss_Anon: 1 kB\n");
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
    let request = &b"POST /v1/chat/completions HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}extra"[..];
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
