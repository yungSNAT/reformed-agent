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
use sha2::{Digest, Sha256};

use super::fs::{fd_real_path, open_resolved, openat, read_capped, stat_id, Opened};
use super::git_config::CONFIG_MAX_BYTES;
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
    discover_repo, read_commondir_bytes, read_regular_fd, GITFILE_MAX_BYTES,
};
use super::git_walk::validate_git_metadata_with_refused;
use super::roots::{
    any_ancestor_refused_id, blocked_entry, refresh_refused, relative_under, resolve,
    same_root_prefix, DevIno, Refusal, RefusedEntry, Resolved, Roots,
};
use crate::webapp::api::ApiError;

#[cfg(test)]
use super::fs::open_dir_walk;
#[cfg(test)]
use super::roots::blocked_with;

const GIT_TIMEOUT: Duration = Duration::from_secs(5);
const GIT_STATUS_BUDGET: Duration = Duration::from_secs(10);
const UNTRACKED_SCAN_CAP: usize = 200;
pub(crate) const UNTRACKED_LINE_MAX_BYTES: u64 = 1024 * 1024;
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

fn count_file_lines(resolved: &Resolved) -> u64 {
    let Ok(Opened::File(file, st)) = open_resolved(resolved) else {
        return 0;
    };
    if st.st_size as u64 > UNTRACKED_LINE_MAX_BYTES {
        return 0;
    }
    let Some(data) = read_capped(file, UNTRACKED_LINE_MAX_BYTES)
        .ok()
        .filter(|data| !data.contains(&0))
    else {
        return 0;
    };
    let lines = data.iter().filter(|&&b| b == b'\n').count() as u64;
    if !data.is_empty() && !data.ends_with(b"\n") {
        lines.saturating_add(1)
    } else {
        lines
    }
}

pub(crate) fn untracked_lines_pinned(
    repo: &PinnedRepo,
    rel: &str,
    refused: &[RefusedEntry],
) -> u64 {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return 0;
    }
    let path = repo.top.join(rel_path);
    if blocked_entry(&path, refused, repo.case_insensitive.then_some(true)) {
        return 0;
    }
    let Some(full_rel) = relative_under(&path, &repo.root, repo.case_insensitive) else {
        return 0;
    };
    let refused_ids = Arc::new(refused.iter().filter_map(|r| r.dev_ino).collect());
    count_file_lines(&Resolved {
        root: repo.root.clone(),
        root_fd: Arc::clone(&repo.root_fd),
        rel: full_rel,
        path,
        case_insensitive: repo.case_insensitive,
        refused_ids,
    })
}

/// The line count of the untracked file `rel` (a path git printed, relative to the repository's
/// top `top`), walked from `root` without following a link; 0 when it leaves the root, is
/// sensitive or refused, or is not a small text file.
#[cfg(test)]
pub(crate) fn untracked_lines_with<P: AsRef<Path>>(
    root: &Path,
    top: &Path,
    rel: &str,
    refused: &[P],
    case_insensitive: bool,
) -> u64 {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return 0;
    }
    let path = top.join(rel_path);
    if blocked_with(&path, refused, case_insensitive) {
        return 0;
    }
    let Some(full_rel) = relative_under(&path, root, case_insensitive) else {
        return 0;
    };
    let Ok(root_fd) = open_dir_walk(root) else {
        return 0;
    };
    count_file_lines(&Resolved {
        root: root.to_path_buf(),
        root_fd: Arc::new(root_fd),
        rel: full_rel,
        path,
        case_insensitive,
        refused_ids: Arc::new(Vec::new()),
    })
}

#[cfg(test)]
pub(crate) fn untracked_lines<P: AsRef<Path>>(
    root: &Path,
    top: &Path,
    rel: &str,
    refused: &[P],
) -> u64 {
    untracked_lines_with(root, top, rel, refused, false)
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

pub(crate) type MetaDigest = Option<(DevIno, [u8; 32])>;

struct RepoSnapshot {
    top_id: DevIno,
    top_real: PathBuf,
    git_id: DevIno,
    git_real: PathBuf,
    common_id: DevIno,
    common_real: PathBuf,
    digests: [MetaDigest; 4],
    drivers: BTreeSet<String>,
}

fn hash_metadata_file(dir_fd: &OwnedFd, name: &str, max_bytes: u64) -> Option<MetaDigest> {
    let fd = match openat(
        dir_fd,
        OsStr::new(name),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    ) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Some(None),
        Ok(fd) => fd,
        Err(_) => return None,
    };
    let st = rustix::fs::fstat(&fd).ok()?;
    let bytes = read_regular_fd(fd, Some(&st), max_bytes)?;
    Some(Some((stat_id(&st), Sha256::digest(&bytes).into())))
}

pub(crate) fn snapshot_metadata_files(
    git_dir_fd: &OwnedFd,
    common_dir_fd: &OwnedFd,
) -> Option<[MetaDigest; 4]> {
    Some([
        hash_metadata_file(git_dir_fd, "HEAD", GITFILE_MAX_BYTES)?,
        hash_metadata_file(git_dir_fd, "commondir", GITFILE_MAX_BYTES)?,
        hash_metadata_file(common_dir_fd, "config", CONFIG_MAX_BYTES)?,
        hash_metadata_file(git_dir_fd, "config.worktree", CONFIG_MAX_BYTES)?,
    ])
}

