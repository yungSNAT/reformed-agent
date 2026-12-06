//! The `worker` subcommand as a process, stopped by SIGTERM or SIGINT: it
//! kills the running child's whole process group (a grandchild that ignores
//! SIGTERM included), puts a sync it cut short back to `pending` uncounted,
//! keeps the status of a sync that finished, and exits with 128 plus the
//! signal's number within a few seconds.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::Connection;

const BIN: &str = env!("CARGO_BIN_EXE_hermes-upstream-sync");

/// A fake `bash`. Ignoring SIGTERM and SIGINT, it logs each run, then for
/// a sync in `conflict` mode names a conflict report and exits 1;
/// otherwise it starts a grandchild (which inherits the ignored signals),
/// records its pid and waits for it.
const BASH: &str = r#"#!/bin/sh
d=${0%/*}
trap '' TERM INT
if [ "$1" = -lc ]; then echo hook >> "$d/runs"; else echo sync >> "$d/runs"; fi
if [ "$1" != -lc ] && [ "$(cat "$d/mode")" = conflict ]; then
  r=; p=; for a; do [ "$p" = --report-dir ] && r=$a; p=$a; done
  printf 'status: conflict\n' > "$r/upstream-sync-1.txt"
  echo "[sync-upstream] Report: $r/upstream-sync-1.txt"
  exit 1
fi
sleep 60 &
echo $! > "$d/grandchild.pid"
wait
"#;

/// The script's queue table, with one pending delivery.
fn queue(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE queue_events (
           id INTEGER PRIMARY KEY AUTOINCREMENT, delivery_id TEXT NOT NULL UNIQUE,
           event_name TEXT NOT NULL, repository TEXT NOT NULL, ref TEXT NOT NULL,
           before_sha TEXT NOT NULL, after_sha TEXT NOT NULL, compare_url TEXT NOT NULL,
           pushed_at TEXT NOT NULL, payload_json TEXT NOT NULL,
           status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0,
           last_error TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
         INSERT INTO queue_events (delivery_id, event_name, repository, ref, before_sha,
           after_sha, compare_url, pushed_at, payload_json, created_at, updated_at)
         VALUES ('d-1', 'push', 'NousResearch/hermes-agent', 'refs/heads/main', '', '', '',
           '', '{}', 'now', 'now');",
    )
    .unwrap();
}

fn alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

type Stopped = (Option<i32>, (String, i64, String), String);

/// [`stopped_in`] a new folder.
fn stopped(mode: &str, signal: &str, ready: &str) -> Stopped {
    stopped_in(tempfile::tempdir().unwrap().path(), mode, signal, ready)
}

/// Starts the worker in `dir` in `mode` (queuing one delivery the first
/// time), waits for `ready`, sends `signal` and gives the exit code, the
/// row and the runs logged. After `KILL` the test ends the grandchild.
fn stopped_in(dir: &Path, mode: &str, signal: &str, ready: &str) -> Stopped {
    let bin = dir.join("bin");
    let root = dir.join("repo");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(bin.join("bash"), BASH).unwrap();
    fs::set_permissions(bin.join("bash"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(bin.join("mode"), mode).unwrap();
    let _ = fs::remove_file(bin.join("grandchild.pid"));
    let db = dir.join("q.db");
    if !db.exists() {
        queue(&db);
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut worker = Command::new(BIN)
        .arg("worker")
        .arg("--repo-root")
        .arg(&root)
        .arg("--sqlite-path")
        .arg(&db)
        .args([
            "--max-attempts",
            "1",
            "--assist-cmd",
            "hold",
            "--disable-summary-publish",
        ])
        .args([
            "--disable-upkeep-commit-queue",
            "--disable-parity-drift-check",
        ])
        .arg("--disable-global-parity-check")
        .env("PATH", path)
        .env_remove("UPSTREAM_SYNC_BACKEND")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let runs = || fs::read_to_string(bin.join("runs")).unwrap_or_default();
    while !(runs().contains(ready) && bin.join("grandchild.pid").exists()) {
        assert!(began.elapsed() < Duration::from_secs(60), "never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    let grandchild = fs::read_to_string(bin.join("grandchild.pid")).unwrap();
    let grandchild = grandchild.trim();
    assert!(alive(grandchild));
    Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(worker.id().to_string())
        .status()
        .unwrap();
    let signalled = Instant::now();
    let status = loop {
        if let Some(status) = worker.try_wait().unwrap() {
            break status;
        }
        if signalled.elapsed() > Duration::from_secs(10) {
            let _ = worker.kill();
            panic!("the worker did not stop");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    std::thread::sleep(Duration::from_millis(100));
    if signal == "KILL" {
        // Nothing the worker does survives SIGKILL: its children run on.
        assert!(alive(grandchild));
        Command::new("kill")
            .args(["-KILL", grandchild])
            .status()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
    }
    assert!(!alive(grandchild), "the grandchild outlived the worker");
    let row = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT status, attempts, last_error FROM queue_events",
            [],
            |r| {
                let error: Option<String> = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, error.unwrap_or_default()))
            },
        )
        .unwrap();
    (status.code(), row, runs())
}

/// (1, 2) A sync cut short: every process of its group is gone, the row is
/// `pending` with no attempt counted, and the worker exits 143 or 130.
#[test]
fn a_signal_stops_the_sync_and_its_group_and_leaves_the_row_pending() {
    for (signal, code) in [("TERM", 143), ("INT", 130)] {
        let (status, (row, attempts, error), runs) = stopped("hang", signal, "sync");
        assert_eq!(status, Some(code), "{signal}");
        assert_eq!(
            (row.as_str(), attempts),
            ("pending", 0),
            "{signal}: {error}"
        );
        assert!(
            error.starts_with("not counted: the worker stopped"),
            "{error}"
        );
        assert_eq!(runs, "sync\n");
    }
}

/// (2, 3) A sync that finished keeps its status when a signal stops the
/// hook after it, and is not run again.
#[test]
fn a_signal_after_a_finished_sync_keeps_its_status() {
    let (status, (row, attempts, error), runs) = stopped("conflict", "TERM", "hook");
    assert_eq!(status, Some(143));
    assert_eq!((row.as_str(), attempts), ("conflict", 1), "{error}");
    assert_eq!(runs, "sync\nhook\n");
}

/// The recovery `worker.rs` documents for a row left `processing`: put it
/// back to run again. The status guard makes it a no-op once the row has
/// any other status.
const RERUN: &str = "UPDATE queue_events SET status='pending', last_error='recovered by hand: rerun' WHERE id=1 AND status='processing'";

/// A worker killed with SIGKILL mid-sync leaves its row `processing`; the
/// documented recovery runs it once more, and repeating the recovery after
/// the row has ended changes nothing, so the row keeps one outcome.
#[test]
fn a_row_left_processing_by_a_kill_is_recovered_as_documented() {
    let dir = tempfile::tempdir().unwrap();
    let (status, (row, attempts, _), runs) = stopped_in(dir.path(), "hang", "KILL", "sync");
    assert_eq!(status, None);
    assert_eq!(
        (row.as_str(), attempts, runs.as_str()),
        ("processing", 1, "sync\n")
    );
    let db = dir.path().join("q.db");
    assert_eq!(
        Connection::open(&db).unwrap().execute(RERUN, []).unwrap(),
        1
    );
    let (_, (row, attempts, _), runs) = stopped_in(dir.path(), "conflict", "TERM", "hook");
    assert_eq!((row.as_str(), attempts), ("conflict", 2));
    assert_eq!(runs, "sync\nsync\nhook\n");
    assert_eq!(
        Connection::open(&db).unwrap().execute(RERUN, []).unwrap(),
        0
    );
    let ended: String = Connection::open(&db)
        .unwrap()
        .query_row("SELECT status FROM queue_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ended, "conflict");
}

/// A worker that fails without a signal exits 1 with the reason.
#[test]
fn a_worker_that_cannot_start_its_loop_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("not-a-folder");
    fs::write(&root, "").unwrap();
    let out = Command::new(BIN)
        .arg("worker")
        .arg("--repo-root")
        .arg(&root)
        .arg("--sqlite-path")
        .arg(dir.path().join("q.db"))
        .env_remove("UPSTREAM_SYNC_BACKEND")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("could not create"), "{stderr}");
}
