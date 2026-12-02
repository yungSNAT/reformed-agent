use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::extract::ConnectInfo;
use axum::http::{Extensions, StatusCode};
use rustix::fs::{AtFlags, FileType, Stat, CWD};

use super::fs::{fd_real_path, open_dir_walk};
use crate::webapp::api::{ApiError, Caller};

pub(crate) type DevIno = (i128, i128);

pub(crate) fn stat_id(st: &Stat) -> DevIno {
    (i128::from(st.st_dev), i128::from(st.st_ino))
}

/// Credential file names, matched case-insensitively wherever they sit (upstream's managed-file
/// list and home credential files, plus this gateway's own secret stores).
pub(crate) const SENSITIVE_FILES: [&str; 32] = [
    "auth.json",
    "auth.lock",
    "credentials",
    "config.yaml",
    ".anthropic_oauth.json",
    "google_token.json",
    "google_client_secret.json",
    "google_oauth_pending.json",
    "google_oauth.json",
    "webhook_subscriptions.json",
    ".op.env",
    "vault.key",
    "vault.json.enc",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".pgpass",
    ".dockercfg",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
    "gateway-connections.json",
    "gateway-connection-tokens.json",
    "session-token",
    "cookies",
    "cookies.sqlite",
    "logins.json",
    "key3.db",
    "key4.db",
    "login data",
];

/// Credential folders, matched as consecutive lower-case path components anywhere: browser
/// profiles (cookies, saved passwords), password stores and keyrings among them.
pub(crate) const SENSITIVE_DIRS: [&[&str]; 27] = [
    &[".ssh"],
    &[".aws"],
    &[".gnupg"],
    &[".kube"],
    &[".docker"],
    &[".azure"],
    &[".config", "gh"],
    &[".config", "gcloud"],
    &["mcp-tokens"],
    &["whatsapp", "session"],
    &[".mozilla"],
    &[".password-store"],
    &[".local", "share", "keyrings"],
    &[".config", "google-chrome"],
    &[".config", "chromium"],
    &[".config", "bravesoftware"],
    &[".config", "microsoft-edge"],
    &[".config", "vivaldi"],
    &[".config", "opera"],
    &["library", "cookies"],
    &["library", "keychains"],
    &["library", "safari"],
    &["library", "application support", "google"],
    &["library", "application support", "chromium"],
    &["library", "application support", "bravesoftware"],
    &["library", "application support", "microsoft edge"],
    &["library", "application support", "firefox"],
];

pub(crate) fn sensitive(path: &Path) -> bool {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let Some(name) = parts.last() else {
        return false;
    };
    if name.starts_with(".env") || SENSITIVE_FILES.contains(&name.as_str()) {
        return true;
    }
    SENSITIVE_DIRS.iter().any(|seq| {
        parts
            .windows(seq.len())
            .any(|w| w.iter().zip(seq.iter()).all(|(a, b)| a == b))
    })
}

#[derive(Debug, PartialEq)]
pub(crate) enum Refusal {
    BadPath(&'static str),
    Outside,
    Sensitive,
    NotFound,
    NotADirectory,
    NotAFile,
    Denied,
    TooLarge,
}

impl From<Refusal> for ApiError {
    fn from(r: Refusal) -> Self {
        let (status, text) = match r {
            Refusal::BadPath(why) => (StatusCode::BAD_REQUEST, why),
            Refusal::Outside => (
                StatusCode::FORBIDDEN,
                "Outside the folders this Webapp may read",
            ),
            Refusal::Sensitive => (
                StatusCode::FORBIDDEN,
                "Access to sensitive files is not allowed",
            ),
            Refusal::NotFound => (StatusCode::NOT_FOUND, "Path not found"),
            Refusal::NotADirectory => (StatusCode::BAD_REQUEST, "Path is not a folder"),
            Refusal::NotAFile => (StatusCode::BAD_REQUEST, "Only regular files can be read"),
            Refusal::Denied => (StatusCode::FORBIDDEN, "Permission denied"),
            Refusal::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "File too large"),
        };
        ApiError(status, text.to_owned())
    }
}

