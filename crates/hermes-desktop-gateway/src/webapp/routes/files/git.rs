use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_core::git::{GitRead, LazyFetchGuard};
use rustix::fs::OFlags;
use serde_json::{json, Value};

use super::fs::{fd_real_path, openat, stat_id};
pub(crate) use super::git_parse::classify;
use super::git_parse::{
    filter_status_entries, git_pathspecs_entries, numstat_counts_bytes, parse_branch_headers,
    with_pathspecs,
};
#[cfg(test)]
pub(crate) use super::git_parse::{
    git_pathspecs, git_pathspecs_with, hidden_repo_path_with, numstat_counts, walk_entries,
};
#[cfg(test)]
use super::git_sandbox::SandboxedGit;
use super::git_sandbox::{build_sandboxed_command, lazy_fetch_mode, run_git_capped};
use super::git_validate::{
    count_file_lines, discover_repo_until, read_commondir_bytes, snapshot_metadata_until,
    MetaDigest,
};
pub(crate) use super::git_validate::{open_repo_dir, repo_dir, RepoDir};
#[cfg(test)]
pub(crate) use super::git_validate::{
    untracked_lines, untracked_lines_with, UNTRACKED_LINE_MAX_BYTES,
};
use super::git_walk::{validate_git_metadata_until, worktree_clean_of_refused_files};
use super::roots::{
    any_ancestor_refused_id, blocked_entry, is_refused_dev_ino, refresh_refused, relative_under,
    relative_under_pinned, DevIno, RefusedEntry, Resolved,
};

const GIT_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_STATUS_BUDGET: Duration = Duration::from_secs(10);
const UNTRACKED_SCAN_CAP: usize = 200;
const STATUS_FILES_MAX: usize = 200;

/// A ref as `rev-parse` may take it: plain ref characters, no option and no range.
pub(crate) fn valid_ref(r: &str) -> bool {
    (1..=256).contains(&r.len())
        && !r.starts_with('-')
        && !r.contains("..")
        && r.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/@{}^~-".contains(&b))
}

/// `status` options as `git/status` runs it. A submodule has its own configuration, which the
/// overrides do not reach, so status never looks inside one: `=all` follows and outranks the
/// `=dirty` guard [`GitRead::Status`] puts first.
pub(crate) const STATUS_ARGS: [&str; 4] = [
    "--porcelain=v2",
    "--branch",
    "-z",
    "--ignore-submodules=all",
];

/// The line counts of tracked changes, never inside a submodule.
pub(crate) const DIFF_ARGS: [&str; 6] = [
    "--no-ext-diff",
    "--no-textconv",
    "--numstat",
    "-z",
    "--ignore-submodules=all",
    "HEAD",
];

/// `rev-parse` options for a ref `valid_ref` passed, after `--end-of-options` all the same.
pub(crate) fn rev_parse_args(wanted: &str) -> [&str; 3] {
    ["--verify", "--end-of-options", wanted]
}

pub(crate) fn untracked_lines_pinned_until(
    repo: &PinnedRepo,
    rel: &str,
    refused: &[RefusedEntry],
    deadline: Instant,
) -> Option<u64> {
    if Instant::now() >= deadline {
        return None;
    }
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Some(0);
    }
    let path = repo.top.join(rel_path);
    if blocked_entry(&path, refused, repo.case_insensitive.then_some(true)) {
        return Some(0);
    }
    let Some(full_rel) = relative_under(&path, &repo.root, repo.case_insensitive) else {
        return Some(0);
    };
    let refused_ids = Arc::new(refused.iter().filter_map(|r| r.dev_ino).collect());
    let lines = count_file_lines(&Resolved {
        root: repo.root.clone(),
        root_fd: Arc::clone(&repo.root_fd),
        rel: full_rel,
        path,
        case_insensitive: repo.case_insensitive,
        refused: Arc::new(refused.to_vec()),
        refused_ids,
    });
    (Instant::now() < deadline).then_some(lines)
}

