//! The `worker` subcommand as a process, stopped by SIGTERM or SIGINT: it
//! kills the running child's whole process group (a grandchild that ignores
//! SIGTERM included), puts a sync it cut short back to `pending` uncounted,
//! keeps the status of a sync that finished, and exits with 128 plus the
//! signal's number within a few seconds. Then `worker --recover` against a
//! worker killed with SIGKILL: it ends the sync left running, runs again
//! only a sync that wrote no report, and gives every row one outcome.
#![cfg(unix)]

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::Connection;

const BIN: &str = env!("CARGO_BIN_EXE_hermes-upstream-sync");

/// A fake `bash`. Ignoring SIGTERM and SIGINT, it logs each run. A hook
/// other than `hold` exits at once. A sync in `conflict` mode names a
/// conflict report and exits 1; in `report` mode it writes the start of a
/// report first, as the real sync does before it reaches GitHub. Otherwise
/// it starts a grandchild (which inherits the ignored signals), records
/// its pid and waits for it.
const BASH: &str = r#"#!/bin/sh
d=${0%/*}
trap '' TERM INT
if [ "$1" = -lc ]; then
  echo hook >> "$d/runs"
  [ "$2" = hold ] || exit 0
else
  echo sync >> "$d/runs"
  r=; p=; for a; do [ "$p" = --report-dir ] && r=$a; p=$a; done
  case "$(cat "$d/mode")" in
    conflict)
      printf 'status: conflict\n' > "$r/upstream-sync-1.txt"
      echo "[sync-upstream] Report: $r/upstream-sync-1.txt"
      exit 1;;
    report) printf 'timestamp_utc: now\n' > "$r/upstream-sync-2.txt";;
  esac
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

/// The `worker` command in `dir`, the fake `bash` first on `PATH`, one
/// attempt allowed and `hook` as the assist hook; the queue is made the
/// first time.
fn worker(dir: &Path, hook: &str) -> Command {
    let bin = dir.join("bin");
    let root = dir.join("repo");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&root).unwrap();
    fs::write(bin.join("bash"), BASH).unwrap();
    fs::set_permissions(bin.join("bash"), fs::Permissions::from_mode(0o700)).unwrap();
    let db = dir.join("q.db");
    if !db.exists() {
        queue(&db);
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut command = Command::new(BIN);
    command
        .arg("worker")
        .arg("--repo-root")
        .arg(&root)
        .arg("--sqlite-path")
        .arg(&db)
        .args(["--max-attempts", "1", "--assist-cmd", hook])
        .args(["--disable-summary-publish", "--disable-upkeep-commit-queue"])
        .args([
            "--disable-parity-drift-check",
            "--disable-global-parity-check",
        ])
        .env("PATH", path)
        .env_remove("UPSTREAM_SYNC_BACKEND");
    command
}

struct Running {
    worker: Child,
    grandchild: String,
}

/// Starts the worker in `dir` with the sync in `mode`, and waits until
/// `ready` has run and started its grandchild.
fn start(dir: &Path, mode: &str, ready: &str) -> Running {
    let bin = dir.join("bin");
    let mut command = worker(dir, "hold");
    fs::write(bin.join("mode"), mode).unwrap();
    let _ = fs::remove_file(bin.join("grandchild.pid"));
    let worker = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while !(runs(dir).ends_with(&format!("{ready}\n")) && bin.join("grandchild.pid").exists()) {
        assert!(began.elapsed() < Duration::from_secs(60), "never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(200));
    let grandchild = fs::read_to_string(bin.join("grandchild.pid")).unwrap();
    let grandchild = grandchild.trim().to_string();
    assert!(alive(&grandchild));
    Running { worker, grandchild }
}

/// Sends `signal` to the worker and gives its exit code and standard error
/// once it has exited.
fn signal(running: &mut Running, signal: &str) -> (Option<i32>, String) {
    let worker = &mut running.worker;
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
    let mut stderr = String::new();
    worker
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    (status.code(), stderr)
}

/// Runs `worker --recover` in `dir` and gives its exit code and standard
/// error.
fn recover(dir: &Path) -> (Option<i32>, String) {
    let out = worker(dir, "quick").arg("--recover").output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.code(), stderr)
}

fn row(db: &Path) -> (String, i64, String) {
    Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT status, attempts, last_error FROM queue_events",
            [],
            |r| {
                let error: Option<String> = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, error.unwrap_or_default()))
            },
        )
        .unwrap()
}

fn runs(dir: &Path) -> String {
    fs::read_to_string(dir.join("bin/runs")).unwrap_or_default()
}

/// (1, 2) A sync cut short: every process of its group is gone, the row is
/// `pending` with no attempt counted, and the worker exits 143 or 130.
#[test]
fn a_signal_stops_the_sync_and_its_group_and_leaves_the_row_pending() {
    for (name, code) in [("TERM", 143), ("INT", 130)] {
        let dir = tempfile::tempdir().unwrap();
        let mut running = start(dir.path(), "hang", "sync");
        let (status, stderr) = signal(&mut running, name);
        assert_eq!(status, Some(code), "{name}");
        assert!(
            !alive(&running.grandchild),
            "the grandchild outlived the worker"
        );
        let (row, attempts, error) = row(&dir.path().join("q.db"));
        assert_eq!((row.as_str(), attempts), ("pending", 0), "{name}: {error}");
        assert!(
            error.starts_with("not counted: the worker stopped"),
            "{error}"
        );
        assert!(stderr.contains("row 1 (delivery=d-1) is pending again, its attempt not counted"));
        assert_eq!(runs(dir.path()), "sync\n");
    }
}

/// (2, 3) A sync that finished keeps its status when a signal stops the
/// hook after it, and is not run again.
#[test]
fn a_signal_after_a_finished_sync_keeps_its_status() {
    let dir = tempfile::tempdir().unwrap();
    let mut running = start(dir.path(), "conflict", "hook");
    assert_eq!(signal(&mut running, "TERM").0, Some(143));
    let (row, attempts, error) = row(&dir.path().join("q.db"));
    assert_eq!((row.as_str(), attempts), ("conflict", 1), "{error}");
    assert_eq!(runs(dir.path()), "sync\nhook\n");
}

/// A stop after the sync wrote its report: the sync may have reached
/// GitHub, so the row is not released. It stays `processing` and the worker
/// exits 1 naming it; recovery then ends it `dead` and runs the hook once.
#[test]
fn a_stop_after_the_sync_wrote_its_report_leaves_the_row_to_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("q.db");
    let mut running = start(dir.path(), "report", "sync");
    let (status, stderr) = signal(&mut running, "TERM");
    assert_eq!(status, Some(1));
    assert!(
        stderr.contains("row 1 (delivery=d-1) is still processing: the worker stopped its sync"),
        "{stderr}"
    );
    assert!(!alive(&running.grandchild));
    assert_eq!(row(&db).0, "processing");
    assert_eq!(recover(dir.path()).0, Some(0));
    let (row, attempts, error) = row(&db);
    assert_eq!((row.as_str(), attempts), ("dead", 1));
    assert!(
        error.starts_with(
            "outcome unknown, not run again: its sync wrote the report upstream-sync-2.txt"
        ),
        "{error}"
    );
    assert_eq!(runs(dir.path()), "sync\nhook\n");
}

/// (a) A worker killed with SIGKILL leaves its sync running and its row
/// `processing`. Recovery ends the sync's whole group before anything
/// else; as the sync wrote no report, the row runs once more, and a second
/// recovery after the row ended changes nothing.
#[test]
fn recovery_ends_a_killed_worker_s_sync_and_runs_it_once_more() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("q.db");
    let mut running = start(dir.path(), "hang", "sync");
    assert_eq!(signal(&mut running, "KILL").0, None);
    assert!(alive(&running.grandchild), "the sync runs on after SIGKILL");
    assert_eq!(row(&db).0, "processing");
    let (code, stderr) = recover(dir.path());
    assert_eq!(code, Some(0), "{stderr}");
    assert!(
        !alive(&running.grandchild),
        "recovery left the sync running"
    );
    let (status, attempts, error) = row(&db);
    assert_eq!((status.as_str(), attempts), ("pending", 1));
    assert!(
        error.starts_with("recovered: its sync wrote no report"),
        "{error}"
    );
    let mut running = start(dir.path(), "conflict", "hook");
    assert_eq!(signal(&mut running, "TERM").0, Some(143));
    assert_eq!(recover(dir.path()).0, Some(0));
    let (status, attempts, _) = row(&db);
    assert_eq!((status.as_str(), attempts), ("conflict", 2));
    assert_eq!(runs(dir.path()), "sync\nsync\nhook\n");
}

/// (b) A worker killed after its sync wrote a report: recovery ends the
/// sync, then the row `dead` with its outcome unknown, runs the hook once
/// and never runs the sync again, however often it is repeated.
#[test]
fn recovery_ends_a_sync_that_wrote_its_report_as_dead_and_never_reruns_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("q.db");
    let mut running = start(dir.path(), "report", "sync");
    signal(&mut running, "KILL");
    assert_eq!(recover(dir.path()).0, Some(0));
    assert!(!alive(&running.grandchild));
    let (status, attempts, error) = row(&db);
    assert_eq!((status.as_str(), attempts), ("dead", 1));
    assert!(
        error.contains("may have opened an issue, pushed a branch or opened a PR"),
        "{error}"
    );
    assert_eq!(recover(dir.path()).0, Some(0));
    assert_eq!(row(&db).0, "dead");
    assert_eq!(runs(dir.path()), "sync\nhook\n");
}

/// Recovery is refused while a worker holds the queue, and touches neither
/// the row nor the running sync.
#[test]
fn recovery_is_refused_while_a_worker_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut running = start(dir.path(), "hang", "sync");
    let (code, stderr) = recover(dir.path());
    assert_eq!(code, Some(1));
    assert!(stderr.contains("the queue's lock is held"), "{stderr}");
    assert!(alive(&running.grandchild));
    assert_eq!(row(&dir.path().join("q.db")).0, "processing");
    assert_eq!(signal(&mut running, "TERM").0, Some(143));
    assert_eq!(row(&dir.path().join("q.db")).0, "pending");
}

/// (Major 2) An outcome write that fails at the stop is not reported as a
/// row pending again: the worker exits 1 naming the row, still
/// `processing`.
#[test]
fn a_failed_outcome_write_at_the_stop_exits_1_naming_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("q.db");
    let mut running = start(dir.path(), "hang", "sync");
    let moved = dir.path().join("q.moved");
    fs::rename(&db, &moved).unwrap();
    fs::create_dir(&db).unwrap();
    let (status, stderr) = signal(&mut running, "TERM");
    assert_eq!(status, Some(1));
    assert!(
        stderr.contains("row 1 (delivery=d-1) is still processing: its outcome was not written"),
        "{stderr}"
    );
    assert!(!stderr.contains("pending again"), "{stderr}");
    assert_eq!(row(&moved).0, "processing");
}

/// A row left `processing` with no sync recorded (by the script, or by a
/// worker killed before it recorded one) may still have a sync running, so
/// recovery ends it `dead` and runs the hook once.
#[test]
fn recovery_ends_a_row_with_no_recorded_sync_as_dead() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("q.db");
    worker(dir.path(), "quick");
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE queue_events SET status='processing', attempts=1",
            [],
        )
        .unwrap();
    assert_eq!(recover(dir.path()).0, Some(0));
    let (status, _, error) = row(&db);
    assert_eq!(status, "dead");
    assert!(
        error.contains("no sync was recorded for the attempt"),
        "{error}"
    );
    assert_eq!(runs(dir.path()), "hook\n");
}

/// A recorded group whose id now belongs to another process (its leader
/// started at another time) is the sync's group ended: recovery leaves
/// that process alone, and with no report folder the row runs again.
#[test]
fn recovery_leaves_a_process_that_reused_the_group_id_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("q.db");
    worker(dir.path(), "quick");
    let mut other = Command::new("sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "ALTER TABLE queue_events ADD COLUMN sync_pgid INTEGER;
         ALTER TABLE queue_events ADD COLUMN sync_started TEXT;",
    )
    .unwrap();
    conn.execute(
        "UPDATE queue_events SET status='processing', attempts=1,
           updated_at='2026-12-06T00:00:00+00:00', sync_pgid=?1,
           sync_started='Thu Jan  1 00:00:00 1970'",
        [other.id()],
    )
    .unwrap();
    let (code, stderr) = recover(dir.path());
    assert_eq!(code, Some(0), "{stderr}");
    assert!(alive(&other.id().to_string()));
    other.kill().unwrap();
    other.wait().unwrap();
    assert_eq!(row(&db).0, "pending");
    assert_eq!(runs(dir.path()), "");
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