fn eq_os_icase(a: &OsStr, b: &OsStr) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) if a.is_ascii() && b.is_ascii() => a.eq_ignore_ascii_case(b),
        (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => a.as_bytes().eq_ignore_ascii_case(b.as_bytes()),
    }
}

pub(crate) fn same_root_prefix(path: &Path, prefix: &Path, case_insensitive: bool) -> bool {
    if !case_insensitive {
        return path.starts_with(prefix);
    }
    let mut path_comps = path.components();
    for pref_comp in prefix.components() {
        let Some(path_comp) = path_comps.next() else {
            return false;
        };
        let same = match (path_comp, pref_comp) {
            (Component::Normal(a), Component::Normal(b)) => eq_os_icase(a, b),
            (a, b) => a == b,
        };
        if !same {
            return false;
        }
    }
    true
}

pub(crate) fn relative_under(path: &Path, root: &Path, case_insensitive: bool) -> Option<PathBuf> {
    if !case_insensitive {
        return path.strip_prefix(root).ok().map(Path::to_path_buf);
    }
    if !same_root_prefix(path, root, true) {
        return None;
    }
    Some(path.components().skip(root.components().count()).collect())
}

#[cfg(target_os = "linux")]
fn toggle_ascii_case(name: &OsStr) -> Option<OsString> {
    let mut changed = false;
    let toggled: Vec<u8> = name
        .as_bytes()
        .iter()
        .map(|&b| {
            if b.is_ascii_lowercase() {
                changed = true;
                b.to_ascii_uppercase()
            } else if b.is_ascii_uppercase() {
                changed = true;
                b.to_ascii_lowercase()
            } else {
                b
            }
        })
        .collect();
    changed.then(|| OsStr::from_bytes(&toggled).to_os_string())
}

#[cfg(target_os = "linux")]
fn probe_parent_case(path: &Path, self_id: DevIno) -> Option<bool> {
    let parent = path.parent()?;
    let alt = toggle_ascii_case(path.file_name()?)?;
    let parent_fd = open_dir_walk(parent).ok()?;
    let parent_st = rustix::fs::fstat(&parent_fd).ok()?;
    if i128::from(parent_st.st_dev) != self_id.0 {
        return None;
    }
    match rustix::fs::statat(&parent_fd, &alt, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st_alt) => Some(stat_id(&st_alt) == self_id),
        Err(rustix::io::Errno::NOENT) => Some(false),
        Err(_) => None,
    }
}