#[cfg(test)]
pub(crate) fn untracked_lines_pinned(
    repo: &PinnedRepo,
    rel: &str,
    refused: &[RefusedEntry],
) -> u64 {
    untracked_lines_pinned_until(repo, rel, refused, Instant::now() + GIT_TIMEOUT).unwrap_or(0)
}

/// A validated repository whose work tree, git folder and common folder are held as open
/// descriptors, pinning subsequent git commands against `.git` and directory swaps.
pub(crate) struct PinnedRepo {
    pub(crate) root: PathBuf,
    pub(crate) root_fd: Arc<OwnedFd>,
    pub(crate) case_insensitive: bool,
    pub(crate) top: PathBuf,
    pub(crate) top_fd: OwnedFd,
    pub(crate) git_dir_fd: OwnedFd,
    pub(crate) common_dir_fd: OwnedFd,
    guard: LazyFetchGuard,
    refused: Vec<RefusedEntry>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct VerifiedRepoDirs {
    pub(crate) top_id: DevIno,
    pub(crate) top_real: PathBuf,
    pub(crate) git_id: DevIno,
    pub(crate) git_real: PathBuf,
    pub(crate) common_id: DevIno,
    pub(crate) common_real: PathBuf,
}

pub(crate) struct RepoSnapshot {
    dirs: VerifiedRepoDirs,
    digests: [MetaDigest; 4],
    drivers: BTreeSet<String>,
}

impl PinnedRepo {
    fn commondir_check(&self, refused_ids: &[DevIno]) -> Option<bool> {
        let git_real = fd_real_path(&self.git_dir_fd)?;
        let common_real = fd_real_path(&self.common_dir_fd)?;
        Some(
            match openat(
                &self.git_dir_fd,
                OsStr::new("commondir"),
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
            ) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => common_real == git_real,
                Ok(fd) => {
                    let target = read_commondir_bytes(fd, refused_ids)?;
                    let joined = git_real.join(OsStr::from_bytes(&target));
                    std::fs::canonicalize(joined).ok().as_ref() == Some(&common_real)
                }
                Err(_) => false,
            },
        )
    }

    pub(crate) fn verified_dirs(&self, refused: &[RefusedEntry]) -> Option<VerifiedRepoDirs> {
        let mounts = super::git_validate::load_mount_snapshot(refused);
        self.verified_dirs_with(refused, &mounts)
    }

    pub(crate) fn verified_dirs_with(
        &self,
        refused: &[RefusedEntry],
        mounts: &super::git_validate::MountSnapshot,
    ) -> Option<VerifiedRepoDirs> {
        let refused_ids: Vec<DevIno> = refused
            .iter()
            .chain(self.refused.iter())
            .filter_map(|r| r.dev_ino)
            .collect();
        let top_real = fd_real_path(&self.top_fd)?;
        let git_real = fd_real_path(&self.git_dir_fd)?;
        let common_real = fd_real_path(&self.common_dir_fd)?;
        let top_id = stat_id(&rustix::fs::fstat(&self.top_fd).ok()?);
        let git_id = stat_id(&rustix::fs::fstat(&self.git_dir_fd).ok()?);
        let common_id = stat_id(&rustix::fs::fstat(&self.common_dir_fd).ok()?);
        for (real, id) in [
            (&top_real, top_id),
            (&git_real, git_id),
            (&common_real, common_id),
        ] {
            if relative_under_pinned(real, &self.root, &*self.root_fd).is_none()
                || is_refused_dev_ino(id, &refused_ids)
                || blocked_entry(real, refused, self.case_insensitive.then_some(true))
                || any_ancestor_refused_id(real, None, refused)
                || super::git_validate::path_overlaps_refused_mount(real, true, refused, mounts)
            {
                return None;
            }
        }
        if !self.commondir_check(&refused_ids).unwrap_or(false) {
            return None;
        }
        Some(VerifiedRepoDirs {
            top_id,
            top_real,
            git_id,
            git_real,
            common_id,
            common_real,
        })
    }

