use std::ffi::{OsStr, OsString};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_core::git::{GitRead, LazyFetchGuard};
use rustix::fs::OFlags;
use serde_json::{json, Value};

use super::fs::{fd_real_path, open_dir_walk, open_resolved, openat, read_capped, Opened};
use super::git_sandbox::{build_sandboxed_command, lazy_fetch_mode, run_git_capped, SandboxedGit};
use super::git_validate::{discover_repo, read_commondir_bytes, validate_git_metadata};
use super::roots::{
    blocked_entry, blocked_with, detect_case_sensitivity, detect_refused_case_sensitivity,
    relative_under, resolve, Refusal, RefusedEntry, Resolved, Roots, SENSITIVE_DIRS,
    SENSITIVE_FILES,
};
use crate::webapp::api::ApiError;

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

fn push_refused_pathspecs(
    specs: &mut Vec<OsString>,
    top: &Path,
    refused: &[(&Path, bool)],
    top_icase: bool,
) {
    for &(r, r_icase) in refused {
        let icase = top_icase || r_icase;
        let Some(rel) = relative_under(r, top, icase) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let magic = if icase {
            ":(top,exclude,literal,icase)"
        } else {
            ":(top,exclude,literal)"
        };
        let mut spec = OsString::from(magic);
        spec.push(rel.as_os_str());
        specs.push(spec);
    }
}

fn push_sensitive_pathspecs(specs: &mut Vec<OsString>) {
    for name in SENSITIVE_FILES {
        specs.push(OsString::from(format!(
            ":(top,exclude,icase,glob)**/{name}"
        )));
    }
    for seq in SENSITIVE_DIRS {
        let joined = seq.join("/");
        specs.push(OsString::from(format!(
            ":(top,exclude,icase,glob)**/{joined}"
        )));
        specs.push(OsString::from(format!(
            ":(top,exclude,icase,glob)**/{joined}/**"
        )));
    }
}

fn build_pathspecs(top: &Path, top_icase: bool, refused: &[(&Path, bool)]) -> Vec<OsString> {
    let mut specs = vec![
        OsString::from(":(top)"),
        OsString::from(":(top,exclude,icase,glob)**/.env*"),
    ];
    push_refused_pathspecs(&mut specs, top, refused, top_icase);
    push_sensitive_pathspecs(&mut specs);
    specs
}

/// Pathspecs excluding every refused tree under `top` and every sensitive file or folder name,
/// passed after `--` so git neither reads nor reports sensitive or refused paths.
pub(crate) fn git_pathspecs_with<P: AsRef<Path>>(
    top: &Path,
    refused: &[P],
    case_insensitive: bool,
) -> Vec<OsString> {
    let pairs: Vec<(&Path, bool)> = refused
        .iter()
        .map(|r| (r.as_ref(), case_insensitive))
        .collect();
    build_pathspecs(top, case_insensitive, &pairs)
}

pub(crate) fn git_pathspecs_entries(
    top: &Path,
    top_icase: bool,
    refused: &[RefusedEntry],
) -> Vec<OsString> {
    let pairs: Vec<(&Path, bool)> = refused
        .iter()
        .map(|r| (r.path.as_path(), r.case_insensitive))
        .collect();
    build_pathspecs(top, top_icase, &pairs)
}

pub(crate) fn git_pathspecs(top: &Path, refused: &[PathBuf]) -> Vec<OsString> {
    let top_icase = open_dir_walk(top)
        .ok()
        .and_then(|fd| detect_case_sensitivity(&fd, top))
        .unwrap_or(false);
    let pairs: Vec<(&Path, bool)> = refused
        .iter()
        .map(|r| (r.as_path(), detect_refused_case_sensitivity(r)))
        .collect();
    build_pathspecs(top, top_icase, &pairs)
}

fn with_pathspecs(base: &[&str], specs: &[OsString]) -> Vec<OsString> {
    base.iter()
        .copied()
        .chain(["--"])
        .map(OsString::from)
        .chain(specs.iter().cloned())
        .collect()
}

pub(crate) fn hidden_repo_path_with<P: AsRef<Path>>(
    top: &Path,
    rel: &str,
    refused: &[P],
    case_insensitive: bool,
) -> bool {
    blocked_with(&top.join(rel), refused, case_insensitive)
}

fn hidden_repo_path_bytes(
    top: &Path,
    rel: &[u8],
    refused: &[RefusedEntry],
    top_icase: bool,
) -> bool {
    blocked_entry(
        &top.join(OsStr::from_bytes(rel)),
        refused,
        top_icase.then_some(true),
    )
}