impl PinnedRepo {
    fn commondir_check(&self) -> Option<bool> {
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
                    let target = read_commondir_bytes(fd)?;
                    let joined = git_real.join(OsStr::from_bytes(&target));
                    std::fs::canonicalize(joined).ok().as_ref() == Some(&common_real)
                }
                Err(_) => false,
            },
        )
    }

    fn verify_dirs(
        &self,
        refused: &[RefusedEntry],
    ) -> Option<(DevIno, PathBuf, DevIno, PathBuf, DevIno, PathBuf)> {
        if !self.commondir_check().unwrap_or(false) {
            return None;
        }
        let top_real = fd_real_path(&self.top_fd)?;
        let git_real = fd_real_path(&self.git_dir_fd)?;
        let common_real = fd_real_path(&self.common_dir_fd)?;
        let top_id = stat_id(&rustix::fs::fstat(&self.top_fd).ok()?);
        let git_id = stat_id(&rustix::fs::fstat(&self.git_dir_fd).ok()?);
        let common_id = stat_id(&rustix::fs::fstat(&self.common_dir_fd).ok()?);
        for real in [&top_real, &git_real, &common_real] {
            if !same_root_prefix(real, &self.root, self.case_insensitive)
                || blocked_entry(real, refused, self.case_insensitive.then_some(true))
                || any_ancestor_refused_id(real, None, refused)
            {
                return None;
            }
        }
        Some((top_id, top_real, git_id, git_real, common_id, common_real))
    }

    fn snapshot_and_verify(&self, refused: &[RefusedEntry]) -> Option<RepoSnapshot> {
        let (top_id, top_real, git_id, git_real, common_id, common_real) =
            self.verify_dirs(refused)?;
        let refused_ids: Vec<DevIno> = refused.iter().filter_map(|r| r.dev_ino).collect();
        let has_flag = self.guard == LazyFetchGuard::Flag;
        let drivers = validate_git_metadata_with_refused(
            &self.git_dir_fd,
            &self.common_dir_fd,
            has_flag,
            &refused_ids,
        )?;
        let digests = snapshot_metadata_files(&self.git_dir_fd, &self.common_dir_fd)?;
        Some(RepoSnapshot {
            top_id,
            top_real,
            git_id,
            git_real,
            common_id,
            common_real,
            digests,
            drivers,
        })
    }

    fn verify_unchanged(&self, pre: &RepoSnapshot, refused: &[RefusedEntry]) -> bool {
        let Some((top_id, top_real, git_id, git_real, common_id, common_real)) =
            self.verify_dirs(refused)
        else {
            return false;
        };
        if (
            top_id,
            &top_real,
            git_id,
            &git_real,
            common_id,
            &common_real,
        ) != (
            pre.top_id,
            &pre.top_real,
            pre.git_id,
            &pre.git_real,
            pre.common_id,
            &pre.common_real,
        ) {
            return false;
        }
        snapshot_metadata_files(&self.git_dir_fd, &self.common_dir_fd).as_ref()
            == Some(&pre.digests)
    }

    #[cfg(test)]
    pub(crate) fn git(&self, read: GitRead) -> Option<SandboxedGit> {
        let live_refused = refresh_refused(&self.refused)?;
        let snap = self.snapshot_and_verify(&live_refused)?;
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
        let live_refused = refresh_refused(refused)?;
        let pre = self.snapshot_and_verify(&live_refused)?;
        let cmd = build_sandboxed_command(self.guard, read, &pre.drivers, self, &live_refused)?;
        let rem = deadline.checked_duration_since(Instant::now())?;
        let res = run_git_capped(cmd, args, rem.min(GIT_TIMEOUT))?;
        after_run();
        if !self.verify_unchanged(&pre, &live_refused) {
            return None;
        }
        Some(res)
    }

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
    let disc = discover_repo(dir, &live_refused, guard == LazyFetchGuard::Flag)?;
    Some(PinnedRepo {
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

pub(crate) fn open_repo(dir: &RepoDir, refused: &[RefusedEntry]) -> Option<PinnedRepo> {
    open_repo_until(dir, refused, Instant::now() + GIT_STATUS_BUDGET)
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
        total = total.saturating_add(untracked_lines_pinned(repo, p, refused));
    }
    Some(total)
}

pub(crate) fn repo_status_pinned_until(
    repo: &PinnedRepo,
    refused: &[RefusedEntry],
    deadline: Instant,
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
    let count = |flag: &str| files.iter().filter(|f| f[flag] == true).count();
    Some(json!({
        "branch": branch,
        "defaultBranch": default_branch(repo, deadline),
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
    repo_status_pinned_until(&repo, refused, deadline)
}

/// A repository folder a git route names: checked as `fs/list` checks a folder and held open.
pub(crate) struct RepoDir {
    pub(crate) resolved: Resolved,
    pub(crate) fd: OwnedFd,
}

/// The repository folder a git route names: a folder inside a root, resolved as `fs/list` does.
pub(crate) fn open_repo_dir(
    raw: &str,
    roots: &Roots,
    home: Option<&Path>,
) -> Result<RepoDir, Refusal> {
    let resolved = resolve(raw, roots, home)?;
    match open_resolved(&resolved)? {
        Opened::Dir(fd) => Ok(RepoDir { resolved, fd }),
        Opened::File(..) => Err(Refusal::NotADirectory),
    }
}

pub(crate) fn repo_dir(raw: &str, roots: &Roots, home: Option<&Path>) -> Result<RepoDir, ApiError> {
    Ok(open_repo_dir(raw, roots, home)?)
}
