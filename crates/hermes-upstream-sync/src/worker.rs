//! The worker loop (`worker_loop`, `run_sync_for_event` and
//! `maybe_run_assist_hook` in the script): claim the oldest pending queue
//! row, run `scripts/sync-upstream.sh` for it, run the upkeep, CLI drift and
//! global parity checks, then record the outcome: `done`, `conflict` or
//! `risk_blocked`, else a failed attempt that goes back to `pending` until
//! the last attempt makes it `dead`. The assist hook runs after a
//! `conflict`, `risk_blocked` or `dead` outcome.
//!
//! Not here yet: summary publishing and the `worker` subcommand. The loop
//! does what the script does with `--disable-summary-publish`.
//!
//! Where the port differs from the script:
//!
//! - Where the script raised and stopped the worker with the row left
//!   `processing` for good, the port records an outcome. A sync run past
//!   its timeout, sync output that is not UTF-8, and a report that cannot
//!   be read or is not UTF-8 or a check error (a `git`, `gh` or `cargo` run
//!   past its timeout, output that is not UTF-8, a file not written) after a
//!   sync that failed, are each a failed attempt, retried and then `dead` as
//!   a failing sync is; the attempt's error is the row's `last_error`. After
//!   a sync that finished (exit 0, or a `conflict` or `risk_blocked`
//!   report), the same errors end the row with the sync's own status (`done`
//!   for exit 0) and `<outcome>; check_error=<error>` as its note, so the
//!   sync, which opens a branch and a PR or issue on each run, never runs
//!   twice for one delivery.
//! - A row whose delivery id is not a safe file name is `dead` before any
//!   command runs, and the hook does not run for it, where the script ran
//!   the sync and then joined the id into a report path.
//! - A queued payload that `hermes_py::loads` rejects is `dead` when claimed
//!   (see `SqliteQueue::claim_next`). That includes a lone surrogate escape
//!   such as `"\ud800"`, which Python's `json.loads` accepts, so a row the
//!   script would have run is `dead` here.
//! - The assist hook past its 120 s limit has its whole process group
//!   killed, where the script killed only `bash`.

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use hermes_py::{path_str, str_of, strip, Py};

use crate::command::{run, run_with_env, Tools};
use crate::drift::{maybe_check_cli_surface_drift, truthy, DriftCheck};
use crate::event::{valid_delivery_id, SyncEvent};
use crate::git::git_ref_exists;
use crate::global_drift::{maybe_check_global_parity_drift, GlobalCheck};
use crate::queue::{QueueItem, SqliteQueue};
use crate::report::report_status;
use crate::upkeep::{maybe_create_upkeep_commit_issues, UpkeepCheck, STATE_FILE};
use crate::{log, Level};

/// How long the assist hook may run: the script's 120 s.
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(120);

/// The `sync-upstream.sh` flags the worker passes on.
pub struct SyncOptions {
    pub strategy: String,
    pub allow_risk_paths: bool,
    pub conflict_label: String,
    pub no_tests: bool,
    pub no_pr: bool,
    pub draft_pr: bool,
    pub pr_labels: String,
    pub run_redteam_gate: bool,
    pub redteam_cmd: String,
    pub run_elite_gate: bool,
    pub elite_cmd: String,
    pub elite_rollback_cmd: String,
    /// The whole run's limit, with the script's 60 s floor already applied.
    pub timeout: Duration,
}

/// The worker's settings, as the script's flags give them.
pub struct WorkerConfig {
    pub repo_root: PathBuf,
    pub poll_interval: Duration,
    pub max_attempts: i64,
    pub sync: SyncOptions,
    /// Trimmed; `None` when empty.
    pub assist_cmd: Option<String>,
    pub parity_drift_enabled: bool,
    pub parity_upstream_ref: String,
    pub parity_parent_issue: i64,
    pub parity_labels: Vec<String>,
    pub open_parity_issue: bool,
    pub global_parity_enabled: bool,
    pub global_parity_parent_issue: i64,
    pub global_parity_labels: Vec<String>,
    pub open_global_parity_issue: bool,
    pub global_parity_max_queue_commits: i64,
    pub upkeep_enabled: bool,
    pub upkeep_labels: Vec<String>,
    pub upkeep_parent_issue: i64,
    /// As given: relative to the repository, or empty for the default.
    pub upkeep_state_path: String,
    pub upkeep_max_per_event: i64,
    pub allow_python_test_surfaces: bool,
    /// `utc_now_iso()`.
    pub now: fn() -> String,
}

