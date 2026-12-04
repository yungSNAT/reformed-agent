//! The engine supervisor against a stand-in engine (`examples/engine_fixture.rs`): the token's
//! route, the ready line, restarts, the version match and the child's end with the app.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reformed_desktop::engine::{
    child_env, judge_version, locate, parse_ready, redact, Clock, Config, Decision, EngineState,
    Event, Policy, Supervisor, SystemClock, Token,
};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_engine-fixture"))
}

/// A running supervisor, its states in order and the lines it logged.
struct Rig {
    supervisor: Supervisor,
    states: Receiver<EngineState>,
    log: Arc<Mutex<Vec<String>>>,
    _home: tempfile::TempDir,
}

fn config(mode: &[&str], home: &Path, log: &Arc<Mutex<Vec<String>>>) -> Config {
    let mut config = Config::new(fixture(), home.to_owned());
    config.prefix_args = mode.iter().map(OsString::from).collect();
    // The instrumented stand-in writes its profile where the test run's own go.
    config.extra_env = std::env::vars_os()
        .filter(|(name, _)| name == "LLVM_PROFILE_FILE")
        .collect();
    let sink = Arc::clone(log);
    config.log = Arc::new(move |line: &str| sink.lock().unwrap().push(line.to_owned()));
    config
}

fn rig_with(mode: &[&str], clock: Option<Arc<dyn Clock>>, tweak: impl FnOnce(&mut Config)) -> Rig {
    let home = tempfile::tempdir().unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut config = config(mode, home.path(), &log);
    tweak(&mut config);
    let (tx, states) = channel();
    let on_change = Arc::new(move |state: &EngineState| {
        let _ = tx.send(state.clone());
    });
    let supervisor = match clock {
        Some(clock) => Supervisor::start_with_clock(config, clock, on_change),
        None => Supervisor::start(config, on_change),
    };
    Rig {
        supervisor,
        states,
        log,
        _home: home,
    }
}

fn rig(mode: &[&str]) -> Rig {
    rig_with(mode, None, |_| {})
}

