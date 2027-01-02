// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Contract for the synthetic session-scaling benchmark: library report and CLI.

#![cfg(feature = "agent-loop")]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use hermes_eval::{
    format_table, parse_session_counts, run_session_bench, LatencySummary, SessionBenchConfig,
    SessionBenchReport,
};
use tokio::sync::{Mutex, MutexGuard};

static SERIAL: Mutex<()> = Mutex::const_new(());

async fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().await
}

fn serial_blocking() -> MutexGuard<'static, ()> {
    SERIAL.blocking_lock()
}

fn config(counts: &str, trials: usize, messages_per_session: usize) -> SessionBenchConfig {
    SessionBenchConfig {
        session_counts: parse_session_counts(counts).unwrap(),
        trials,
        messages_per_session,
    }
}

fn assert_ordered(summary: &LatencySummary) {
    assert!(summary.min_us <= summary.p50_us, "{summary:?}");
    assert!(summary.p50_us <= summary.p95_us, "{summary:?}");
    assert!(summary.p95_us <= summary.max_us, "{summary:?}");
}

fn assert_samples_and_ordering(summaries: [&LatencySummary; 5], trials: usize) {
    for summary in summaries {
        assert_eq!(summary.samples, trials);
        assert_ordered(summary);
    }
}

const TEMP_KEYS: [&str; 3] = ["TMPDIR", "TEMP", "TMP"];

/// Points this process at a private temp directory and restores the old values on drop.
struct TempDirEnv {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl TempDirEnv {
    fn point_to(dir: &Path) -> Self {
        let saved = TEMP_KEYS
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        for key in TEMP_KEYS {
            std::env::set_var(key, dir);
        }
        Self { saved }
    }
}

impl Drop for TempDirEnv {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn bench_entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("hermes-session-bench-"))
        .collect()
}

fn bench_command(home: &Path, scratch: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_hermes-session-bench"));
    cmd.env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("HERMES_HOME", home)
        .env("TMPDIR", scratch)
        .env("TEMP", scratch)
        .env("TMP", scratch)
        .current_dir(home);
    if let Some(value) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", value);
    }
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        let profile = PathBuf::from(profile);
        let profile = if profile.starts_with("%t") {
            profile
        } else {
            std::path::absolute(profile).unwrap()
        };
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    cmd
}

fn stdout_of(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::str::from_utf8(&output.stdout).unwrap().to_string()
}

#[tokio::test]
async fn run_session_bench_measures_small_scales_and_removes_temp_dirs() {
    let _guard = serial().await;
    let private = tempfile::tempdir().unwrap();
    let _env = TempDirEnv::point_to(private.path());
    let report = run_session_bench(&config("1, 10", 2, 6)).await.unwrap();
    let leaked = bench_entries(private.path());
    assert!(
        leaked.is_empty(),
        "temp directories left behind: {leaked:?}"
    );

    let counts: Vec<usize> = report.results.iter().map(|r| r.session_count).collect();
    assert_eq!(counts, vec![1, 10]);
    for (result, expected_listed) in report.results.iter().zip([1usize, 10]) {
        assert_eq!(result.messages_per_session, 6);
        assert_eq!(result.trials, 2);
        assert_eq!(result.observed_list_count, expected_listed);
        assert!(result.observed_search_hits >= 1);
        assert_eq!(result.observed_transcript_messages, 6);
        assert_samples_and_ordering(
            [
                &result.list_first_page,
                &result.list_deep_page,
                &result.search_keyword,
                &result.search_recent,
                &result.transcript_load,
            ],
            2,
        );
    }

    let table = format_table(&report);
    let lines: Vec<&str> = table.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("sessions messages trials seed_ms "));
    assert!(lines[1].starts_with("1 6 2 "), "{}", lines[1]);
    assert!(lines[1].ends_with(" 1 1 6"), "{}", lines[1]);
    assert!(lines[2].starts_with("10 6 2 "), "{}", lines[2]);
    assert!(lines[2].ends_with(" 10 1 6"), "{}", lines[2]);

    let json = serde_json::to_string(&report).unwrap();
    let round_trip: SessionBenchReport = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip, report);
}

