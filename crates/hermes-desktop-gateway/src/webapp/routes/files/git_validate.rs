use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, Dir, FileType, OFlags};

use super::fs::{fd_real_path, open_dir_walk_under, openat, read_capped, stat_id};
use super::git::RepoDir;
use super::roots::{blocked_entry, is_refused_dev_ino, same_root_prefix, RefusedEntry};

const GITFILE_MAX_BYTES: u64 = 4096;
const CONFIG_MAX_BYTES: u64 = 256 * 1024;
const MAX_GIT_META_ENTRIES: usize = 10_000;
const MAX_GIT_META_DEPTH: usize = 32;
const MAX_FILTER_DRIVERS: usize = 64;

pub(crate) struct DiscoveredRepo {
    pub(crate) top: PathBuf,
    pub(crate) top_fd: OwnedFd,
    pub(crate) git_dir: PathBuf,
    pub(crate) git_dir_fd: OwnedFd,
    pub(crate) common_dir: PathBuf,
    pub(crate) common_dir_fd: OwnedFd,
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
        || !same_root_prefix(&cur_real, &dir.resolved.root, icase)
        || blocked_entry(&cur_real, refused, None)
        || is_refused_dev_ino(stat_id(&cur_st), &dir.resolved.refused_ids)
    {
        return None;
    }
    if at_root && (stat_id(&cur_st) != root_id || cur_real != dir.resolved.root) {
        return None;
    }
    Some(cur_real)
}

/// Discovers and validates the enclosing repository in pure Rust without invoking `git`, walking
/// upward from `dir` via `openat(..., O_NOFOLLOW)` and stopping at `dir.resolved.root`.
pub(crate) fn discover_repo(
    dir: &RepoDir,
    refused: &[RefusedEntry],
    has_no_lazy_fetch: bool,
) -> Option<DiscoveredRepo> {
    let root_id = stat_id(&rustix::fs::fstat(&*dir.resolved.root_fd).ok()?);
    let max_steps = dir.resolved.rel.components().count();
    let mut cur_fd = openat(&dir.fd, OsStr::new("."), OFlags::RDONLY | OFlags::DIRECTORY).ok()?;
    for step in 0..=max_steps {
        let cur_real = check_ancestor_dir(&cur_fd, dir, root_id, step == max_steps, refused)?;
        match rustix::fs::statat(&cur_fd, ".git", AtFlags::SYMLINK_NOFOLLOW) {
            Err(rustix::io::Errno::NOENT) if step < max_steps => {
                cur_fd = openat(
                    &cur_fd,
                    OsStr::new(".."),
                    OFlags::RDONLY | OFlags::DIRECTORY,
                )
                .ok()?;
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
                );
            }
        }
    }
    None
}