#[cfg(target_os = "linux")]
fn probe_child_case(fd: std::os::fd::BorrowedFd<'_>, self_id: DevIno) -> Option<bool> {
    use rustix::fs::{Dir, OFlags};
    let iter_fd =
        super::fs::openat(fd, OsStr::new("."), OFlags::RDONLY | OFlags::DIRECTORY).ok()?;
    let mut dir = Dir::new(iter_fd).ok()?;
    for entry in (&mut dir).take(256) {
        let Ok(entry) = entry else { return None };
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let orig = OsStr::from_bytes(bytes);
        let Some(alt) = toggle_ascii_case(orig) else {
            continue;
        };
        let orig_st = rustix::fs::statat(fd, orig, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        if i128::from(orig_st.st_dev) != self_id.0 {
            continue;
        }
        return match rustix::fs::statat(fd, &alt, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(alt_st) => Some(stat_id(&alt_st) == stat_id(&orig_st)),
            Err(rustix::io::Errno::NOENT) => Some(false),
            Err(_) => None,
        };
    }
    None
}

/// Detects whether `fd`'s mount is case-insensitive (`Some(true)`), case-sensitive (`Some(false)`),
/// or indeterminate (`None`, where callers choose the fail-closed conservative side).
pub(crate) fn detect_case_sensitivity(fd: impl AsFd, path: &Path) -> Option<bool> {
    #[cfg(target_vendor = "apple")]
    {
        use std::os::fd::AsRawFd;
        let _ = path;
        // SAFETY: `fd` is an open file descriptor and `_PC_CASE_SENSITIVE` is a valid query.
        match unsafe { libc::fpathconf(fd.as_fd().as_raw_fd(), libc::_PC_CASE_SENSITIVE) } {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }
    #[cfg(target_os = "linux")]
    {
        let st = rustix::fs::fstat(fd.as_fd()).ok()?;
        let self_id = stat_id(&st);
        probe_parent_case(path, self_id).or_else(|| probe_child_case(fd.as_fd(), self_id))
    }
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    {
        let _ = (fd, path);
        None
    }
}

pub(crate) fn detect_refused_case_sensitivity(path: &Path) -> bool {
    let Ok(fd) = open_dir_walk(path) else {
        return true;
    };
    detect_case_sensitivity(&fd, path).unwrap_or(true)
}

/// An approved root directory, validated once and held open by descriptor.
#[derive(Clone, Debug)]
pub(crate) struct PinnedRoot {
    pub(crate) path: PathBuf,
    pub(crate) fd: Arc<OwnedFd>,
    pub(crate) case_insensitive: bool,
}

/// A refused directory or prefix: normalized path, optional `(st_dev, st_ino)` for existing
/// directories, and mount-level case sensitivity (defaulting to `true` when indeterminate).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RefusedEntry {
    pub(crate) path: PathBuf,
    pub(crate) dev_ino: Option<DevIno>,
    pub(crate) case_insensitive: bool,
}

impl RefusedEntry {
    pub(crate) fn from_existing(path: PathBuf) -> Self {
        if let Ok(fd) = open_dir_walk(&path) {
            if let Ok(st) = rustix::fs::fstat(&fd) {
                let case_insensitive = detect_case_sensitivity(&fd, &path).unwrap_or(true);
                return RefusedEntry {
                    path,
                    dev_ino: Some(stat_id(&st)),
                    case_insensitive,
                };
            }
        }
        RefusedEntry {
            path,
            dev_ino: None,
            case_insensitive: true,
        }
    }
}

impl AsRef<Path> for RefusedEntry {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

pub(crate) fn is_refused_dev_ino(id: DevIno, refused_ids: &[DevIno]) -> bool {
    refused_ids.contains(&id)
}

pub(crate) fn is_refused_entry(
    path: &Path,
    refused: &[RefusedEntry],
    case_override: Option<bool>,
) -> bool {
    refused
        .iter()
        .any(|r| same_root_prefix(path, &r.path, case_override.unwrap_or(r.case_insensitive)))
}

pub(crate) fn blocked_with<P: AsRef<Path>>(
    path: &Path,
    refused: &[P],
    case_insensitive: bool,
) -> bool {
    sensitive(path)
        || refused
            .iter()
            .any(|r| same_root_prefix(path, r.as_ref(), case_insensitive))
}

pub(crate) fn blocked_entry(
    path: &Path,
    refused: &[RefusedEntry],
    case_override: Option<bool>,
) -> bool {
    sensitive(path) || is_refused_entry(path, refused, case_override)
}

fn any_ancestor_refused_id(path: &Path, stop_at: Option<&Path>, refused: &[RefusedEntry]) -> bool {
    let ids: Vec<DevIno> = refused.iter().filter_map(|r| r.dev_ino).collect();
    if ids.is_empty() {
        return false;
    }
    for anc in path.ancestors() {
        if let Ok(st) = rustix::fs::statat(CWD, anc, AtFlags::SYMLINK_NOFOLLOW) {
            if is_refused_dev_ino(stat_id(&st), &ids) {
                return true;
            }
        }
        if stop_at.is_some_and(|stop| anc == stop) {
            break;
        }
    }
    false
}

fn fold_dots(path: &Path) -> PathBuf {
    let mut folded = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                folded.pop();
            }
            other => folded.push(other),
        }
    }
    folded
}

