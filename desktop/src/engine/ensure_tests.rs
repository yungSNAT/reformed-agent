// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! OS-native fixtures only. Never discover or run a real engine.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::Instant;

use super::*;
use crate::engine::launch_tests::CHILD_WAIT;
use crate::engine::launch_tests::fake_engine_config;
use crate::engine::launch_tests::wait_for_file;

const HOLDER: &str = "engine::ensure::tests::stdout_holder";

// The probe exits successfully, leaving a second process holding its stdout.
#[test]
fn stdout_holder() {
    use std::io::Write;
    match std::env::var("FAKE_HOLDER").as_deref() {
        Ok("parent") => {
            let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
                .args(["--exact", HOLDER, "--nocapture"])
                .env("FAKE_HOLDER", "writer")
                .spawn()
                .expect("spawn holder");
            drop(child);
        }
        Ok("writer") => {
            wait_for_file(std::path::Path::new("release"));
            let open = std::io::stdout().write_all(b"late\n").is_ok();
            std::fs::write(if open { "open" } else { "closed" }, []).expect("record pipe state");
            std::fs::write("done", []).expect("signal completion");
        }
        Ok("stall") => {
            std::fs::write("waiting", []).expect("signal waiting");
            std::thread::sleep(Duration::from_secs(6));
        }
        Ok("large") => println!("{}", "x".repeat(4096)),
        _ => {}
    }
}

fn holder(home: &std::path::Path, mode: &str) -> Config {
    let mut config = Config::new(std::env::current_exe().expect("test binary"), home.into());
    config.prefix_args = ["--exact", HOLDER, "--nocapture", "--"]
        .map(Into::into)
        .into();
    config.extra_env.push(("FAKE_HOLDER".into(), mode.into()));
    config.probe_deadline = CHILD_WAIT;
    config
}

#[test]
fn inherited_stdout_is_closed_when_ensure_returns() {
    let (_send, inbox) = channel();
    let home = tempfile::tempdir().expect("profile");
    let config = holder(home.path(), "parent");
    let start = Instant::now();
    assert!(matches!(
        run(&config, &inbox, CHILD_WAIT),
        Err(Failure::Fallback(TIMEOUT))
    ));
    assert!(start.elapsed() < CHILD_WAIT, "waited for the open output");
    check_closed(home.path());
}

#[test]
fn inherited_stdout_is_closed_when_version_returns() {
    let (_send, inbox) = channel();
    let home = tempfile::tempdir().expect("profile");
    let config = holder(home.path(), "parent");
    let start = Instant::now();
    assert!(matches!(
        launch::probe_version(&config, &inbox),
        Ok(Probe::NoAnswer(_))
    ));
    assert!(start.elapsed() < CHILD_WAIT, "waited for the open output");
    check_closed(home.path());
}

fn check_closed(home: &std::path::Path) {
    std::fs::write(home.join("release"), []).expect("release");
    wait_for_file(&home.join("done"));
    assert!(home.join("closed").exists(), "reader leaked");
}

#[test]
fn oversized_version_output_is_refused() {
    let (_send, inbox) = channel();
    let home = tempfile::tempdir().expect("profile");
    let config = holder(home.path(), "large");
    assert!(matches!(
        launch::probe_version(&config, &inbox),
        Ok(Probe::Refused(_))
    ));
}

#[test]
fn shutdown_interrupts_private_and_background_version_checks() {
    let home = tempfile::tempdir().expect("profile");
    let config = holder(home.path(), "stall");
    let (send, inbox) = channel();
    send.send(Event::Stop).expect("stop");
    assert!(matches!(ensure(&config, &inbox), Err(Failure::Stop)));
    assert!(!home.path().join("waiting").exists());
    let mut supervisor = crate::engine::Supervisor::start(config, Arc::new(|_| {}));
    wait_for_file(&home.path().join("waiting"));
    let start = Instant::now();
    supervisor.stop();
    assert!(start.elapsed() < Duration::from_secs(2));
}

