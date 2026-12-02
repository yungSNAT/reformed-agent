use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
#[cfg(test)]
use std::path::Component;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use rustix::fs::{AtFlags, FileType, OFlags, Stat};
use sha2::{Digest, Sha256};

#[cfg(test)]
use super::fs::open_dir_walk;
use super::fs::{
    fd_real_path, open_dir_walk_under, open_resolved, openat, read_capped, stat_id, Opened,
};
use super::git_config::CONFIG_MAX_BYTES;
use super::git_walk::validate_git_metadata_until;
use super::roots::{
    blocked_entry, is_refused_dev_ino, relative_under_pinned, resolve, DevIno, Refusal,
    RefusedEntry, Resolved, Roots,
};
#[cfg(test)]
use super::roots::{blocked_with, relative_under};
use crate::webapp::api::ApiError;

pub(crate) const GITFILE_MAX_BYTES: u64 = 4096;
pub(crate) const UNTRACKED_LINE_MAX_BYTES: u64 = 1024 * 1024;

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

pub(crate) struct DiscoveredRepo {
    pub(crate) top: PathBuf,
    pub(crate) top_fd: OwnedFd,
    pub(crate) git_dir_fd: OwnedFd,
    pub(crate) common_dir_fd: OwnedFd,
}

pub(crate) fn read_regular_fd(
    fd: OwnedFd,
    expected_st: Option<&Stat>,
    refused_ids: &[DevIno],
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let st = rustix::fs::fstat(&fd).ok()?;
    if expected_st.is_some_and(|exp| stat_id(&st) != stat_id(exp))
        || FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || is_refused_dev_ino(stat_id(&st), refused_ids)
        || st.st_size as u64 > max_bytes
    {
        return None;
    }
    read_capped(std::fs::File::from(fd), max_bytes).ok()
}

fn check_ancestor_dir(
    cur_fd: &OwnedFd,
    dir: &RepoDir,
    root_id: super::roots::DevIno,
    at_root: bool,
    refused: &[RefusedEntry],
) -> Option<PathBuf> {
    let cur_real = fd_real_path(cur_fd)?;
    let cur_st = rustix::fs::fstat(cur_fd).ok()?;
    let icase = dir.resolved.case_insensitive;
    if cur_st.st_nlink == 0
        || relative_under_pinned(&cur_real, &dir.resolved.root, &*dir.resolved.root_fd).is_none()
        || blocked_entry(&cur_real, refused, icase.then_some(true))
        || is_refused_dev_ino(stat_id(&cur_st), &dir.resolved.refused_ids)
    {
        return None;
    }
    if at_root && (stat_id(&cur_st) != root_id || cur_real != dir.resolved.root) {
        return None;
    }
    Some(cur_real)
}

#[cfg(target_os = "linux")]
pub(crate) type MountSnapshot = Option<Vec<super::git_mount::MountInfo>>;
#[cfg(not(target_os = "linux"))]
pub(crate) type MountSnapshot = ();

pub(crate) fn load_mount_snapshot(refused: &[RefusedEntry]) -> MountSnapshot {
    #[cfg(target_os = "linux")]
    {
        (!refused.is_empty())
            .then(super::git_mount::read_self_mountinfo)
            .flatten()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = refused;
    }
}

pub(crate) fn path_overlaps_refused_mount(
    path: &Path,
    is_dir: bool,
    refused: &[RefusedEntry],
    mounts: &MountSnapshot,
) -> bool {
    #[cfg(target_os = "linux")]
    {
        super::git_mount::mount_overlaps_refused(path, is_dir, refused, mounts.as_deref())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (path, is_dir, refused, mounts);
        false
    }
}

/// Discovers and validates the enclosing repository in pure Rust without invoking `git`, walking
/// upward from `dir` via `openat(..., O_NOFOLLOW)` and stopping at `dir.resolved.root`.
#[cfg(test)]
pub(crate) fn discover_repo(
    dir: &RepoDir,
    refused: &[RefusedEntry],
    has_no_lazy_fetch: bool,
) -> Option<DiscoveredRepo> {
    discover_repo_until(
        dir,
        refused,
        has_no_lazy_fetch,
        Instant::now() + Duration::from_secs(10),
    )
}

pub(crate) fn discover_repo_until(
    dir: &RepoDir,
    refused: &[RefusedEntry],
    has_no_lazy_fetch: bool,
    deadline: Instant,
) -> Option<DiscoveredRepo> {
    let mounts = load_mount_snapshot(refused);
    discover_repo_with_mounts(dir, refused, has_no_lazy_fetch, deadline, &mounts)
}