fn push_reversed_components(pending: &mut Vec<OsString>, path: &Path) {
    pending.extend(
        path.components()
            .rev()
            .filter(|c| !matches!(c, Component::RootDir | Component::CurDir))
            .map(|c| c.as_os_str().to_os_string()),
    );
}

enum TraceOutcome {
    Exact(PathBuf),
    Ambiguous(PathBuf),
}

fn follow_trace_link(
    cur: &mut PathBuf,
    last_existing_dir: &mut PathBuf,
    saw_missing: &mut bool,
    pending: &mut Vec<OsString>,
    hops: &mut usize,
    target: &Path,
) -> bool {
    *hops += 1;
    if *hops > MAX_LINK_HOPS {
        return false;
    }
    if target.is_absolute() {
        *cur = PathBuf::from("/");
        *last_existing_dir = PathBuf::from("/");
        *saw_missing = false;
    } else {
        cur.pop();
    }
    push_reversed_components(pending, target);
    true
}

fn trace_components(requested: &Path) -> TraceOutcome {
    let mut cur = PathBuf::from("/");
    let mut last_existing_dir = PathBuf::from("/");
    let mut saw_missing = false;
    let mut pending = Vec::new();
    push_reversed_components(&mut pending, requested);
    let mut hops = 0usize;
    while let Some(part) = pending.pop() {
        if part.as_os_str() == ".." {
            if !std::fs::symlink_metadata(&cur).is_ok_and(|m| m.is_dir()) {
                return TraceOutcome::Ambiguous(last_existing_dir);
            }
            cur.pop();
            if !saw_missing {
                last_existing_dir = cur.clone();
            }
            continue;
        }
        cur.push(&part);
        if let Ok(target) = std::fs::read_link(&cur) {
            if !follow_trace_link(
                &mut cur,
                &mut last_existing_dir,
                &mut saw_missing,
                &mut pending,
                &mut hops,
                &target,
            ) {
                return TraceOutcome::Ambiguous(last_existing_dir);
            }
        } else if !saw_missing {
            match std::fs::canonicalize(&cur) {
                Ok(real) => {
                    cur = real;
                    if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.is_dir()) {
                        last_existing_dir = cur.clone();
                    } else {
                        saw_missing = true;
                    }
                }
                Err(_) => saw_missing = true,
            }
        }
    }
    TraceOutcome::Exact(cur)
}

enum NormalizedRefused {
    Entry(RefusedEntry),
    RefuseAll,
}

fn normalize_refused(path: &Path) -> NormalizedRefused {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return NormalizedRefused::Entry(RefusedEntry::from_existing(canon));
    }
    if path.is_absolute() {
        return match trace_components(path) {
            TraceOutcome::Exact(traced) => {
                NormalizedRefused::Entry(RefusedEntry::from_existing(traced))
            }
            TraceOutcome::Ambiguous(ancestor) => {
                if ancestor.parent().is_some() {
                    NormalizedRefused::Entry(RefusedEntry::from_existing(ancestor))
                } else {
                    NormalizedRefused::RefuseAll
                }
            }
        };
    }
    NormalizedRefused::Entry(RefusedEntry {
        path: fold_dots(path),
        dev_ino: None,
        case_insensitive: true,
    })
}

/// Canonicalizes `raw` once, validates `check(&canon)`, opens it without following links, verifies
/// the open descriptor's real path matches `canon` and passes `check`, and detects mount case
/// sensitivity.
pub(crate) fn pin_and_validate_root(
    raw: &Path,
    check: impl Fn(&Path) -> bool,
) -> Option<PinnedRoot> {
    pin_and_validate_root_with(raw, check, || {})
}

pub(crate) fn pin_and_validate_root_with(
    raw: &Path,
    check: impl Fn(&Path) -> bool,
    after_check: impl FnOnce(),
) -> Option<PinnedRoot> {
    let canon = std::fs::canonicalize(raw).ok()?;
    if !check(&canon) {
        return None;
    }
    after_check();
    let fd = open_dir_walk(&canon).ok()?;
    let st = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(st.st_mode) != FileType::Directory {
        return None;
    }
    let fd_real = fd_real_path(&fd)?;
    if fd_real != canon || !check(&fd_real) {
        return None;
    }
    let case_insensitive = detect_case_sensitivity(&fd, &canon).unwrap_or(false);
    Some(PinnedRoot {
        path: canon,
        fd: Arc::new(fd),
        case_insensitive,
    })
}