    pub(crate) fn snapshot_and_verify(
        &self,
        refused: &[RefusedEntry],
        deadline: Instant,
    ) -> Option<RepoSnapshot> {
        if Instant::now() >= deadline {
            return None;
        }
        let dirs = self.verified_dirs(refused)?;
        let refused_ids: Vec<DevIno> = refused.iter().filter_map(|r| r.dev_ino).collect();
        let refused_file_ids: Vec<DevIno> = refused
            .iter()
            .filter(|r| r.is_file)
            .filter_map(|r| r.dev_ino)
            .collect();
        let has_flag = self.guard == LazyFetchGuard::Flag;
        let drivers = validate_git_metadata_until(
            &self.git_dir_fd,
            &self.common_dir_fd,
            has_flag,
            &refused_ids,
            deadline,
        )?;
        if !worktree_clean_of_refused_files(&self.top_fd, &refused_file_ids, deadline) {
            return None;
        }
        let (git_fd, com_fd) = (&self.git_dir_fd, &self.common_dir_fd);
        let digests = snapshot_metadata_until(git_fd, com_fd, &refused_ids, deadline)?;
        Some(RepoSnapshot {
            dirs,
            digests,
            drivers,
        })
    }

    fn verify_unchanged(
        &self,
        pre: &RepoSnapshot,
        refused: &[RefusedEntry],
        deadline: Instant,
    ) -> bool {
        if Instant::now() >= deadline {
            return false;
        }
        let Some(dirs) = self.verified_dirs(refused) else {
            return false;
        };
        let refused_ids: Vec<DevIno> = refused.iter().filter_map(|r| r.dev_ino).collect();
        let refused_file_ids: Vec<DevIno> = refused
            .iter()
            .filter(|r| r.is_file)
            .filter_map(|r| r.dev_ino)
            .collect();
        dirs == pre.dirs
            && worktree_clean_of_refused_files(&self.top_fd, &refused_file_ids, deadline)
            && snapshot_metadata_until(
                &self.git_dir_fd,
                &self.common_dir_fd,
                &refused_ids,
                deadline,
            )
            .as_ref()
                == Some(&pre.digests)
    }

    #[cfg(test)]
    pub(crate) fn git(&self, read: GitRead) -> Option<SandboxedGit> {
        let live_refused = refresh_refused(&self.refused)?;
        let snap = self.snapshot_and_verify(&live_refused, Instant::now() + GIT_TIMEOUT)?;
        build_sandboxed_command(self.guard, read, &snap.drivers, self, &live_refused)
    }

    #[cfg(test)]
    pub(crate) fn out_until_with<S: AsRef<OsStr>>(
        &self,
        read: GitRead,
        args: &[S],
        deadline: Instant,
        refused: &[RefusedEntry],
        after_run: impl FnOnce(),
    ) -> Option<(bool, Vec<u8>)> {
        self.out_until_inner(read, args, deadline, refused, after_run)
    }

    fn out_until<S: AsRef<OsStr>>(
        &self,
        read: GitRead,
        args: &[S],
        deadline: Instant,
        refused: &[RefusedEntry],
    ) -> Option<(bool, Vec<u8>)> {
        self.out_until_inner(read, args, deadline, refused, || {})
    }

    fn out_until_inner<S: AsRef<OsStr>>(
        &self,
        read: GitRead,
        args: &[S],
        deadline: Instant,
        refused: &[RefusedEntry],
        after_run: impl FnOnce(),
    ) -> Option<(bool, Vec<u8>)> {
        deadline.checked_duration_since(Instant::now())?;
        let live_refused = refresh_refused(refused)?;
        let pre = self.snapshot_and_verify(&live_refused, deadline)?;
        let cmd = build_sandboxed_command(self.guard, read, &pre.drivers, self, &live_refused)?;
        let res = run_git_capped(cmd, args, deadline.min(Instant::now() + GIT_TIMEOUT))?;
        after_run();
        if !self.verify_unchanged(&pre, &live_refused, deadline) {
            return None;
        }
        Some(res)
    }