fn split_n_spaces_tail(rec: &[u8], spaces: usize) -> &[u8] {
    let mut seen = 0usize;
    for (idx, &b) in rec.iter().enumerate() {
        if b == b' ' {
            seen += 1;
            if seen == spaces {
                return &rec[idx + 1..];
            }
        }
    }
    b""
}

fn field_token(rec: &[u8], n: usize) -> String {
    rec.split(|&b| b == b' ')
        .nth(n)
        .and_then(|s| std::str::from_utf8(s).ok())
        .unwrap_or("")
        .to_owned()
}

/// `(tag, xy, path, orig_path)` per changed file of porcelain v2 `-z` output.
pub(crate) fn walk_entries(raw: &[u8]) -> Vec<(char, String, Vec<u8>, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    let mut records = raw.split(|&b| b == b'\0');
    while let Some(rec) = records.next() {
        let Some(&tag_byte) = rec.first() else {
            continue;
        };
        match tag_byte {
            b'?' => out.push((
                '?',
                "??".to_owned(),
                rec.get(2..).unwrap_or(b"").to_vec(),
                None,
            )),
            b'u' => out.push((
                'u',
                field_token(rec, 1),
                split_n_spaces_tail(rec, 10).to_vec(),
                None,
            )),
            b'1' => out.push((
                '1',
                field_token(rec, 1),
                split_n_spaces_tail(rec, 8).to_vec(),
                None,
            )),
            b'2' => {
                let orig = records.next().map(<[u8]>::to_vec);
                out.push((
                    '2',
                    field_token(rec, 1),
                    split_n_spaces_tail(rec, 9).to_vec(),
                    orig,
                ));
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn classify(tag: char, xy: &str, path: &str) -> Value {
    let x = xy.chars().next().unwrap_or('.');
    let y = xy.chars().nth(1).unwrap_or('.');
    let tracked = tag == '1' || tag == '2';
    json!({
        "path": path,
        "staged": tracked && x != '.' && x != '?',
        "unstaged": tag == '?' || (tracked && y != '.' && y != '?'),
        "untracked": tag == '?',
        "conflicted": tag == 'u',
    })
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

fn untracked_lines_pinned(repo: &PinnedRepo, rel: &str, refused: &[RefusedEntry]) -> u64 {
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
    pub(crate) git_dir: PathBuf,
    pub(crate) git_dir_fd: OwnedFd,
    pub(crate) common_dir: PathBuf,
    pub(crate) common_dir_fd: OwnedFd,
    guard: LazyFetchGuard,
    refused: Vec<RefusedEntry>,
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

    pub(crate) fn git(&self, read: GitRead) -> Option<SandboxedGit> {
        self.git_with_refused(read, &self.refused)
    }

    fn git_with_refused(&self, read: GitRead, refused: &[RefusedEntry]) -> Option<SandboxedGit> {
        if !self.commondir_check().unwrap_or(false) {
            return None;
        }
        let has_flag = self.guard == LazyFetchGuard::Flag;
        let drivers = validate_git_metadata(&self.git_dir_fd, &self.common_dir_fd, has_flag)?;
        build_sandboxed_command(self.guard, read, &drivers, self, refused)
    }

    fn out_until<S: AsRef<OsStr>>(
        &self,
        read: GitRead,
        args: &[S],
        deadline: Instant,
        refused: &[RefusedEntry],
    ) -> Option<(bool, Vec<u8>)> {
        let rem = deadline.checked_duration_since(Instant::now())?;
        run_git_capped(
            self.git_with_refused(read, refused)?,
            args,
            rem.min(GIT_TIMEOUT),
        )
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
pub(crate) fn open_repo(dir: &RepoDir, refused: &[RefusedEntry]) -> Option<PinnedRepo> {
    let guard = lazy_fetch_mode()?;
    let disc = discover_repo(dir, refused, guard == LazyFetchGuard::Flag)?;
    Some(PinnedRepo {
        root: dir.resolved.root.clone(),
        root_fd: Arc::clone(&dir.resolved.root_fd),
        case_insensitive: dir.resolved.case_insensitive,
        top: disc.top,
        top_fd: disc.top_fd,
        git_dir: disc.git_dir,
        git_dir_fd: disc.git_dir_fd,
        common_dir: disc.common_dir,
        common_dir_fd: disc.common_dir_fd,
        guard,
        refused: refused.to_vec(),
    })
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

fn parse_branch_headers(raw: &[u8]) -> (Option<String>, bool, i64, i64, bool) {
    let (mut branch, mut detached, mut ahead, mut behind, mut has_head) =
        (None, false, 0i64, 0i64, true);
    for rec in raw.split(|&b| b == b'\0') {
        if rec == b"# branch.oid (initial)" {
            has_head = false;
        } else if let Some(head) = rec.strip_prefix(b"# branch.head ") {
            if let Ok(head) = std::str::from_utf8(head) {
                detached = head == "(detached)";
                branch = (!detached).then(|| head.to_owned());
            }
        } else if let Some(ab) = rec.strip_prefix(b"# branch.ab ") {
            if let Ok(ab) = std::str::from_utf8(ab) {
                let mut counts = ab
                    .split_whitespace()
                    .map(|t| t.get(1..).and_then(|n| n.parse().ok()).unwrap_or(0));
                ahead = counts.next().unwrap_or(0);
                behind = counts.next().unwrap_or(0);
            }
        }
    }
    (branch, detached, ahead, behind, has_head)
}

fn split_numstat_record(rec: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let mut parts = rec.splitn(3, |&b| b == b'\t');
    Some((parts.next()?, parts.next()?, parts.next()?))
}

fn parse_ascii_u64(bytes: &[u8]) -> u64 {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0)
}

fn numstat_counts_bytes(
    numstat: &[u8],
    top: &Path,
    top_icase: bool,
    refused: &[RefusedEntry],
) -> (u64, u64) {
    // `-z`: `added<TAB>removed<TAB>path` records; a rename leaves `path` empty and is
    // followed by 2 NUL-terminated path records, which must not be parsed as counts.
    let (mut added, mut removed) = (0u64, 0u64);
    let mut records = numstat.split(|&b| b == b'\0');
    while let Some(record) = records.next() {
        let Some((a, r, path)) = split_numstat_record(record) else {
            continue;
        };
        let paths = if path.is_empty() {
            [records.next().unwrap_or(b""), records.next().unwrap_or(b"")]
        } else {
            [path, path]
        };
        if paths.iter().any(|p| {
            hidden_repo_path_bytes(top, p, refused, top_icase) || std::str::from_utf8(p).is_err()
        }) {
            continue;
        }
        added = added.saturating_add(parse_ascii_u64(a));
        removed = removed.saturating_add(parse_ascii_u64(r));
    }
    (added, removed)
}

pub(crate) fn numstat_counts<P: AsRef<Path>>(
    numstat: &str,
    top: &Path,
    refused: &[P],
) -> (u64, u64) {
    let entries: Vec<RefusedEntry> = refused
        .iter()
        .map(|p| RefusedEntry::from_existing(p.as_ref().to_path_buf()))
        .collect();
    numstat_counts_bytes(numstat.as_bytes(), top, false, &entries)
}

fn filter_status_entries(
    raw: &[u8],
    top: &Path,
    top_icase: bool,
    refused: &[RefusedEntry],
) -> Vec<(char, String, String)> {
    walk_entries(raw)
        .into_iter()
        .filter(|(_, _, p, orig)| {
            !hidden_repo_path_bytes(top, p, refused, top_icase)
                && !orig
                    .as_deref()
                    .is_some_and(|o| hidden_repo_path_bytes(top, o, refused, top_icase))
        })
        .filter_map(|(t, xy, p, orig)| {
            let path = std::str::from_utf8(&p).ok()?.to_owned();
            if let Some(o) = orig {
                std::str::from_utf8(&o).ok()?;
            }
            Some((t, xy, path))
        })
        .collect()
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

/// Upstream's `repo_status` on an already-pinned repository: refused and sensitive paths are
/// excluded at git execution and filtered defensively from parsed output. Fails closed (`None`)
/// if `git diff` fails or times out on a repository with commits.
pub(crate) fn repo_status_pinned(repo: &PinnedRepo, refused: &[RefusedEntry]) -> Option<Value> {
    let deadline = Instant::now() + GIT_STATUS_BUDGET;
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
    let (mut added, removed) = diff_counts_if_head(repo, &specs, has_head, deadline, refused)?;
    let untracked_added = entries
        .iter()
        .filter(|(t, ..)| *t == '?')
        .take(UNTRACKED_SCAN_CAP)
        .fold(0u64, |acc, (_, _, p)| {
            acc.saturating_add(untracked_lines_pinned(repo, p, refused))
        });
    added = added.saturating_add(untracked_added);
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

/// Upstream's `repo_status`: `None` for a folder outside any repository.
pub(crate) fn repo_status(dir: &RepoDir, refused: &[RefusedEntry]) -> Option<Value> {
    let repo = open_repo(dir, refused)?;
    repo_status_pinned(&repo, refused)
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