/// Where paths may resolve, and the trees refused inside them.
#[derive(Clone, Debug)]
pub(crate) struct Roots {
    pub allowed: Vec<PinnedRoot>,
    pub refused: Vec<RefusedEntry>,
    pub refuse_all: bool,
}

impl Roots {
    pub(crate) fn from_validated(allowed: Vec<PinnedRoot>, refused: &[PathBuf]) -> Self {
        let mut entries = Vec::new();
        let mut refuse_all = false;
        for r in refused {
            match normalize_refused(r) {
                NormalizedRefused::Entry(e) => entries.push(e),
                NormalizedRefused::RefuseAll => refuse_all = true,
            }
        }
        Roots {
            allowed,
            refused: entries,
            refuse_all,
        }
    }

    pub(crate) fn new(allowed: &[PathBuf], refused: &[PathBuf]) -> Self {
        let pinned = allowed
            .iter()
            .filter_map(|p| pin_and_validate_root(p, |_| true))
            .collect();
        Self::from_validated(pinned, refused)
    }
}

/// A path resolved and checked: its pinned root descriptor, relative path, canonical path, mount
/// case sensitivity and refused directory `(st_dev, st_ino)` list.
#[derive(Debug)]
pub(crate) struct Resolved {
    pub(crate) root: PathBuf,
    pub(crate) root_fd: Arc<OwnedFd>,
    pub(crate) rel: PathBuf,
    pub(crate) path: PathBuf,
    pub(crate) case_insensitive: bool,
    pub(crate) refused_ids: Arc<Vec<DevIno>>,
}

fn parse_requested(raw: &str, home: Option<&Path>) -> Result<PathBuf, Refusal> {
    if raw.contains('\0') {
        return Err(Refusal::BadPath("Invalid path"));
    }
    let requested = if raw == "~" {
        home.ok_or(Refusal::BadPath("No home folder"))?
            .to_path_buf()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home.ok_or(Refusal::BadPath("No home folder"))?
            .join(rest.trim_start_matches('/'))
    } else {
        PathBuf::from(raw)
    };
    if !requested.is_absolute() {
        return Err(Refusal::BadPath("Path must be absolute"));
    }
    if sensitive(&requested) {
        return Err(Refusal::Sensitive);
    }
    Ok(requested)
}

/// Expands `~`, requires an absolute path, canonicalises it and checks it against `roots` and
/// the sensitive lists (requested and resolved spellings both).
pub(crate) fn resolve(raw: &str, roots: &Roots, home: Option<&Path>) -> Result<Resolved, Refusal> {
    resolve_with_mode(raw, roots, home, None)
}

pub(crate) fn resolve_with(
    raw: &str,
    roots: &Roots,
    home: Option<&Path>,
    case_insensitive: bool,
) -> Result<Resolved, Refusal> {
    resolve_with_mode(raw, roots, home, Some(case_insensitive))
}

fn select_allowed_root<'a>(
    path: &Path,
    roots: &'a Roots,
    case_override: Option<bool>,
) -> Option<&'a PinnedRoot> {
    roots
        .allowed
        .iter()
        .filter(|r| same_root_prefix(path, &r.path, case_override.unwrap_or(r.case_insensitive)))
        .max_by_key(|r| r.path.as_os_str().len())
}