    #[cfg(test)]
    pub(crate) fn line(&self, read: GitRead, args: &[&str]) -> Option<String> {
        self.line_until(read, args, Instant::now() + GIT_TIMEOUT)
    }

    fn line_until(&self, read: GitRead, args: &[&str], deadline: Instant) -> Option<String> {
        let (true, out) = self.out_until(read, args, deadline, &self.refused)? else {
            return None;
        };
        let first = out.split(|&b| b == b'\n').next()?;
        let text = std::str::from_utf8(first).ok()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

/// Validates that `dir` sits inside a repository whose work tree, git folder and common folder
/// stay inside the allowed root, outside `refused` and sensitive trees, and anchored to an
/// ancestor of `dir` carrying its own `.git` entry without unsafe metadata, then pins descriptors.
pub(crate) fn open_repo_until(
    dir: &RepoDir,
    refused: &[RefusedEntry],
    deadline: Instant,
) -> Option<PinnedRepo> {
    deadline.checked_duration_since(Instant::now())?;
    let live_refused = refresh_refused(refused)?;
    let guard = lazy_fetch_mode()?;
    let disc = discover_repo_until(dir, &live_refused, guard == LazyFetchGuard::Flag, deadline)?;
    (Instant::now() < deadline).then_some(PinnedRepo {
        root: dir.resolved.root.clone(),
        root_fd: Arc::clone(&dir.resolved.root_fd),
        case_insensitive: dir.resolved.case_insensitive,
        top: disc.top,
        top_fd: disc.top_fd,
        git_dir_fd: disc.git_dir_fd,
        common_dir_fd: disc.common_dir_fd,
        guard,
        refused: live_refused.into_owned(),
    })
}

#[cfg(test)]
pub(crate) fn open_repo(dir: &RepoDir, refused: &[RefusedEntry]) -> Option<PinnedRepo> {
    open_repo_until(dir, refused, Instant::now() + GIT_STATUS_BUDGET)
}

/// Resolves a single ref under one total `GIT_TIMEOUT` budget covering discovery, validation,
/// sandbox execution, and post-run verification.
pub(crate) fn rev_parse_ref(
    dir: &RepoDir,
    refused: &[RefusedEntry],
    wanted: &str,
) -> Option<String> {
    let deadline = Instant::now() + GIT_TIMEOUT;
    let repo = open_repo_until(dir, refused, deadline)?;
    repo.line_until(GitRead::RevParse, &rev_parse_args(wanted), deadline)
}

fn default_branch(repo: &PinnedRepo, deadline: Instant) -> Option<String> {
    if let Some(branch) = repo
        .line_until(
            GitRead::RevParse,
            &["--abbrev-ref", "origin/HEAD"],
            deadline,
        )
        .and_then(|head| {
            head.strip_prefix("origin/")
                .filter(|b| !b.is_empty() && *b != "HEAD")
                .map(str::to_owned)
        })
    {
        return Some(branch);
    }
    [
        "refs/heads/main",
        "refs/heads/master",
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
    ]
    .into_iter()
    .find(|r| {
        repo.out_until(
            GitRead::RevParse,
            &["--verify", "--quiet", *r],
            deadline,
            &repo.refused,
        )
        .is_some_and(|(ok, _)| ok)
    })
    .map(|r| r.rsplit('/').next().unwrap_or(r).to_owned())
}

fn diff_counts_if_head(
    repo: &PinnedRepo,
    specs: &[OsString],
    has_head: bool,
    deadline: Instant,
    refused: &[RefusedEntry],
) -> Option<(u64, u64)> {
    if !has_head {
        return Some((0, 0));
    }
    let diff_args = with_pathspecs(&DIFF_ARGS, specs);
    let (_, diff_out) = repo
        .out_until(GitRead::Diff, &diff_args, deadline, refused)
        .filter(|(ok, _)| *ok)?;
    Some(numstat_counts_bytes(
        &diff_out,
        &repo.top,
        repo.case_insensitive,
        refused,
    ))
}

pub(crate) fn sum_untracked_until(
    repo: &PinnedRepo,
    entries: &[(char, String, String)],
    refused: &[RefusedEntry],
    deadline: Instant,
) -> Option<u64> {
    let mut total = 0u64;
    for (_, _, p) in entries
        .iter()
        .filter(|(t, ..)| *t == '?')
        .take(UNTRACKED_SCAN_CAP)
    {
        if Instant::now() >= deadline {
            return None;
        }
        total = total.saturating_add(untracked_lines_pinned_until(repo, p, refused, deadline)?);
    }
    Some(total)
}

pub(crate) fn repo_status_pinned_until(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
    deadline: Instant,
) -> Option<Value> {
    repo_status_pinned_until_with(repo, refused, deadline, || {})
}

pub(crate) fn repo_status_pinned_until_with(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
    deadline: Instant,
    after_default: impl FnOnce(),
) -> Option<Value> {
    let specs = git_pathspecs_entries(&repo.top, repo.case_insensitive, refused);
    let status_args = with_pathspecs(&STATUS_ARGS, &specs);
    let (_, raw) = repo
        .out_until(GitRead::Status, &status_args, deadline, refused)
        .filter(|(ok, _)| *ok)?;
    let (branch, detached, ahead, behind, has_head) = parse_branch_headers(&raw);
    let entries = filter_status_entries(&raw, &repo.top, repo.case_insensitive, refused);
    let files: Vec<Value> = entries
        .iter()
        .map(|(t, xy, p)| classify(*t, xy, p))
        .collect();
    let (diff_added, removed) = diff_counts_if_head(repo, &specs, has_head, deadline, refused)?;
    let added = diff_added.saturating_add(sum_untracked_until(repo, &entries, refused, deadline)?);
    let branch_default = default_branch(repo, deadline);
    after_default();
    if Instant::now() >= deadline {
        return None;
    }
    let count = |flag: &str| files.iter().filter(|f| f[flag] == true).count();
    Some(json!({
        "branch": branch,
        "defaultBranch": branch_default,
        "detached": detached,
        "ahead": ahead,
        "behind": behind,
        "staged": count("staged"),
        "unstaged": count("unstaged"),
        "untracked": count("untracked"),
        "conflicted": count("conflicted"),
        "changed": files.len(),
        "added": added,
        "removed": removed,
        "files": files.into_iter().take(STATUS_FILES_MAX).collect::<Vec<_>>(),
    }))
}

/// Upstream's `repo_status` on an already-pinned repository: refused and sensitive paths are
/// excluded at git execution and filtered defensively from parsed output. Fails closed (`None`)
/// if `git diff` fails, times out, or metadata mutates during execution.
#[cfg(test)]
pub(crate) fn repo_status_pinned(repo: &PinnedRepo, refused: &[RefusedEntry]) -> Option<Value> {
    repo_status_pinned_until(repo, refused, Instant::now() + GIT_STATUS_BUDGET)
}

/// Upstream's `repo_status`: `None` for a folder outside any repository.
pub(crate) fn repo_status(dir: &RepoDir, refused: &[RefusedEntry]) -> Option<Value> {
    let deadline = Instant::now() + GIT_STATUS_BUDGET;
    let repo = open_repo_until(dir, refused, deadline)?;
    repo_status_pinned_until(&repo, &repo.refused, deadline)
}