pub(crate) fn discover_repo_with_mounts(
    dir: &RepoDir,
    refused: &[RefusedEntry],
    has_no_lazy_fetch: bool,
    deadline: Instant,
    mounts: &MountSnapshot,
) -> Option<DiscoveredRepo> {
    let root_id = stat_id(&rustix::fs::fstat(&*dir.resolved.root_fd).ok()?);
    let max_steps = dir.resolved.rel.components().count();
    let mut cur_fd = openat(&dir.fd, OsStr::new("."), OFlags::RDONLY | OFlags::DIRECTORY).ok()?;
    let mut step = 0usize;
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        let cur_real = check_ancestor_dir(&cur_fd, dir, root_id, step == max_steps, refused)?;
        match rustix::fs::statat(&cur_fd, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) if step < max_steps => {
                cur_fd = openat(
                    &cur_fd,
                    OsStr::new(".."),
                    OFlags::RDONLY | OFlags::DIRECTORY,
                )
                .ok()?;
                step += 1;
            }
            Err(_) => return None,
            Ok(dot_git_st) => {
                return open_found_repo(
                    cur_fd,
                    cur_real,
                    dot_git_st,
                    dir,
                    refused,
                    has_no_lazy_fetch,
                    deadline,
                    mounts,
                );
            }
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn open_dot_git_dir(
    top_fd: &OwnedFd,
    top: &Path,
    dot_git_st: &Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
    refused_ids: &[DevIno],
) -> Option<(PathBuf, OwnedFd)> {
    let candidate = top.join(".git");
    if blocked_entry(
        &candidate,
        refused,
        dir.resolved.case_insensitive.then_some(true),
    ) {
        return None;
    }
    let fd = openat(
        top_fd,
        OsStr::new(".git"),
        OFlags::RDONLY | OFlags::DIRECTORY,
    )
    .ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if stat_id(&st) != stat_id(dot_git_st)
        || is_refused_dev_ino(stat_id(&st), refused_ids)
        || fd_real_path(&fd).as_deref() != Some(&candidate)
    {
        return None;
    }
    Some((candidate, fd))
}

fn open_dot_git_file(
    top_fd: &OwnedFd,
    top: &Path,
    dot_git_st: &Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
    refused_ids: &[DevIno],
) -> Option<(PathBuf, OwnedFd)> {
    let fd = openat(
        top_fd,
        OsStr::new(".git"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    )
    .ok()?;
    let bytes = read_regular_fd(fd, Some(dot_git_st), refused_ids, GITFILE_MAX_BYTES)?;
    let target = parse_single_line_target(bytes.strip_prefix(b"gitdir: ")?)?;
    resolve_pinned_dir(top, target, dir, refused)
}

fn open_dot_git_entry(
    top_fd: &OwnedFd,
    top: &Path,
    dot_git_st: &Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
    refused_ids: &[DevIno],
    mounts: &MountSnapshot,
) -> Option<(PathBuf, OwnedFd)> {
    let dot_git_is_dir = match FileType::from_raw_mode(dot_git_st.st_mode) {
        FileType::Directory => true,
        FileType::RegularFile => false,
        _ => return None,
    };
    if path_overlaps_refused_mount(top, true, refused, mounts)
        || path_overlaps_refused_mount(&top.join(".git"), dot_git_is_dir, refused, mounts)
    {
        return None;
    }
    if dot_git_is_dir {
        open_dot_git_dir(top_fd, top, dot_git_st, dir, refused, refused_ids)
    } else {
        open_dot_git_file(top_fd, top, dot_git_st, dir, refused, refused_ids)
    }
}

#[allow(clippy::too_many_arguments)]
fn open_found_repo(
    top_fd: OwnedFd,
    top: PathBuf,
    dot_git_st: Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
    has_no_lazy_fetch: bool,
    deadline: Instant,
    mounts: &MountSnapshot,
) -> Option<DiscoveredRepo> {
    let mut refused_ids: Vec<DevIno> = dir.resolved.refused_ids.iter().copied().collect();
    refused_ids.extend(refused.iter().filter_map(|r| r.dev_ino));
    if is_refused_dev_ino(stat_id(&dot_git_st), &refused_ids) {
        return None;
    }
    let (git_dir, git_dir_fd) = open_dot_git_entry(
        &top_fd,
        &top,
        &dot_git_st,
        dir,
        refused,
        &refused_ids,
        mounts,
    )?;
    if path_overlaps_refused_mount(&git_dir, true, refused, mounts) {
        return None;
    }
    let (common_dir, common_dir_fd) =
        resolve_commondir(&git_dir_fd, &git_dir, dir, refused, &refused_ids)?;
    if path_overlaps_refused_mount(&common_dir, true, refused, mounts) {
        return None;
    }
    validate_git_metadata_until(
        &git_dir_fd,
        &common_dir_fd,
        has_no_lazy_fetch,
        &refused_ids,
        deadline,
    )?;
    Some(DiscoveredRepo {
        top,
        top_fd,
        git_dir_fd,
        common_dir_fd,
    })
}

fn parse_single_line_target(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = raw
        .strip_suffix(b"\r\n")
        .or_else(|| raw.strip_suffix(b"\n"))
        .unwrap_or(raw);
    if trimmed.is_empty()
        || trimmed.iter().all(|b| b.is_ascii_whitespace())
        || trimmed.iter().any(|b| matches!(b, b'\0' | b'\n' | b'\r'))
    {
        return None;
    }
    Some(trimmed)
}

pub(crate) fn resolve_pinned_dir(
    base_dir: &Path,
    raw_target: &[u8],
    dir: &RepoDir,
    refused: &[RefusedEntry],
) -> Option<(PathBuf, OwnedFd)> {
    let target_os = OsStr::from_bytes(raw_target);
    let candidate = if Path::new(target_os).is_relative() {
        base_dir.join(target_os)
    } else {
        PathBuf::from(target_os)
    };
    let canon = std::fs::canonicalize(&candidate).ok()?;
    if relative_under_pinned(&canon, &dir.resolved.root, &*dir.resolved.root_fd).is_none()
        || blocked_entry(
            &canon,
            refused,
            dir.resolved.case_insensitive.then_some(true),
        )
    {
        return None;
    }
    let fd = open_dir_walk_under(
        &*dir.resolved.root_fd,
        &dir.resolved.root,
        dir.resolved.case_insensitive,
        &canon,
        refused,
    )?;
    Some((canon, fd))
}

fn resolve_commondir(
    git_dir_fd: &OwnedFd,
    git_dir: &Path,
    dir: &RepoDir,
    refused: &[RefusedEntry],
    refused_ids: &[DevIno],
) -> Option<(PathBuf, OwnedFd)> {
    match openat(
        git_dir_fd,
        OsStr::new("commondir"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    ) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => openat(
            git_dir_fd,
            OsStr::new("."),
            OFlags::RDONLY | OFlags::DIRECTORY,
        )
        .ok()
        .map(|fd| (git_dir.to_path_buf(), fd)),
        Ok(fd) => {
            let target = read_commondir_bytes(fd, refused_ids)?;
            resolve_pinned_dir(git_dir, &target, dir, refused)
        }
        Err(_) => None,
    }
}

pub(crate) fn read_commondir_bytes(fd: OwnedFd, refused_ids: &[DevIno]) -> Option<Vec<u8>> {
    let bytes = read_regular_fd(fd, None, refused_ids, GITFILE_MAX_BYTES)?;
    parse_single_line_target(&bytes).map(<[u8]>::to_vec)
}

pub(crate) type MetaDigest = Option<(DevIno, [u8; 32])>;

fn hash_metadata_file(
    dir_fd: &OwnedFd,
    name: &str,
    refused_ids: &[DevIno],
    max_bytes: u64,
) -> Option<MetaDigest> {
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
    let bytes = read_regular_fd(fd, Some(&st), refused_ids, max_bytes)?;
    Some(Some((stat_id(&st), Sha256::digest(&bytes).into())))
}

pub(crate) fn snapshot_metadata_until(
    git_dir_fd: &OwnedFd,
    common_dir_fd: &OwnedFd,
    refused_ids: &[DevIno],
    deadline: Instant,
) -> Option<[MetaDigest; 4]> {
    if Instant::now() >= deadline {
        return None;
    }
    let out = [
        hash_metadata_file(git_dir_fd, "HEAD", refused_ids, GITFILE_MAX_BYTES)?,
        hash_metadata_file(git_dir_fd, "commondir", refused_ids, GITFILE_MAX_BYTES)?,
        hash_metadata_file(common_dir_fd, "config", refused_ids, CONFIG_MAX_BYTES)?,
        hash_metadata_file(git_dir_fd, "config.worktree", refused_ids, CONFIG_MAX_BYTES)?,
    ];
    (Instant::now() < deadline).then_some(out)
}

#[cfg(test)]
pub(crate) fn snapshot_metadata_files(
    git_dir_fd: &OwnedFd,
    common_dir_fd: &OwnedFd,
) -> Option<[MetaDigest; 4]> {
    snapshot_metadata_until(
        git_dir_fd,
        common_dir_fd,
        &[],
        Instant::now() + Duration::from_secs(10),
    )
}

pub(crate) fn count_file_lines(resolved: &Resolved) -> u64 {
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
        refused: Arc::new(Vec::new()),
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