fn resolve_with_mode(
    raw: &str,
    roots: &Roots,
    home: Option<&Path>,
    case_override: Option<bool>,
) -> Result<Resolved, Refusal> {
    if roots.refuse_all {
        return Err(Refusal::Sensitive);
    }
    let requested = parse_requested(raw, home)?;
    let path = match std::fs::canonicalize(&requested) {
        Ok(path) => path,
        Err(err) => {
            return Err(unresolved_refusal_mode(
                &requested,
                roots,
                &err,
                case_override,
            ))
        }
    };
    if is_refused_entry(&path, &roots.refused, case_override)
        || any_ancestor_refused_id(&path, None, &roots.refused)
    {
        return Err(Refusal::Sensitive);
    }
    let root = select_allowed_root(&path, roots, case_override).ok_or(Refusal::Outside)?;
    let icase = case_override.unwrap_or(root.case_insensitive);
    if blocked_entry(&path, &roots.refused, case_override)
        || any_ancestor_refused_id(&path, Some(&root.path), &roots.refused)
    {
        return Err(Refusal::Sensitive);
    }
    let rel = relative_under(&path, &root.path, icase).ok_or(Refusal::Outside)?;
    let refused_ids = Arc::new(roots.refused.iter().filter_map(|r| r.dev_ino).collect());
    Ok(Resolved {
        root: root.path.clone(),
        root_fd: Arc::clone(&root.fd),
        rel,
        path,
        case_insensitive: icase,
        refused_ids,
    })
}

const MAX_LINK_HOPS: usize = 40;

/// Resolves `requested` component by component, following links via `read_link` even when their
/// target does not exist, so a dangling link out of the roots or into a sensitive/refused tree
/// yields its intended path rather than stopping at an innocent parent. Existing non-symlink
/// components are canonicalised so case-insensitive parents resolve to their canonical spelling.
/// Returns `None` on a link loop.
pub(crate) fn trace_path(requested: &Path) -> Option<PathBuf> {
    let mut cur = PathBuf::from("/");
    let mut pending = Vec::new();
    push_reversed_components(&mut pending, requested);
    let mut hops = 0usize;
    while let Some(part) = pending.pop() {
        if part.as_os_str() == ".." {
            if !std::fs::symlink_metadata(&cur).is_ok_and(|m| m.is_dir()) {
                break;
            }
            cur.pop();
            continue;
        }
        cur.push(&part);
        if let Ok(target) = std::fs::read_link(&cur) {
            hops += 1;
            if hops > MAX_LINK_HOPS {
                return None;
            }
            if target.is_absolute() {
                cur = PathBuf::from("/");
            } else {
                cur.pop();
            }
            push_reversed_components(&mut pending, &target);
        } else if let Ok(real) = std::fs::canonicalize(&cur) {
            cur = real;
        }
    }
    Some(cur)
}

pub(crate) fn unresolved_refusal_with(
    requested: &Path,
    roots: &Roots,
    err: &std::io::Error,
    case_insensitive: bool,
) -> Refusal {
    unresolved_refusal_mode(requested, roots, err, Some(case_insensitive))
}

fn unresolved_refusal_mode(
    requested: &Path,
    roots: &Roots,
    err: &std::io::Error,
    case_override: Option<bool>,
) -> Refusal {
    let Some(traced) = trace_path(requested) else {
        return Refusal::Outside;
    };
    if is_refused_entry(&traced, &roots.refused, case_override)
        || any_ancestor_refused_id(&traced, None, &roots.refused)
    {
        Refusal::Sensitive
    } else if roots.allowed.iter().any(|r| {
        same_root_prefix(
            &traced,
            &r.path,
            case_override.unwrap_or(r.case_insensitive),
        )
    }) {
        if blocked_entry(&traced, &roots.refused, case_override) {
            Refusal::Sensitive
        } else {
            io_refusal(err)
        }
    } else {
        Refusal::Outside
    }
}

pub(crate) fn io_refusal(err: &std::io::Error) -> Refusal {
    use rustix::io::Errno;
    match err.kind() {
        std::io::ErrorKind::NotFound => Refusal::NotFound,
        std::io::ErrorKind::PermissionDenied => Refusal::Denied,
        std::io::ErrorKind::NotADirectory => Refusal::NotADirectory,
        // `O_NOFOLLOW` meeting a link; std gives ELOOP no stable kind.
        _ => match Errno::from_io_error(err) {
            Some(Errno::LOOP) => Refusal::Outside,
            Some(Errno::NXIO | Errno::OPNOTSUPP) => Refusal::NotAFile,
            _ => Refusal::NotFound,
        },
    }
}