#[tokio::test]
async fn run_session_bench_rejects_invalid_config() {
    let empty = SessionBenchConfig {
        session_counts: vec![],
        trials: 1,
        messages_per_session: 1,
    };
    let cases = [
        (empty, "session_counts must not be empty"),
        (config("1", 0, 1), "trials must be at least 1"),
        (config("1", 1, 0), "messages_per_session must be at least 1"),
    ];
    for (bad, expected) in cases {
        let error = run_session_bench(&bad).await.unwrap_err().to_string();
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn cli_writes_json_to_stdout_and_output_file() {
    let _guard = serial_blocking();
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let output_path = home.path().join("out.json");
    let run = bench_command(home.path(), scratch.path())
        .args([
            "--sessions",
            "1,5",
            "--trials",
            "2",
            "--messages-per-session",
            "4",
            "--json",
        ])
        .arg("--output")
        .arg(&output_path)
        .output()
        .unwrap();
    let stdout = stdout_of(&run);
    assert_eq!(bench_entries(scratch.path()), Vec::<String>::new());
    let stored = std::fs::read_to_string(&output_path).unwrap();
    assert_eq!(stdout, stored);
    assert!(stored.ends_with('\n'));
    assert!(
        stdout.ends_with('\n') && !stdout.ends_with("\n\n"),
        "{stdout}"
    );
    let report: SessionBenchReport = serde_json::from_str(&stdout).unwrap();
    let counts: Vec<usize> = report.results.iter().map(|r| r.session_count).collect();
    assert_eq!(counts, vec![1, 5]);
    for (result, expected_listed) in report.results.iter().zip([1usize, 5]) {
        assert_eq!(result.trials, 2);
        assert_eq!(result.messages_per_session, 4);
        assert_eq!(result.observed_list_count, expected_listed);
        assert_eq!(result.observed_search_hits, 1);
        assert_eq!(result.observed_transcript_messages, 4);
        assert_samples_and_ordering(
            [
                &result.list_first_page,
                &result.list_deep_page,
                &result.search_keyword,
                &result.search_recent,
                &result.transcript_load,
            ],
            2,
        );
    }
}

#[test]
fn cli_prints_a_table_without_json() {
    let _guard = serial_blocking();
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let run = bench_command(home.path(), scratch.path())
        .args([
            "--sessions",
            "1",
            "--trials",
            "1",
            "--messages-per-session",
            "3",
        ])
        .output()
        .unwrap();
    let stdout = stdout_of(&run);
    assert_eq!(bench_entries(scratch.path()), Vec::<String>::new());
    assert!(
        stdout.ends_with('\n') && !stdout.ends_with("\n\n"),
        "{stdout}"
    );
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("sessions messages trials seed_ms "));
    assert!(lines[1].starts_with("1 3 1 "), "{}", lines[1]);
    assert!(lines[1].ends_with(" 1 1 3"), "{}", lines[1]);
    assert!(!stdout.contains('{'), "{stdout}");
}

#[test]
fn cli_strips_summary_credentials_and_stays_model_free() {
    let _guard = serial_blocking();
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    // Without stripping in main, run_session_bench refuses with a model-free error and exits 1.
    let run = bench_command(home.path(), scratch.path())
        .env("OPENAI_API_KEY", "sk-synthetic-ignored")
        .env("HERMES_OPENAI_API_KEY", "sk-synthetic-ignored")
        .env(
            "HERMES_SESSION_SEARCH_SUMMARY_API_KEY",
            "sk-synthetic-ignored",
        )
        .env("OPENROUTER_API_KEY", "sk-synthetic-ignored")
        .args(["--sessions", "2", "--trials", "2", "--json"])
        .output()
        .unwrap();
    let stdout = stdout_of(&run);
    assert_eq!(bench_entries(scratch.path()), Vec::<String>::new());
    let report: SessionBenchReport = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].session_count, 2);
    assert_eq!(report.results[0].observed_list_count, 2);
    assert_eq!(report.results[0].observed_search_hits, 1);
    assert_eq!(report.results[0].observed_transcript_messages, 6);
}

#[test]
fn cli_rejects_invalid_inputs_with_nonzero_exit() {
    let _guard = serial_blocking();
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let cases: [(&[&str], &str); 6] = [
        (&["--sessions", "0"], "session counts must be at least 1"),
        (&["--sessions", ""], "session counts must not be empty"),
        (&["--sessions", "1,,2"], "session counts must not be empty"),
        (&["--sessions", "1,abc"], "invalid session count `abc`"),
        (&["--trials", "0"], "trials must be at least 1"),
        (
            &["--messages-per-session", "0"],
            "messages_per_session must be at least 1",
        ),
    ];
    for (args, expected) in cases {
        let run = bench_command(home.path(), scratch.path())
            .args(args)
            .output()
            .unwrap();
        assert_eq!(run.status.code(), Some(1), "{args:?}");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.contains("hermes-session-bench error"), "{stderr}");
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
        assert!(run.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn cli_reports_unwritable_output_path() {
    let _guard = serial_blocking();
    let home = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let output_path = home.path().join("missing-parent").join("out.json");
    let run = bench_command(home.path(), scratch.path())
        .args([
            "--sessions",
            "1",
            "--trials",
            "1",
            "--messages-per-session",
            "2",
        ])
        .arg("--output")
        .arg(&output_path)
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("hermes-session-bench error"), "{stderr}");
    assert!(run.stdout.is_empty());
    assert!(!output_path.exists());
    assert_eq!(bench_entries(scratch.path()), Vec::<String>::new());
}
