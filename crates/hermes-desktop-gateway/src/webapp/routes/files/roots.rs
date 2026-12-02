use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

use axum::extract::ConnectInfo;
use axum::http::{Extensions, StatusCode};

use crate::webapp::api::{ApiError, Caller};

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
    if name == ".env"
        || name.starts_with(".env.")
        || name == ".envrc"
        || SENSITIVE_FILES.contains(&name.as_str())
    {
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

pub(crate) const CASE_INSENSITIVE_FS: bool = cfg!(target_os = "macos");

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
            (Component::Normal(a), Component::Normal(b)) => {
                a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
            }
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

pub(crate) fn is_refused(path: &Path, refused: &[PathBuf], case_insensitive: bool) -> bool {
    refused
        .iter()
        .any(|r| same_root_prefix(path, r, case_insensitive))
}

pub(crate) fn blocked_with(path: &Path, refused: &[PathBuf], case_insensitive: bool) -> bool {
    sensitive(path) || is_refused(path, refused, case_insensitive)
}

pub(crate) fn blocked(path: &Path, refused: &[PathBuf]) -> bool {
    blocked_with(path, refused, CASE_INSENSITIVE_FS)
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

fn normalize_refused(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let folded = fold_dots(path);
    if folded.is_absolute() {
        if let Some(traced) = trace_path(&folded) {
            return traced;
        }
    }
    folded
}

/// Where paths may resolve, and the trees refused inside them.
#[derive(Clone, Debug)]
pub(crate) struct Roots {
    pub allowed: Vec<PathBuf>,
    pub refused: Vec<PathBuf>,
}

impl Roots {
    pub(crate) fn new(allowed: &[PathBuf], refused: &[PathBuf]) -> Self {
        Roots {
            allowed: allowed
                .iter()
                .filter_map(|p| std::fs::canonicalize(p).ok())
                .collect(),
            refused: refused.iter().map(|p| normalize_refused(p)).collect(),
        }
    }
}

/// A path resolved and checked: its root and the canonical path under it.
#[derive(Debug)]
pub(crate) struct Resolved {
    pub(crate) root: PathBuf,
    pub(crate) path: PathBuf,
}

fn parse_requested(raw: &str, home: Option<&Path>) -> Result<PathBuf, Refusal> {
    if raw.contains('\0') {
        return Err(Refusal::BadPath("Invalid path"));
    }
    let raw = raw.trim();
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
    resolve_with(raw, roots, home, CASE_INSENSITIVE_FS)
}

pub(crate) fn resolve_with(
    raw: &str,
    roots: &Roots,
    home: Option<&Path>,
    case_insensitive: bool,
) -> Result<Resolved, Refusal> {
    let requested = parse_requested(raw, home)?;
    let path = match std::fs::canonicalize(&requested) {
        Ok(path) => path,
        // A path that does not resolve answers as its nearest existing folder places it: outside
        // the roots, missing and unreadable answer as an existing path does, so nothing there is
        // revealed.
        Err(err) => {
            return Err(unresolved_refusal_with(
                &requested,
                roots,
                &err,
                case_insensitive,
            ))
        }
    };
    if is_refused(&path, &roots.refused, case_insensitive) {
        return Err(Refusal::Sensitive);
    }
    let root = roots
        .allowed
        .iter()
        .filter(|r| same_root_prefix(&path, r, case_insensitive))
        .max_by_key(|r| r.as_os_str().len())
        .ok_or(Refusal::Outside)?;
    if blocked_with(&path, &roots.refused, case_insensitive) {
        return Err(Refusal::Sensitive);
    }
    Ok(Resolved {
        root: root.clone(),
        path,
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
    let mut pending: Vec<std::ffi::OsString> = requested
        .components()
        .rev()
        .filter(|c| !matches!(c, Component::RootDir | Component::CurDir))
        .map(|c| c.as_os_str().to_os_string())
        .collect();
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
            pending.extend(
                target
                    .components()
                    .rev()
                    .filter(|c| !matches!(c, Component::RootDir | Component::CurDir))
                    .map(|c| c.as_os_str().to_os_string()),
            );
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
    let Some(traced) = trace_path(requested) else {
        return Refusal::Outside;
    };
    if is_refused(&traced, &roots.refused, case_insensitive) {
        Refusal::Sensitive
    } else if roots
        .allowed
        .iter()
        .any(|r| same_root_prefix(&traced, r, case_insensitive))
    {
        if blocked_with(&traced, &roots.refused, case_insensitive) {
            Refusal::Sensitive
        } else {
            io_refusal(err)
        }
    } else {
        Refusal::Outside
    }
}

pub(crate) fn io_refusal(err: &std::io::Error) -> Refusal {
    match err.kind() {
        std::io::ErrorKind::NotFound => Refusal::NotFound,
        std::io::ErrorKind::PermissionDenied => Refusal::Denied,
        std::io::ErrorKind::NotADirectory => Refusal::NotADirectory,
        // `O_NOFOLLOW` meeting a link; std gives ELOOP no stable kind.
        _ if err.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) => Refusal::Outside,
        _ if err.raw_os_error() == Some(rustix::io::Errno::NXIO.raw_os_error()) => {
            Refusal::NotAFile
        }
        _ => Refusal::NotFound,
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
/// both `$HOME` and the working folder must pass the root checks.
pub(crate) fn roots_for(user_home: Option<&Path>, cwd: &Path, refused: &[PathBuf]) -> Roots {
    let real_home = user_home
        .and_then(|h| std::fs::canonicalize(h).ok())
        .filter(|h| home_root_allowed(h));
    let mut allowed: Vec<PathBuf> = real_home.iter().cloned().collect();
    allowed.extend(
        std::fs::canonicalize(cwd)
            .ok()
            .filter(|cwd| extra_root_allowed(cwd, real_home.as_deref())),
    );
    Roots::new(&allowed, refused)
}