/// The characters Python's `str.splitlines` breaks at.
const LINE_BREAKS: [char; 10] = [
    '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
];

/// What one sync run returned.
struct SyncRun {
    code: i32,
    output: String,
    report_path: String,
}

/// The `sync-upstream.sh` command line, after `bash`.
fn sync_args(root: &Path, report_dir: &str, options: &SyncOptions) -> Vec<String> {
    let script = path_str(&root.join("scripts").join("sync-upstream.sh"));
    let mut args = vec![
        script,
        "--repo-root".to_string(),
        path_str(root),
        "--mode".to_string(),
        "branch-pr".to_string(),
        "--strategy".to_string(),
        options.strategy.clone(),
        "--report-dir".to_string(),
        report_dir.to_string(),
        "--conflict-label".to_string(),
        options.conflict_label.clone(),
        // The script's flag is `store_true` with a default of true, so it is
        // always passed.
        "--strict-risk-gate".to_string(),
    ];
    let mut flag = |on: bool, yes: &str, no: &str| {
        let chosen = if on { yes } else { no };
        if !chosen.is_empty() {
            args.push(chosen.to_string());
        }
    };
    flag(options.allow_risk_paths, "--allow-risk-paths", "");
    flag(options.no_tests, "--no-tests", "");
    flag(
        options.run_redteam_gate,
        "--redteam-gate",
        "--no-redteam-gate",
    );
    let valued = |args: &mut Vec<String>, name: &str, value: &str| {
        let value = strip(value);
        if !value.is_empty() {
            args.extend([name.to_string(), value.to_string()]);
        }
    };
    valued(&mut args, "--redteam-cmd", &options.redteam_cmd);
    args.push(
        if options.run_elite_gate {
            "--elite-gate"
        } else {
            "--no-elite-gate"
        }
        .to_string(),
    );
    valued(&mut args, "--elite-cmd", &options.elite_cmd);
    valued(
        &mut args,
        "--elite-rollback-cmd",
        &options.elite_rollback_cmd,
    );
    if options.no_pr {
        args.push("--no-pr".to_string());
    }
    if options.draft_pr {
        args.push("--draft-pr".to_string());
    }
    valued(&mut args, "--pr-labels", &options.pr_labels);
    args
}

/// The newest `upstream-sync-*.txt` in `report_dir`, or empty.
fn newest_report(report_dir: &str) -> String {
    let newest = fs::read_dir(report_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("upstream-sync-") && name.ends_with(".txt")
        })
        .filter_map(|entry| {
            Some((
                fs::metadata(entry.path()).ok()?.modified().ok()?,
                entry.path(),
            ))
        })
        .max_by_key(|(modified, _)| *modified);
    newest.map_or_else(String::new, |(_, path)| path_str(&path))
}

/// `run_sync_for_event`: the exit code, stdout and stderr joined by a
/// newline, and the report the run named (else the newest one).
fn run_sync(
    tools: &Tools,
    root: &Path,
    report_dir: &str,
    event: &SyncEvent,
    options: &SyncOptions,
) -> Result<SyncRun, String> {
    let args = sync_args(root, report_dir, options);
    let after: String = event.after_sha.chars().take(12).collect();
    log(
        Level::Info,
        &format!(
            "running sync for delivery={} repo={} ref={} after={after}",
            event.delivery_id, event.repository, event.git_ref
        ),
    );
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(&tools.bash, &args, root, options.timeout).map_err(|e| e.to_string())?;
    let output = format!("{}\n{}", out.stdout, out.stderr);
    let named = output
        .split(LINE_BREAKS)
        .map(strip)
        .filter(|line| line.starts_with("[sync-upstream] Report: "))
        .filter_map(|line| line.split_once("Report:"))
        .map(|(_, path)| strip(path).to_string())
        .next_back();
    let report_path = named
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| newest_report(report_dir));
    Ok(SyncRun {
        code: out.code,
        output,
        report_path,
    })
}