fn open_dot_git_dir(
    top_fd: &OwnedFd,
    top: &Path,
    dot_git_st: &rustix::fs::Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
) -> Option<(PathBuf, OwnedFd)> {
    let candidate = top.join(".git");
    if blocked_entry(&candidate, refused, None) {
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
        || is_refused_dev_ino(stat_id(&st), &dir.resolved.refused_ids)
        || fd_real_path(&fd).as_deref() != Some(&candidate)
    {
        return None;
    }
    Some((candidate, fd))
}

fn open_dot_git_file(
    top_fd: &OwnedFd,
    top: &Path,
    dot_git_st: &rustix::fs::Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
) -> Option<(PathBuf, OwnedFd)> {
    let fd = openat(
        top_fd,
        OsStr::new(".git"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    )
    .ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if stat_id(&st) != stat_id(dot_git_st)
        || FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || st.st_size as u64 > GITFILE_MAX_BYTES
    {
        return None;
    }
    let bytes = read_capped(std::fs::File::from(fd), GITFILE_MAX_BYTES).ok()?;
    let target = parse_single_line_target(bytes.strip_prefix(b"gitdir: ")?)?;
    resolve_pinned_dir(top, target, dir, refused)
}

fn open_found_repo(
    top_fd: OwnedFd,
    top: PathBuf,
    dot_git_st: rustix::fs::Stat,
    dir: &RepoDir,
    refused: &[RefusedEntry],
    has_no_lazy_fetch: bool,
) -> Option<DiscoveredRepo> {
    let (git_dir, git_dir_fd) = match FileType::from_raw_mode(dot_git_st.st_mode) {
        FileType::Directory => open_dot_git_dir(&top_fd, &top, &dot_git_st, dir, refused)?,
        FileType::RegularFile => open_dot_git_file(&top_fd, &top, &dot_git_st, dir, refused)?,
        _ => return None,
    };
    let (common_dir, common_dir_fd) = resolve_commondir(&git_dir_fd, &git_dir, dir, refused)?;
    validate_git_metadata(&git_dir_fd, &common_dir_fd, has_no_lazy_fetch)?;
    Some(DiscoveredRepo {
        top,
        top_fd,
        git_dir,
        git_dir_fd,
        common_dir,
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

fn resolve_pinned_dir(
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
    if !same_root_prefix(&canon, &dir.resolved.root, dir.resolved.case_insensitive)
        || blocked_entry(&canon, refused, None)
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
    if fd_real_path(&fd).as_deref() != Some(&canon) {
        return None;
    }
    Some((canon, fd))
}

fn resolve_commondir(
    git_dir_fd: &OwnedFd,
    git_dir: &Path,
    dir: &RepoDir,
    refused: &[RefusedEntry],
) -> Option<(PathBuf, OwnedFd)> {
    match openat(
        git_dir_fd,
        OsStr::new("commondir"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    ) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let fd = openat(
                git_dir_fd,
                OsStr::new("."),
                OFlags::RDONLY | OFlags::DIRECTORY,
            )
            .ok()?;
            Some((git_dir.to_path_buf(), fd))
        }
        Ok(fd) => {
            let target = read_commondir_bytes(fd)?;
            resolve_pinned_dir(git_dir, &target, dir, refused)
        }
        Err(_) => None,
    }
}

pub(crate) fn read_commondir_bytes(fd: OwnedFd) -> Option<Vec<u8>> {
    let st = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || st.st_size as u64 > GITFILE_MAX_BYTES
    {
        return None;
    }
    let bytes = read_capped(std::fs::File::from(fd), GITFILE_MAX_BYTES).ok()?;
    parse_single_line_target(&bytes).map(<[u8]>::to_vec)
}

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

fn entry_kind_checked(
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

fn descend_git_subdir(
    dir_fd: BorrowedFd<'_>,
    bytes: &[u8],
    depth: usize,
    visited: &mut usize,
    alt_stage: u8,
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
    walk_git_tree(sub.as_fd(), depth + 1, visited, next_stage)
}

fn walk_git_tree(dir_fd: BorrowedFd<'_>, depth: usize, visited: &mut usize, alt_stage: u8) -> bool {
    if depth > MAX_GIT_META_DEPTH {
        return false;
    }
    let Ok(iter_fd) = openat(dir_fd, OsStr::new("."), OFlags::RDONLY | OFlags::DIRECTORY) else {
        return false;
    };
    let Ok(stream) = Dir::new(iter_fd) else {
        return false;
    };
    for entry in stream {
        let Ok(entry) = entry else { return false };
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        *visited += 1;
        if *visited > MAX_GIT_META_ENTRIES {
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
                if !descend_git_subdir(dir_fd, bytes, depth, visited, alt_stage) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

fn has_dir(dir_fd: &OwnedFd, name: &str) -> bool {
    rustix::fs::statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW)
        .is_ok_and(|st| FileType::from_raw_mode(st.st_mode) == FileType::Directory)
}

fn validate_head(git_dir_fd: &OwnedFd) -> bool {
    let Ok(fd) = openat(
        git_dir_fd,
        OsStr::new("HEAD"),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    ) else {
        return false;
    };
    let Ok(st) = rustix::fs::fstat(&fd) else {
        return false;
    };
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || st.st_size as u64 > GITFILE_MAX_BYTES
    {
        return false;
    }
    let Ok(bytes) = read_capped(std::fs::File::from(fd), GITFILE_MAX_BYTES) else {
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

fn validate_config_file(
    dir_fd: &OwnedFd,
    name: &str,
    has_no_lazy_fetch: bool,
    drivers: &mut BTreeSet<String>,
) -> Option<()> {
    let fd = match openat(
        dir_fd,
        OsStr::new(name),
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY,
    ) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Ok(fd) => fd,
        Err(_) => return None,
    };
    let st = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile
        || st.st_size as u64 > CONFIG_MAX_BYTES
    {
        return None;
    }
    let bytes = read_capped(std::fs::File::from(fd), CONFIG_MAX_BYTES).ok()?;
    validate_config_bytes(&bytes, has_no_lazy_fetch, drivers)
}

pub(crate) fn validate_config_bytes(
    bytes: &[u8],
    has_no_lazy_fetch: bool,
    drivers: &mut BTreeSet<String>,
) -> Option<()> {
    if bytes.contains(&0) {
        return None;
    }
    let mut section: Option<(Vec<u8>, Option<Vec<u8>>)> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        skip_ws_and_comments(bytes, &mut i);
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'[' {
            let parsed = parse_section_header(bytes, &mut i)?;
            if matches!(parsed.0.as_slice(), b"include" | b"includeif") {
                return None;
            }
            section = Some(parsed);
            continue;
        }
        let (sec, sub) = section.as_ref()?;
        let (key, val) = parse_config_entry(bytes, &mut i)?;
        check_config_entry(
            sec,
            sub.as_deref(),
            &key,
            val.as_deref(),
            has_no_lazy_fetch,
            drivers,
        )?;
    }
    Some(())
}

fn skip_ws_and_comments(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() {
        let b = bytes[*i];
        if b.is_ascii_whitespace() {
            *i += 1;
        } else if b == b'#' || b == b';' {
            while *i < bytes.len() && bytes[*i] != b'\n' {
                *i += 1;
            }
        } else {
            break;
        }
    }
}

fn skip_horiz_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() {
        if matches!(bytes[*i], b' ' | b'\t') {
            *i += 1;
        } else if bytes[*i] == b'\\' && *i + 1 < bytes.len() && bytes[*i + 1] == b'\n' {
            *i += 2;
        } else if bytes[*i] == b'\\' && *i + 2 < bytes.len() && &bytes[*i + 1..*i + 3] == b"\r\n" {
            *i += 3;
        } else {
            break;
        }
    }
}

fn skip_section_spaces(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t') {
        *i += 1;
    }
}

fn split_section_name(raw_sec: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
    match raw_sec.iter().position(|&b| b == b'.') {
        Some(dot) => (
            raw_sec[..dot].iter().map(u8::to_ascii_lowercase).collect(),
            Some(
                raw_sec[dot + 1..]
                    .iter()
                    .map(u8::to_ascii_lowercase)
                    .collect(),
            ),
        ),
        None => (raw_sec.iter().map(u8::to_ascii_lowercase).collect(), None),
    }
}

fn parse_section_header(bytes: &[u8], i: &mut usize) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    *i += 1;
    let start = *i;
    while *i < bytes.len()
        && (bytes[*i].is_ascii_alphanumeric() || matches!(bytes[*i], b'-' | b'.'))
    {
        *i += 1;
    }
    if *i == start {
        return None;
    }
    let (sec, mut sub) = split_section_name(&bytes[start..*i]);
    skip_section_spaces(bytes, i);
    if bytes.get(*i) == Some(&b'"') {
        if sub.is_some() {
            return None;
        }
        sub = Some(parse_quoted_subsection(bytes, i)?);
        skip_section_spaces(bytes, i);
    }
    if bytes.get(*i) != Some(&b']') {
        return None;
    }
    *i += 1;
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b'\t' | b'\r') {
        *i += 1;
    }
    if bytes
        .get(*i)
        .is_some_and(|b| !matches!(b, b'\n' | b'#' | b';'))
    {
        return None;
    }
    Some((sec, sub))
}

fn parse_quoted_subsection(bytes: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    *i += 1;
    let mut out = Vec::new();
    while *i < bytes.len() {
        match bytes[*i] {
            b'"' => {
                *i += 1;
                return Some(out);
            }
            b'\\' => {
                *i += 1;
                let esc = *bytes.get(*i)?;
                if matches!(esc, b'\n' | b'\r') {
                    return None;
                }
                out.push(esc);
                *i += 1;
            }
            b'\n' | b'\r' => return None,
            b => {
                out.push(b);
                *i += 1;
            }
        }
    }
    None
}

fn parse_config_entry(bytes: &[u8], i: &mut usize) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let start = *i;
    if !bytes.get(*i)?.is_ascii_alphabetic() {
        return None;
    }
    while *i < bytes.len() && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'-') {
        *i += 1;
    }
    let key: Vec<u8> = bytes[start..*i]
        .iter()
        .map(u8::to_ascii_lowercase)
        .collect();
    skip_horiz_ws(bytes, i);
    if *i >= bytes.len() || matches!(bytes[*i], b'\n' | b'\r' | b'#' | b';') {
        return Some((key, None));
    }
    if bytes[*i] != b'=' {
        return None;
    }
    *i += 1;
    skip_horiz_ws(bytes, i);
    Some((key, Some(parse_config_value(bytes, i)?)))
}

fn decode_value_escape(bytes: &[u8], i: &mut usize, out: &mut Vec<u8>) -> Option<()> {
    if bytes.get(*i + 1) == Some(&b'\n') {
        *i += 2;
        return Some(());
    }
    if *i + 2 < bytes.len() && &bytes[*i + 1..*i + 3] == b"\r\n" {
        *i += 3;
        return Some(());
    }
    let decoded = match *bytes.get(*i + 1)? {
        b'n' => b'\n',
        b't' => b'\t',
        b'b' => 0x08,
        esc @ (b'\\' | b'"') => esc,
        _ => return None,
    };
    out.push(decoded);
    *i += 2;
    Some(())
}

fn skip_to_eol(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && bytes[*i] != b'\n' {
        *i += 1;
    }
}

fn parse_config_value(bytes: &[u8], i: &mut usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut trimmed_len = 0usize;
    let mut in_quotes = false;
    while *i < bytes.len() {
        match bytes[*i] {
            b'\\' => {
                let before = out.len();
                decode_value_escape(bytes, i, &mut out)?;
                if out.len() > before {
                    trimmed_len = out.len();
                }
            }
            b'"' => {
                in_quotes = !in_quotes;
                trimmed_len = out.len();
                *i += 1;
            }
            b'\n' => {
                if in_quotes {
                    return None;
                }
                *i += 1;
                break;
            }
            b'#' | b';' if !in_quotes => {
                skip_to_eol(bytes, i);
                break;
            }
            b'\r' if !in_quotes && bytes.get(*i + 1) == Some(&b'\n') => {
                *i += 2;
                break;
            }
            b => {
                out.push(b);
                if in_quotes || !matches!(b, b' ' | b'\t') {
                    trimmed_len = out.len();
                }
                *i += 1;
            }
        }
    }
    (!in_quotes).then(|| {
        out.truncate(trimmed_len);
        out
    })
}

fn parse_git_bool(value: Option<&[u8]>) -> Option<bool> {
    let Some(raw) = value else {
        return Some(true);
    };
    let lower: Vec<u8> = raw.iter().map(u8::to_ascii_lowercase).collect();
    match lower.as_slice() {
        b"true" | b"yes" | b"on" => Some(true),
        b"false" | b"no" | b"off" | b"" => Some(false),
        other => std::str::from_utf8(other)
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .map(|n| n != 0),
    }
}

fn check_config_entry(
    section: &[u8],
    subsection: Option<&[u8]>,
    key: &[u8],
    value: Option<&[u8]>,
    has_no_lazy_fetch: bool,
    drivers: &mut BTreeSet<String>,
) -> Option<()> {
    if let Some(val) = value {
        let path = val.strip_prefix(b":(optional)").unwrap_or(val);
        if path.len() > 1 && path[0] == b'~' && path[1] != b'/' {
            return None;
        }
    }
    match (section, key) {
        (b"include" | b"includeif", _) => return None,
        (b"core", b"worktree" | b"excludesfile" | b"attributesfile" | b"alternaterefscommand") => {
            return None
        }
        (b"core", b"bare") if parse_git_bool(value) != Some(false) => return None,
        (b"remote", b"promisor" | b"partialclonefilter") | (b"extensions", b"partialclone")
            if !has_no_lazy_fetch =>
        {
            return None
        }
        (b"filter", b"clean" | b"smudge" | b"process" | b"required") => {
            let driver = std::str::from_utf8(subsection?).ok()?;
            let prefix = format!("filter.{driver}");
            if !drivers.contains(&prefix) && drivers.len() >= MAX_FILTER_DRIVERS {
                return None;
            }
            drivers.insert(prefix);
        }
        _ => {}
    }
    Some(())
}
