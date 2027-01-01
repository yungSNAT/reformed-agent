// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Git snapshot caching and parallel read-only git execution for
//! `coding_context::build_coding_workspace_block`.
//!
//! Caches `lazy_fetch_guard()` in `OnceLock`, reuses a single `workspace_git`
//! probe to run read-only `git status` and `git log` in parallel, and caches
//! snapshots keyed by `snapshot_fingerprint::GitFingerprint`.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use hermes_core::git::{
    lazy_fetch_guard, output_within_timeout, workspace_git, GitRead, LazyFetchGuard,
    GIT_SNAPSHOT_TIMEOUT,
};
use hermes_core::subprocess::CommandNoWindowExt;

use super::snapshot_fingerprint::{
    compute_dirty_paths_digest, compute_git_fingerprint, GitFingerprint,
};

const MAX_CACHE_ENTRIES: usize = 16;
const SHALLOW_CACHE_TTL: Duration = Duration::from_secs(5);

static CACHED_LAZY_FETCH_GUARD: OnceLock<Option<LazyFetchGuard>> = OnceLock::new();
static GIT_SNAPSHOT_CACHE: OnceLock<Mutex<GitSnapshotCache>> = OnceLock::new();

#[derive(Debug, Clone)]
struct CachedGitSnapshot {
    lines: Vec<String>,
    dirty_paths: Vec<PathBuf>,
}

struct GitSnapshotCacheEntry {
    root: PathBuf,
    guard: LazyFetchGuard,
    fingerprint: GitFingerprint,
    captured_at: Instant,
    dirty_digest: [u8; 32],
    snapshot: CachedGitSnapshot,
}

#[derive(Default)]
struct GitSnapshotCache {
    entries: VecDeque<GitSnapshotCacheEntry>,
}

fn global_cache() -> &'static Mutex<GitSnapshotCache> {
    GIT_SNAPSHOT_CACHE.get_or_init(|| Mutex::new(GitSnapshotCache::default()))
}

pub(super) fn cached_lazy_fetch_guard() -> Option<LazyFetchGuard> {
    *CACHED_LAZY_FETCH_GUARD.get_or_init(lazy_fetch_guard)
}

pub(super) fn derive_log_command(status_cmd: &Command) -> Option<Command> {
    let args: Vec<&OsStr> = status_cmd.get_args().collect();
    if args.len() < 2
        || args[args.len() - 2] != OsStr::new("status")
        || args[args.len() - 1] != OsStr::new("--ignore-submodules=dirty")
    {
        return None;
    }
    let mut cmd = Command::new(status_cmd.get_program());
    cmd.args(&args[..args.len() - 2]);
    for (key, value) in status_cmd.get_envs() {
        match value {
            Some(val) => cmd.env(key, val),
            None => cmd.env_remove(key),
        };
    }
    cmd.args([
        "log",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=dirty",
        "-1",
        "--oneline",
    ])
    .stdin(Stdio::null())
    .suppress_windows_console();
    Some(cmd)
}

fn extract_dirty_paths(line: &str, out: &mut Vec<PathBuf>) {
    let Some(rest) = line.get(3..) else {
        return;
    };
    for part in rest.split(" -> ") {
        let trimmed = part.trim().trim_matches('"');
        if !trimmed.is_empty() {
            out.push(PathBuf::from(trimmed));
        }
    }
}

fn classify_status_code(line: &str) -> &'static str {
    let code = line.get(..2).unwrap_or(line);
    if line.starts_with("??") {
        "untracked"
    } else if matches!(code, "UU" | "AA" | "DD") {
        "conflicts"
    } else if code.chars().next().is_some_and(|ch| ch != ' ') {
        "staged"
    } else {
        "modified"
    }
}