/// `maybe_run_assist_hook`: `bash -lc <hook>` with the event in its
/// environment; a failure is logged, as the script logged it.
fn run_assist_hook(
    tools: &Tools,
    config: &WorkerConfig,
    event: &SyncEvent,
    report: &str,
    outcome: &str,
) {
    let Some(hook) = &config.assist_cmd else {
        return;
    };
    let envs = [
        ("UPSTREAM_SYNC_DELIVERY_ID", event.delivery_id.as_str()),
        ("UPSTREAM_SYNC_REPOSITORY", event.repository.as_str()),
        ("UPSTREAM_SYNC_REF", event.git_ref.as_str()),
        ("UPSTREAM_SYNC_AFTER_SHA", event.after_sha.as_str()),
        ("UPSTREAM_SYNC_OUTCOME", outcome),
        ("UPSTREAM_SYNC_REPORT_PATH", report),
    ];
    let ran = run_with_env(
        &tools.bash,
        &["-lc", hook],
        &config.repo_root,
        HOOK_TIMEOUT,
        &envs,
    );
    if let Err(error) = ran {
        log(Level::Warning, &format!("assist hook failed: {error}"));
    }
}

/// The last `n` characters of `text`.
fn tail(text: &str, n: usize) -> String {
    text.chars()
        .skip(text.chars().count().saturating_sub(n))
        .collect()
}

/// `detected` when the check's result has drift, else `none`.
fn drift_word(result: &Py) -> &'static str {
    if result.get("has_drift").is_some_and(truthy) {
        "detected"
    } else {
        "none"
    }
}

/// The upkeep state file: relative to the repository, the report folder's
/// default when empty.
fn state_path(config: &WorkerConfig, report_dir: &str) -> String {
    match config.upkeep_state_path.as_str() {
        "" => path_str(&Path::new(report_dir).join(STATE_FILE)),
        given => path_str(&config.repo_root.join(given)),
    }
}

/// One attempt: `Ok((status, note))` when it ends the row, `Err(error)`
/// when it failed. `report` is set as soon as the sync names one. A sync
/// that finished (exit 0, or a `conflict` or `risk_blocked` report) is
/// never run again: a check that fails after it ends the row with the
/// sync's own status and the error in the note.
fn attempt(
    tools: &Tools,
    config: &WorkerConfig,
    event: &SyncEvent,
    report: &mut String,
) -> Result<(String, String), String> {
    let root = config.repo_root.as_path();
    let report_dir = path_str(&root.join(".sync-reports"));
    let sync = run_sync(tools, root, &report_dir, event, &config.sync)?;
    report.clone_from(&sync.report_path);
    let mut outcome = "unknown".to_string();
    match checks(tools, config, event, &sync, &report_dir, &mut outcome) {
        Err(error) if sync.code == 0 || outcome == "risk_blocked" || outcome == "conflict" => {
            log(
                Level::Error,
                &format!(
                    "check failed after the sync for delivery={}: {error}",
                    event.delivery_id
                ),
            );
            let status = if sync.code == 0 { "done" } else { &outcome };
            Ok((
                status.to_string(),
                format!("{outcome}; check_error={error}"),
            ))
        }
        ended => ended,
    }
}