/// Browser and native callers on this machine only: the remote-mode token caller and any
/// non-loopback peer are refused (a missing peer address refuses too).
pub(crate) fn local_only(caller: Caller, peer: Option<SocketAddr>) -> Result<(), ApiError> {
    let local = peer.is_some_and(|p| match p.ip() {
        std::net::IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or(v6.is_loopback(), |v4| v4.is_loopback()),
        ip => ip.is_loopback(),
    });
    match caller {
        Caller::Browser { .. } | Caller::Native if local => Ok(()),
        _ => Err(ApiError(
            StatusCode::FORBIDDEN,
            "File access is local only".into(),
        )),
    }
}

/// The connection's peer, as the listener recorded it.
pub(crate) fn peer(ext: &Extensions) -> Option<SocketAddr> {
    ext.get::<ConnectInfo<SocketAddr>>().map(|c| c.0)
}

/// System folders a configured working folder may neither be nor hold.
const SYSTEM_DIRS: [&str; 25] = [
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/home",
    "/lib",
    "/lib64",
    "/opt",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/var",
    "/Applications",
    "/Library",
    "/System",
    "/Users",
    "/Volumes",
    "/cores",
    "/private",
    "/private/tmp",
];

/// Kernel file systems: a root in one would expose `/proc/<pid>/environ` and the like.
const KERNEL_DIRS: [&str; 3] = ["/proc", "/sys", "/dev"];

/// System state (runtime secrets, configuration, root's home, service data), macOS's spellings
/// included: never a root, except a user's home that lies beneath `/var` (`/var/home/<user>`).
const STATE_DIRS: [&str; 6] = [
    "/run",
    "/etc",
    "/root",
    "/var",
    "/private/etc",
    "/private/var",
];

/// Whether the canonical working folder `dir` may be a root beside the home folder: never `/`, a
/// folder in a kernel file system or one at or beneath a system state folder (bar a home under
/// `/var`), and outside `home` never a folder that is or holds a system folder.
pub(crate) fn extra_root_allowed(dir: &Path, home: Option<&Path>) -> bool {
    if dir.parent().is_none() || KERNEL_DIRS.iter().any(|k| dir.starts_with(k)) {
        return false;
    }
    let in_var_home = home.is_some_and(|h| h.starts_with("/var") && dir.starts_with(h));
    if STATE_DIRS.iter().any(|s| dir.starts_with(s)) && !in_var_home {
        return false;
    }
    if home.is_some_and(|h| dir.starts_with(h)) {
        return true;
    }
    !SYSTEM_DIRS.iter().any(|s| Path::new(s).starts_with(dir))
}

/// Whether the canonical `$HOME` folder `dir` may be a root: same rules as
/// [`extra_root_allowed`], admitting a user home beneath `/var/home/<user>` without admitting
/// `/var` or `/var/home` itself.
pub(crate) fn home_root_allowed(dir: &Path) -> bool {
    let var_home = (dir.starts_with("/var/home") && dir != Path::new("/var/home")).then_some(dir);
    extra_root_allowed(dir, var_home)
}

/// The roots `admit` builds from `$HOME`, the profile's working folder and the refused trees:
/// both `$HOME` and the working folder are pinned and validated once without re-canonicalization.
pub(crate) fn roots_for(user_home: Option<&Path>, cwd: &Path, refused: &[PathBuf]) -> Roots {
    let real_home = user_home.and_then(|h| pin_and_validate_root(h, home_root_allowed));
    let home_path = real_home.as_ref().map(|h| h.path.clone());
    let mut allowed: Vec<PinnedRoot> = real_home.into_iter().collect();
    allowed.extend(pin_and_validate_root(cwd, |d| {
        extra_root_allowed(d, home_path.as_deref())
    }));
    Roots::from_validated(allowed, refused)
}
