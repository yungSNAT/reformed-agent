use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;

use rustix::fs::{AtFlags, Dir, FileType, OFlags};

use super::fs::{openat, stat_id};
use super::git_config::validate_config_file;
use super::git_validate::{read_regular_fd, GITFILE_MAX_BYTES};

pub(crate) const MAX_GIT_META_ENTRIES: usize = 10_000;
pub(crate) const MAX_GIT_META_DEPTH: usize = 32;

/// Validates `git_dir_fd` and `common_dir_fd` before spawning `git`: bounded traversal rejecting
/// any symlink or special file, rejecting `objects/info/{alternates,http-alternates}`, validating
/// `HEAD`, and parsing `config` / `config.worktree` in pure Rust. Returns discovered `filter.*`
/// driver prefixes to disable at `git` execution.
pub(crate) fn validate_git_metadata(
    git_dir_fd: &OwnedFd,
    common_dir_fd: &OwnedFd,
    has_no_lazy_fetch: bool,
) -> Option<BTreeSet<String>> {
    let mut visited = 0usize;
    if !walk_git_tree(git_dir_fd.as_fd(), 0, &mut visited, 0) {
        return None;
    }
    let git_st = rustix::fs::fstat(git_dir_fd).ok()?;
    let common_st = rustix::fs::fstat(common_dir_fd).ok()?;
    if stat_id(&git_st) != stat_id(&common_st)
        && !walk_git_tree(common_dir_fd.as_fd(), 0, &mut visited, 0)
    {
        return None;
    }
    if !validate_head(git_dir_fd)
        || !has_dir(common_dir_fd, "objects")
        || !(has_dir(common_dir_fd, "refs") || has_dir(common_dir_fd, "reftable"))
    {
        return None;
    }
    let mut drivers = BTreeSet::new();
    validate_config_file(common_dir_fd, "config", has_no_lazy_fetch, &mut drivers)?;
    validate_config_file(
        git_dir_fd,
        "config.worktree",
        has_no_lazy_fetch,
        &mut drivers,
    )?;
    Some(drivers)
}

pub(crate) fn entry_kind_checked(
    dir_fd: BorrowedFd<'_>,
    name: &std::ffi::CStr,
    kind: FileType,
    alt_stage: u8,
) -> Option<FileType> {
    let bytes = name.to_bytes();
    if kind == FileType::Symlink {
        return None;
    }
    if alt_stage == 2
        && (bytes.eq_ignore_ascii_case(b"alternates")
            || bytes.eq_ignore_ascii_case(b"http-alternates"))
    {
        return None;
    }
    if kind == FileType::Unknown {
        let st = rustix::fs::statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        return Some(FileType::from_raw_mode(st.st_mode));
    }
    Some(kind)
}

pub(crate) fn descend_git_subdir(
    dir_fd: BorrowedFd<'_>,
    bytes: &[u8],
    depth: usize,
    visited: &mut usize,
    alt_stage: u8,
    max_entries: usize,
) -> bool {
    let next_stage = match alt_stage {
        0 if depth == 0 && bytes.eq_ignore_ascii_case(b"objects") => 1,
        1 if bytes.eq_ignore_ascii_case(b"info") => 2,
        _ => 0,
    };
    let Ok(sub) = openat(
        dir_fd,
        OsStr::from_bytes(bytes),
        OFlags::RDONLY | OFlags::DIRECTORY,
    ) else {
        return false;
    };
    walk_git_tree_bounded(sub.as_fd(), depth + 1, visited, next_stage, max_entries)
}

pub(crate) fn walk_git_tree_bounded(
    dir_fd: BorrowedFd<'_>,
    depth: usize,
    visited: &mut usize,
    alt_stage: u8,
    max_entries: usize,
) -> bool {
    if depth > MAX_GIT_META_DEPTH {
        return false;
    }
    let Ok(stream) = openat(dir_fd, OsStr::new("."), OFlags::RDONLY | OFlags::DIRECTORY)
        .and_then(|fd| Dir::new(fd).map_err(std::io::Error::from))
    else {
        return false;
    };
    for entry in stream {
        let Ok(entry) = entry else { return false };
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        *visited += 1;
        if *visited > max_entries {
            return false;
        }
        let Some(kind) =
            entry_kind_checked(dir_fd, entry.file_name(), entry.file_type(), alt_stage)
        else {
            return false;
        };
        match kind {
            FileType::RegularFile => {}
            FileType::Directory => {
                if !descend_git_subdir(dir_fd, bytes, depth, visited, alt_stage, max_entries) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn walk_git_tree(dir_fd: BorrowedFd<'_>, depth: usize, visited: &mut usize, alt_stage: u8) -> bool {
    walk_git_tree_bounded(dir_fd, depth, visited, alt_stage, MAX_GIT_META_ENTRIES)
}

fn has_dir(dir_fd: &OwnedFd, name: &str) -> bool {
    rustix::fs::statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Directory)
}

pub(crate) fn validate_head(git_dir_fd: &OwnedFd) -> bool {
    let Ok(fd) = openat(
        git_dir_fd,
        OsStr::new("HEAD"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    ) else {
        return false;
    };
    let Some(bytes) = read_regular_fd(fd, None, GITFILE_MAX_BYTES) else {
        return false;
    };
    let first = bytes.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let line = first.strip_suffix(b"\r").unwrap_or(first);
    if let Some(after_ref) = line.strip_prefix(b"ref:") {
        let target = after_ref.trim_ascii_start();
        return target.starts_with(b"refs/")
            && !target.iter().any(|b| matches!(b, b'\0' | b'\n' | b'\r'));
    }
    matches!(line.len(), 40 | 64) && line.iter().all(u8::is_ascii_hexdigit)
}