/// The report's outcome, into `outcome`, then the checks that follow the
/// sync and the row's status and note.
fn checks(
    tools: &Tools,
    config: &WorkerConfig,
    event: &SyncEvent,
    sync: &SyncRun,
    report_dir: &str,
    outcome: &mut String,
) -> Result<(String, String), String> {
    let root = config.repo_root.as_path();
    *outcome = report_status(&sync.report_path)?;
    let outcome = outcome.clone();
    let text = |error: crate::command::WorkerError| error.to_string();
    let state = state_path(config, report_dir);
    let upkeep = UpkeepCheck {
        repo_root: root,
        report_dir,
        event,
        enabled: config.upkeep_enabled,
        labels: &config.upkeep_labels,
        parent_issue: config.upkeep_parent_issue,
        state_path: &state,
        max_commits_per_event: config.upkeep_max_per_event,
        allow_python_test_surfaces: config.allow_python_test_surfaces,
        now: config.now,
    };
    let upkeep = maybe_create_upkeep_commit_issues(tools, &upkeep).map_err(text)?;
    let created = upkeep.get("created").map_or("0".to_string(), str_of);
    if sync.code == 0 {
        let after = &event.after_sha;
        let known = !after.is_empty() && git_ref_exists(tools, root, after).map_err(text)?;
        let now = (config.now)();
        let drift = DriftCheck {
            repo_root: root,
            report_dir,
            event,
            upstream_ref: if known {
                after
            } else {
                &config.parity_upstream_ref
            },
            parent_issue: config.parity_parent_issue,
            open_parity_issue: config.open_parity_issue,
            parity_labels: &config.parity_labels,
            enabled: config.parity_drift_enabled,
            generated_at: &now,
        };
        let drift = maybe_check_cli_surface_drift(tools, &drift).map_err(text)?;
        let now = (config.now)();
        let global = GlobalCheck {
            repo_root: root,
            report_dir,
            event,
            parent_issue: config.global_parity_parent_issue,
            open_parity_issue: config.open_global_parity_issue,
            parity_labels: &config.global_parity_labels,
            enabled: config.global_parity_enabled,
            max_queue_commits: config.global_parity_max_queue_commits,
            generated_at: &now,
        };
        let global = maybe_check_global_parity_drift(tools, &global).map_err(text)?;
        let mut note = format!(
            "{outcome}; cli_drift={}; global_drift={}; upkeep_created={created}",
            drift_word(&drift),
            drift_word(&global)
        );
        for (result, name) in [(&drift, "issue"), (&global, "global_issue")] {
            if let Some(url) = result.get("created_issue_url").filter(|url| truthy(url)) {
                note.push_str(&format!("; {name}={}", str_of(url)));
            }
        }
        return Ok(("done".to_string(), note));
    }
    if outcome == "risk_blocked" || outcome == "conflict" {
        let note = format!("{outcome}; upkeep_created={created}");
        return Ok((outcome, note));
    }
    Err(tail(&sync.output, 1000))
}

/// Runs one claimed row and records its outcome, so the row never stays
/// `processing` unless the queue itself cannot be written.
pub fn process(
    tools: &Tools,
    config: &WorkerConfig,
    queue: &SqliteQueue,
    item: &QueueItem,
) -> Result<(), String> {
    let event = &item.event;
    if !valid_delivery_id(&event.delivery_id) {
        let error = format!(
            "delivery id {:?} is not a safe file name",
            event.delivery_id
        );
        log(Level::Error, &error);
        return queue.mark_done(item.id, "dead", Some(&error));
    }
    let mut report = String::new();
    match attempt(tools, config, event, &mut report) {
        Ok((status, note)) => {
            queue.mark_done(item.id, &status, Some(&note))?;
            if status != "done" {
                run_assist_hook(tools, config, event, &report, &status);
            }
        }
        Err(error) => {
            log(
                Level::Warning,
                &format!(
                    "attempt {} for delivery={} failed",
                    item.attempts, event.delivery_id
                ),
            );
            queue.mark_retry_or_dead(item.id, item.attempts, config.max_attempts, &error)?;
            if item.attempts >= config.max_attempts {
                run_assist_hook(tools, config, event, &report, "dead");
            }
        }
    }
    Ok(())
}

/// `worker_loop`: claims and runs rows for ever, sleeping between empty
/// polls; with `stop_when_empty` it returns at the first empty poll.
pub fn run_worker(
    tools: &Tools,
    config: &WorkerConfig,
    queue: &SqliteQueue,
    stop_when_empty: bool,
) -> Result<(), String> {
    let report_dir = config.repo_root.join(".sync-reports");
    fs::create_dir_all(&report_dir)
        .map_err(|e| format!("could not create {}: {e}", report_dir.display()))?;
    loop {
        match queue.claim_next()? {
            Some(item) => process(tools, config, queue, &item)?,
            None if stop_when_empty => return Ok(()),
            None => thread::sleep(config.poll_interval),
        }
    }
}