pub(super) fn parse_status_output(output: &Output) -> Option<(Vec<String>, Vec<PathBuf>)> {
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = Vec::new();
    let mut dirty_paths = Vec::new();
    let mut status_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for line in stdout.lines() {
        if let Some(branch) = line.strip_prefix("## ") {
            if !branch.trim().is_empty() {
                lines.push(format!("Branch: {}", branch.trim()));
            }
            continue;
        }
        extract_dirty_paths(line, &mut dirty_paths);
        *status_counts.entry(classify_status_code(line)).or_default() += 1;
    }
    let status_line = if status_counts.is_empty() {
        "Status: clean".to_string()
    } else {
        let rendered = status_counts
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Status: {rendered}")
    };
    lines.push(status_line);
    Some((lines, dirty_paths))
}

pub(super) fn parse_last_commit_output(output: Option<Output>) -> Option<String> {
    let output = output.filter(|out| out.status.success())?;
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    (!line.is_empty()).then_some(line)
}

fn run_git_snapshot_uncached(root: &Path, guard: LazyFetchGuard) -> Option<CachedGitSnapshot> {
    let git = workspace_git(root, guard)?;
    let mut status_cmd = git.command(GitRead::Status);
    let mut log_cmd = derive_log_command(&status_cmd)?;
    status_cmd.args(["--short", "--branch"]);

    let (status_out, log_out) = std::thread::scope(|scope| {
        let log_handle = scope.spawn(|| output_within_timeout(&mut log_cmd, GIT_SNAPSHOT_TIMEOUT));
        let status_out = output_within_timeout(&mut status_cmd, GIT_SNAPSHOT_TIMEOUT);
        let log_out = log_handle.join().ok().flatten();
        (status_out, log_out)
    });

    let (mut lines, dirty_paths) = parse_status_output(&status_out?)?;
    if let Some(commit) = parse_last_commit_output(log_out) {
        lines.push(format!("Last commit: {commit}"));
    }
    Some(CachedGitSnapshot { lines, dirty_paths })
}

impl GitSnapshotCache {
    fn lookup(
        &mut self,
        root: &Path,
        guard: LazyFetchGuard,
        fingerprint: &GitFingerprint,
        now: SystemTime,
    ) -> Option<Vec<String>> {
        let pos = self.entries.iter().position(|entry| {
            entry.root == root
                && entry.guard == guard
                && entry.fingerprint == *fingerprint
                && (fingerprint.full_worktree
                    || (entry.captured_at.elapsed() < SHALLOW_CACHE_TTL
                        && compute_dirty_paths_digest(root, &entry.snapshot.dirty_paths, now)
                            == Some(entry.dirty_digest)))
        })?;
        if pos > 0 {
            if let Some(entry) = self.entries.remove(pos) {
                self.entries.push_front(entry);
            }
        }
        Some(self.entries[0].snapshot.lines.clone())
    }

    fn insert(&mut self, entry: GitSnapshotCacheEntry) {
        self.entries
            .retain(|existing| !(existing.root == entry.root && existing.guard == entry.guard));
        self.entries.push_front(entry);
        if self.entries.len() > MAX_CACHE_ENTRIES {
            self.entries.pop_back();
        }
    }
}

pub(super) fn cached_git_snapshot_lines(root: &Path, guard: LazyFetchGuard) -> Option<Vec<String>> {
    let now = SystemTime::now();
    let fingerprint = compute_git_fingerprint(root, guard, now);
    if let Some(ref fp) = fingerprint {
        let mut cache = global_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lines) = cache.lookup(root, guard, fp, now) {
            return Some(lines);
        }
    }
    let snapshot = run_git_snapshot_uncached(root, guard)?;
    let lines = snapshot.lines.clone();
    if let Some(fp) = fingerprint {
        let dirty_digest = if fp.full_worktree {
            [0u8; 32]
        } else {
            compute_dirty_paths_digest(root, &snapshot.dirty_paths, now).unwrap_or([0u8; 32])
        };
        let mut cache = global_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert(GitSnapshotCacheEntry {
            root: root.to_path_buf(),
            guard,
            fingerprint: fp,
            captured_at: Instant::now(),
            dirty_digest,
            snapshot,
        });
    }
    Some(lines)
}