impl Rig {
    /// The next state matching `want`, within 30 s (a failure is reported with the states seen).
    fn until(&self, what: &str, want: impl Fn(&EngineState) -> bool) -> EngineState {
        let mut seen = Vec::new();
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.states.recv_timeout(left) {
                Ok(state) if want(&state) => return state,
                Ok(state) => seen.push(state.message()),
                Err(_) => panic!("no state '{what}'; saw {seen:?}"),
            }
        }
    }

    fn running(&self) -> reformed_desktop::engine::Endpoint {
        match self.until("running", |s| matches!(s, EngineState::Running(_))) {
            EngineState::Running(endpoint) => endpoint,
            _ => unreachable!(),
        }
    }

    fn logged(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

/// A clock that never sleeps and remembers what it was asked to wait.
#[derive(Default)]
struct Instant0 {
    waits: Mutex<Vec<Duration>>,
}

impl Clock for Instant0 {
    fn now(&self) -> Duration {
        Duration::ZERO
    }

    fn wait(&self, events: &Receiver<Event>, delay: Duration) -> Option<Event> {
        self.waits.lock().unwrap().push(delay);
        events.try_recv().ok()
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// The size of `path` stops changing: the writer is gone.
fn stops_growing(path: &Path) {
    wait_for("the beat file to stop growing", || {
        let before = file_len(path);
        std::thread::sleep(Duration::from_millis(400));
        file_len(path) == before
    });
}

// ---- the token ----

#[test]
fn a_token_is_64_hex_characters_that_differ_each_time() {
    let (a, b) = (Token::generate().unwrap(), Token::generate().unwrap());
    assert_eq!(a.expose().len(), 64);
    assert!(a.expose().bytes().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(a.expose(), b.expose());
}

#[test]
fn a_token_shows_no_value_and_is_zeroised_on_drop() {
    fn zeroises<T: zeroize::ZeroizeOnDrop>() {}
    zeroises::<Token>();
    let token = Token::generate().unwrap();
    assert_eq!(format!("{token:?}"), "Token(..)");
    let state = EngineState::Running(reformed_desktop::engine::Endpoint {
        addr: "127.0.0.1:9".parse().unwrap(),
        token: token.clone(),
        run: 1,
    });
    assert!(!format!("{state:?}").contains(token.expose()));
    assert!(!state.message().contains(token.expose()));
}

#[test]
fn token_shaped_text_is_removed_from_log_lines() {
    let token = Token::generate().unwrap();
    let line = format!("auth {} failed", token.expose());
    assert_eq!(redact(&line, &token), "auth [removed] failed");
    let other = format!("key {} end", "ab".repeat(30));
    assert_eq!(redact(&other, &token), "key [removed] end");
    assert_eq!(
        redact("path C:/short/name 12345", &token),
        "path C:/short/name 12345"
    );
}

// ---- finding the engine ----

#[test]
fn the_engine_is_the_sibling_of_the_app_or_a_named_fallback_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("reformed-desktop");
    let name = format!("hermes{}", std::env::consts::EXE_SUFFIX);
    let none: &[PathBuf] = &[];

    let missing = locate(&exe, none).unwrap_err();
    assert!(missing.contains(&name), "{missing}");
    assert!(missing.contains("next to this app"), "{missing}");
    assert!(!missing.contains("PATH"), "{missing}");

    std::fs::write(dir.path().join(&name), b"").unwrap();
    assert_eq!(locate(&exe, none).unwrap(), dir.path().join(&name));

    // A directory with that name is not a program.
    let other = tempfile::tempdir().unwrap();
    std::fs::create_dir(other.path().join(&name)).unwrap();
    let exe = other.path().join("reformed-desktop");
    assert!(locate(&exe, none).is_err());
    let fallback = dir.path().join(&name);
    assert_eq!(
        locate(&exe, std::slice::from_ref(&fallback)).unwrap(),
        fallback
    );
}

#[test]
fn discovery_looks_beside_the_running_program() {
    // No `hermes` stands beside a test binary, so this is the plain refusal (or, where the
    // package path exists, a real file).
    match Config::discover(Path::new("/home")) {
        Ok(config) => assert!(config.engine.is_file()),
        Err(message) => assert!(message.contains("hermes"), "{message}"),
    }
}

// ---- the child's environment ----

#[test]
fn only_named_variables_reach_the_child_and_the_home_is_set() {
    let vars = [
        ("PATH", "/bin"),
        ("Path", "C:/bin"),
        ("LC_ALL", "C"),
        ("XDG_RUNTIME_DIR", "/run/user/1"),
        ("HTTPS_PROXY", "http://proxy"),
        ("https_proxy", "http://proxy"),
        ("OPENAI_API_KEY", "secret"),
        ("AWS_SECRET_ACCESS_KEY", "secret"),
        ("HERMES_DASHBOARD_SESSION_TOKEN", "secret"),
        ("HERMES_ULTRA_BIN", "/tmp/other"),
        ("HERMES_HOME", "/elsewhere"),
        ("RUST_LOG", "trace"),
    ]
    .map(|(n, v)| (OsString::from(n), OsString::from(v)));
    let env = child_env(vars, Path::new("/served/home"));
    let names: HashSet<String> = env
        .iter()
        .map(|(n, _)| n.to_string_lossy().into_owned())
        .collect();
    let want: HashSet<String> = [
        "PATH",
        "Path",
        "LC_ALL",
        "XDG_RUNTIME_DIR",
        "HTTPS_PROXY",
        "https_proxy",
        "HERMES_HOME",
    ]
    .map(String::from)
    .into();
    assert_eq!(names, want);
    let home = env.iter().find(|(n, _)| n == "HERMES_HOME").unwrap();
    assert_eq!(home.1, OsString::from("/served/home"));
}

// ---- reading the engine's words ----

#[test]
fn the_ready_line_names_a_usable_port() {
    assert_eq!(parse_ready("HERMES_BACKEND_READY port=4321"), Some(4321));
    assert_eq!(parse_ready("HERMES_BACKEND_READY port=65535"), Some(65535));
    for bad in [
        "",
        "HERMES_DASHBOARD_READY port=4321",
        "HERMES_BACKEND_READY port=0",
        "HERMES_BACKEND_READY port=65536",
        "HERMES_BACKEND_READY port=-1",
        "HERMES_BACKEND_READY port=",
        "HERMES_BACKEND_READY port=12 x",
        " HERMES_BACKEND_READY port=12",
        "port=12",
    ] {
        assert_eq!(parse_ready(bad), None, "{bad:?}");
    }
}

#[test]
fn the_engine_must_report_the_apps_version() {
    assert_eq!(
        judge_version("hermes-agent-ultra 0.22.0\n", "0.22.0"),
        Ok(())
    );
    assert_eq!(
        judge_version("Reformed Agent 0.22.0\r\nmore", "0.22.0"),
        Ok(())
    );
    let older = judge_version("hermes-agent-ultra 0.21.9", "0.22.0").unwrap_err();
    assert!(
        older.contains("0.21.9") && older.contains("0.22.0"),
        "{older}"
    );
    assert!(older.contains("Update the engine"), "{older}");
    let newer = judge_version("hermes-agent-ultra 0.23.0", "0.22.0").unwrap_err();
    assert!(newer.contains("Update Reformed Agent Desktop"), "{newer}");
    let other = judge_version("hermes-agent-ultra 0.22.0-rc1", "0.22.0").unwrap_err();
    assert!(other.contains("0.22.0-rc1"), "{other}");
    for unreadable in ["", "\n", "no number here", "x 1.2"] {
        let message = judge_version(unreadable, "0.22.0").unwrap_err();
        assert!(message.contains("version"), "{unreadable:?}: {message}");
    }
}

// ---- backoff ----

#[test]
fn quick_failures_back_off_to_a_cap_then_stop_and_a_long_run_resets() {
    let mut policy = Policy::default();
    let quick = Duration::from_secs(2);
    let delays: Vec<u64> = (0..6)
        .map(|_| match policy.after_exit(quick) {
            Decision::Retry(delay) => delay.as_secs(),
            Decision::GiveUp { .. } => panic!("stopped early"),
        })
        .collect();
    assert_eq!(delays, [1, 2, 4, 8, 16, 30]);
    assert_eq!(policy.after_exit(quick), Decision::GiveUp { failures: 7 });

    let mut policy = Policy::default();
    assert_eq!(
        policy.after_exit(quick),
        Decision::Retry(Duration::from_secs(1))
    );
    assert_eq!(
        policy.after_exit(quick),
        Decision::Retry(Duration::from_secs(2))
    );
    let stable = Duration::from_secs(30);
    assert_eq!(
        policy.after_exit(stable),
        Decision::Retry(Duration::from_secs(1))
    );
    assert_eq!(
        policy.after_exit(stable - Duration::from_millis(1)),
        Decision::Retry(Duration::from_secs(2))
    );
}

#[test]
fn repeated_quick_exits_restart_with_backoff_then_stop_with_a_plain_message() {
    let clock = Arc::new(Instant0::default());
    let rig = rig_with(&["exit-at-once"], Some(clock.clone()), |_| {});
    let last = rig.until("stopped", |s| matches!(s, EngineState::Stopped { .. }));
    let message = last.message();
    assert!(message.contains("7 times"), "{message}");
    assert!(message.contains("not being restarted"), "{message}");
    assert_eq!(
        *clock.waits.lock().unwrap(),
        [1, 2, 4, 8, 16, 30].map(Duration::from_secs)
    );
}

#[test]
fn each_start_uses_a_new_token() {
    let clock = Arc::new(Instant0::default());
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    let file = tokens.to_str().unwrap().to_owned();
    let rig = rig_with(&["tokens", &file], Some(clock), |_| {});
    let mut seen = Vec::new();
    while seen.len() < 3 {
        seen.push(rig.running().token.expose().to_owned());
    }
    drop(rig);
    let written: Vec<String> = std::fs::read_to_string(&tokens)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert!(written.len() >= 3);
    assert_eq!(written[..3], seen[..]);
    assert_eq!(
        seen.iter().collect::<HashSet<_>>().len(),
        3,
        "tokens repeated"
    );
}

#[test]
fn the_state_shows_starting_running_then_restarting_in_so_many_seconds() {
    let clock = Arc::new(Instant0::default());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("t");
    let rig = rig_with(&["tokens", file.to_str().unwrap()], Some(clock), |_| {});
    let first = rig.until("starting", |_| true);
    assert!(matches!(first, EngineState::Starting));
    assert_eq!(first.message(), "Starting the engine");
    let endpoint = rig.running();
    assert_eq!(endpoint.addr.ip().to_string(), "127.0.0.1");
    assert_eq!(endpoint.run, 1);
    let restarting = rig.until("restarting", |s| {
        matches!(s, EngineState::Restarting { .. })
    });
    assert_eq!(
        restarting.message(),
        "The engine stopped unexpectedly (exit code 1). Starting it again in 1 second."
    );
    assert!(!rig.supervisor.state().message().is_empty());
}

// ---- starting the child ----

#[test]
fn the_token_arrives_on_standard_input_and_nowhere_else() {
    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report");
    let rig = rig(&["report", report.to_str().unwrap()]);
    let endpoint = rig.running();
    let token = endpoint.token.expose().to_owned();
    wait_for("the report", || report.exists());
    let text = std::fs::read_to_string(&report).unwrap();
    let (argv, rest) = text.split_once("\nENV\n").unwrap();
    let (env, received) = rest.split_once("\nTOKEN\n").unwrap();
    assert_eq!(received.trim_end(), token, "the first stdin line");
    assert!(!argv.contains(&token), "argv: {argv}");
    assert!(!env.contains(&token), "environment");
    assert!(
        argv.ends_with("desktop-gateway\n--private")
            || argv.ends_with("desktop-gateway\r\n--private"),
        "{argv}"
    );
    // The environment holds only what the supervisor passes.
    let allowed = child_env(std::env::vars_os(), rig._home.path());
    let allowed: HashSet<String> = allowed
        .iter()
        .map(|(n, _)| n.to_string_lossy().to_uppercase())
        .chain(["LLVM_PROFILE_FILE".to_owned()])
        .collect();
    for line in env.lines() {
        let name = line.split('=').next().unwrap().to_uppercase();
        // Windows keeps a few pseudo-variables such as `=C:` for drive folders, and an
        // instrumented stand-in sets one of its own.
        assert!(
            name.is_empty() || name.starts_with("__LLVM_PROFILE") || allowed.contains(&name),
            "unexpected variable {line}"
        );
    }
    assert!(env.contains(&format!("HERMES_HOME={}", rig._home.path().display())));
    for line in rig.logged() {
        assert!(!line.contains(&token), "log line {line}");
    }
    assert!(!format!("{:?}", rig.supervisor.state()).contains(&token));
}

#[test]
fn lines_after_the_ready_line_in_the_same_read_are_kept() {
    let rig = rig(&["burst"]);
    rig.running();
    wait_for("both later lines", || {
        let log = rig.logged();
        log.iter().any(|l| l.contains("after one")) && log.iter().any(|l| l.contains("after two"))
    });
}

#[test]
fn rubbish_and_silence_before_ready_end_the_start_at_the_deadline() {
    let clock = Arc::new(Instant0::default());
    let rig = rig_with(&["rubbish"], Some(clock), |c| {
        c.ready_deadline = Duration::from_millis(400);
    });
    let state = rig.until("restarting", |s| {
        matches!(s, EngineState::Restarting { .. })
    });
    assert!(
        state
            .message()
            .contains("did not report its address within"),
        "{}",
        state.message()
    );
    assert!(rig.logged().iter().any(|l| l.contains("not a ready line")));

    let rig = rig_with(&["silent"], None, |c| {
        c.ready_deadline = Duration::from_millis(300)
    });
    let state = rig.until("restarting", |s| {
        matches!(s, EngineState::Restarting { .. })
    });
    assert!(
        state.message().contains("did not report"),
        "{}",
        state.message()
    );
}

#[test]
fn an_exit_before_ready_is_reported_with_its_status() {
    let clock = Arc::new(Instant0::default());
    let rig = rig_with(&["exit"], Some(clock), |_| {});
    let state = rig.until("restarting", |s| {
        matches!(s, EngineState::Restarting { .. })
    });
    assert_eq!(
        state.message(),
        "The engine stopped before it was ready (exit code 3). Starting it again in 1 second."
    );
}

#[test]
fn a_noisy_error_stream_is_bounded_and_has_nothing_token_shaped() {
    let rig = rig(&["noisy"]);
    let token = rig.running().token.expose().to_owned();
    wait_for("the cap notice", || {
        rig.logged()
            .iter()
            .any(|l| l.contains("further engine output is not logged"))
    });
    let log = rig.logged();
    let bytes: usize = log.iter().map(String::len).sum();
    assert!(bytes < 100_000, "{bytes} bytes logged");
    assert!(
        log.iter().all(|l| l.len() <= 2100),
        "a line was not bounded"
    );
    assert!(log.iter().all(|l| !l.contains(&token)));
    assert!(
        log.iter().any(|l| l.contains("token is [removed] here")),
        "{:?}",
        &log[..3]
    );
    assert!(log.iter().any(|l| l.contains("key [removed] end")));
}

// ---- the version match ----

#[test]
fn an_engine_of_another_version_is_refused_without_starting_it() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("started");
    let rig = rig(&["wrong-version", "9.9.9", marker.to_str().unwrap()]);
    let stopped = rig.until("stopped", |s| matches!(s, EngineState::Stopped { .. }));
    assert!(stopped.message().contains("9.9.9"), "{}", stopped.message());
    assert!(
        stopped.message().contains("Update Reformed Agent Desktop"),
        "{}",
        stopped.message()
    );
    assert!(!marker.exists());
    // No restart follows a refusal.
    assert!(matches!(
        rig.states.recv_timeout(Duration::from_millis(300)),
        Err(RecvTimeoutError::Timeout)
    ));
}

#[test]
fn a_version_that_cannot_be_read_or_never_comes_is_refused() {
    let rig = rig(&["bad-version"]);
    let stopped = rig.until("stopped", |s| matches!(s, EngineState::Stopped { .. }));
    assert!(
        stopped.message().contains("version"),
        "{}",
        stopped.message()
    );
    let rig = rig_with(&["hang"], None, |c| {
        c.probe_deadline = Duration::from_millis(300)
    });
    let stopped = rig.until("stopped", |s| matches!(s, EngineState::Stopped { .. }));
    assert!(
        stopped.message().contains("did not answer"),
        "{}",
        stopped.message()
    );
}

#[test]
fn a_missing_engine_is_a_plain_final_state() {
    let rig = rig_with(&["ready"], None, |c| c.engine = c.home.join("missing"));
    let stopped = rig.until("stopped", |s| matches!(s, EngineState::Stopped { .. }));
    assert!(
        stopped.message().contains("could not be started"),
        "{}",
        stopped.message()
    );
}

// ---- the connection ----

#[test]
fn a_loss_reported_before_the_engine_is_running_is_ignored() {
    let rig = rig(&["ready"]);
    rig.supervisor.connection_lost(1);
    let endpoint = rig.running();
    assert_eq!(endpoint.run, 1);
    assert!(matches!(
        rig.states.recv_timeout(Duration::from_millis(300)),
        Err(RecvTimeoutError::Timeout)
    ));
}

#[test]
fn a_lost_connection_restarts_the_engine_and_an_old_run_is_ignored() {
    let clock = Arc::new(Instant0::default());
    let rig = rig_with(&["ready"], Some(clock), |_| {});
    let first = rig.running();
    rig.supervisor.connection_lost(first.run + 100);
    assert!(matches!(
        rig.states.recv_timeout(Duration::from_millis(300)),
        Err(RecvTimeoutError::Timeout)
    ));
    rig.supervisor.connection_lost(first.run);
    let state = rig.until("restarting", |s| {
        matches!(s, EngineState::Restarting { .. })
    });
    assert!(
        state
            .message()
            .contains("connection to the engine was lost"),
        "{}",
        state.message()
    );
    let second = rig.running();
    assert_eq!(second.run, first.run + 1);
    assert_ne!(second.token.expose(), first.token.expose());
}

// ---- the child ends with the app ----

#[test]
fn the_system_clock_waits_for_a_stop_and_ignores_other_events() {
    let clock = SystemClock(Instant::now());
    let (tx, rx) = channel();
    tx.send(Event::Lost(1)).unwrap();
    tx.send(Event::Closed(2)).unwrap();
    assert!(clock.wait(&rx, Duration::from_millis(30)).is_none());
    let before = clock.now();
    tx.send(Event::Stop).unwrap();
    assert!(matches!(
        clock.wait(&rx, Duration::from_secs(5)),
        Some(Event::Stop)
    ));
    assert!(clock.now() >= before);
}

#[test]
fn closing_the_app_whilst_the_engine_starts_stops_and_reaps_it() {
    let rig = rig_with(&["silent"], None, |c| {
        c.grace = Duration::from_millis(100);
        c.ready_deadline = Duration::from_secs(60);
    });
    rig.until("starting", |_| true);
    std::thread::sleep(Duration::from_millis(300));
    let closing = Instant::now();
    drop(rig);
    assert!(closing.elapsed() < Duration::from_secs(5));
}

#[test]
fn dropping_the_supervisor_ends_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let beat = dir.path().join("beat");
    let rig = rig(&["beat", beat.to_str().unwrap()]);
    rig.running();
    wait_for("beats", || file_len(&beat) > 3);
    drop(rig);
    stops_growing(&beat);
}

#[test]
fn closing_the_pipe_alone_stops_the_engine_even_with_another_child_running() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("eof");
    let rig = rig(&["ready", marker.to_str().unwrap()]);
    rig.running();
    // A second child of this process, started after the engine, must not hold the pipe open.
    let mut other = Command::new(fixture())
        .arg("hang")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    drop(rig);
    let seen = marker.exists();
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(
        seen,
        "the engine did not see the pipe close: it was killed instead"
    );
}

#[test]
fn the_child_ends_when_the_app_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let beat = dir.path().join("beat");
    let mut parent = Command::new(fixture())
        .args([
            "parent",
            fixture().to_str().unwrap(),
            beat.to_str().unwrap(),
        ])
        .arg(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut up = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(parent.stdout.take().unwrap()),
        &mut up,
    )
    .unwrap();
    assert_eq!(up.trim(), "up");
    wait_for("beats", || file_len(&beat) > 3);
    parent.kill().unwrap();
    parent.wait().unwrap();
    stops_growing(&beat);
}