fn fixture(home: &std::path::Path, mode: &str) -> Config {
    fake_engine_config(
        home,
        mode,
        1234,
        env!("CARGO_PKG_VERSION"),
        &[],
        Arc::new(Mutex::new(Vec::new())),
    )
}

#[test]
fn only_complete_ready_verdict_and_zero_exit_succeed() {
    let (_send, inbox) = channel();
    let home = tempfile::tempdir().expect("profile");
    assert!(ensure(&fixture(home.path(), "ready"), &inbox).is_ok());
    assert_eq!(
        std::fs::read_to_string(home.path().join("ensure.calls"))
            .expect("args")
            .trim(),
        "gateway ensure --json --timeout 30"
    );
    for mode in ["refused", "empty"] {
        let result = ensure(&fixture(home.path(), mode), &inbox);
        assert!(
            matches!(result, Err(Failure::Fallback(REFUSED))),
            "{mode} {result:?}"
        );
    }
    assert!(matches!(
        ensure(&fixture(home.path(), "starting"), &inbox),
        Err(Failure::Starting)
    ));
    assert!(!reports(br#"{"state":"starting"}"#, "ready"));
    assert!(!reports(br#"{"state":"ready"} garbage"#, "ready"));
    for (length, accepted) in [(16384, true), (16385, false)] {
        let padded = format!("{:<length$}", r#"{"state":"ready"}"#);
        assert_eq!(
            reports(padded.as_bytes(), "ready"),
            accepted,
            "{length} bytes"
        );
    }
}

#[test]
fn refuses_missing_or_mismatched_engine_and_reaps_on_deadline() {
    let (send, inbox) = channel();
    let home = tempfile::tempdir().expect("profile");
    let mut config = fixture(home.path(), "silent");
    assert!(matches!(
        run(&config, &inbox, Duration::ZERO),
        Err(Failure::Fallback(TIMEOUT))
    ));
    config.expected_version = "999.0.0".into();
    assert!(matches!(ensure(&config, &inbox), Err(Failure::Fallback(_))));
    config.engine = home.path().join("missing");
    assert!(matches!(
        run(&config, &inbox, Duration::from_secs(1)),
        Err(Failure::Fallback(_))
    ));
    send.send(Event::Stop).expect("stop");
    assert!(matches!(
        run(&config, &inbox, Duration::ZERO),
        Err(Failure::Stop)
    ));
}

#[test]
fn shutting_down_the_supervisor_never_starts_the_fallback() {
    let home = tempfile::tempdir().expect("profile");
    let config = fixture(home.path(), "silent");
    let (send, observed) = channel();
    let resolve = send.clone();
    let state = send.clone();
    let mut supervisor = crate::engine::Supervisor::background(
        config,
        Arc::new(move || {
            let _ = resolve.send("resolve");
            Err("stopped".to_owned())
        }),
        Arc::new(crate::engine::launch_tests::FastClock::default()),
        Arc::new(move |_| {
            let _ = state.send("started");
        }),
        Box::new(move |_| {
            let _ = send.send("fallback");
        }),
    );
    wait_for_ensure(home.path());
    supervisor.stop();
    assert!(observed.try_recv().is_err());
}

fn wait_for_ensure(home: &std::path::Path) {
    let start = Instant::now();
    while !home.join("ensure.calls").exists() {
        assert!(start.elapsed() < CHILD_WAIT);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn shutdown_interrupts_a_running_command() {
    let home = tempfile::tempdir().expect("profile");
    let config = fixture(home.path(), "silent");
    let (send, inbox) = channel();
    let worker = std::thread::spawn(move || run(&config, &inbox, CHILD_WAIT));
    wait_for_ensure(home.path());
    send.send(Event::Stop).expect("stop");
    assert!(matches!(worker.join().expect("join"), Err(Failure::Stop)));
}
