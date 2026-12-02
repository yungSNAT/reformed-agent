//! Read guard for local files the agent sends to a provider: a port of upstream
//! Hermes's `get_read_block_error` (`agent/file_safety.py`), which its
//! `raise_if_read_blocked` wraps. It checks paths only, so it is defence in depth:
//! the terminal tool can still read these files.

use std::net::IpAddr;
use std::path::{Component, Path, PathBuf, MAIN_SEPARATOR};

/// Project env files, refused anywhere on disk; `.env.example` stays readable.
const PROJECT_ENV_NAMES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.development",
    ".env.production",
    ".env.test",
    ".env.staging",
    ".envrc",
];

/// Credential files under each Hermes home (the root's and every profile's). From `mcp_auth.json` on they are
/// this fork's: MCP server tokens, the skills hub token, paired devices' shared
/// secrets and the memory providers' API keys.
const CREDENTIAL_FILES: &[&str] = &[
    "auth.json",
    "auth.json.corrupt",
    "auth.lock",
    ".anthropic_oauth.json",
    ".env",
    ".op.env",
    "webhook_subscriptions.json",
    "google_token.json",
    "google_client_secret.json",
    "google_oauth_pending.json",
    "bws_cache.json",
    "bws_cache.enc.json",
    "op_cache.json",
    "photon-sidecar.json",
    "cache/bws_cache.json",
    "cache/bws_cache.enc.json",
    "cache/op_cache.json",
    "runtime/photon-sidecar.json",
    "mcp_auth.json",
    "hub_token",
    "pairing.json",
    "honcho.json",
    "mem0.json",
    "supermemory.json",
    "openviking.json",
];

/// Credential trees under the Hermes home. `auth` holds upstream's
/// `auth/google_oauth.json` and this fork's `auth/tokens.json`; `weixin/accounts`
/// holds this fork's WeChat bot tokens.
const CREDENTIAL_DIRS: &[&str] = &[
    "auth",
    "mcp-tokens",
    "browser-profile",
    "vault",
    "webapp",
    "pairing",
    "platforms/pairing",
    "whatsapp/session",
    "platforms/whatsapp/session",
    "matrix/store",
    "platforms/matrix/store",
    "backend_migration",
    "weixin/accounts",
];

/// Device and descriptor files whose reads never end, block or make no sense.
const DEVICE_PATHS: &[&str] = &[
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/full",
    "/dev/stdin",
    "/dev/tty",
    "/dev/console",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/fd/0",
    "/dev/fd/1",
    "/dev/fd/2",
];

/// `/proc/<pid>/...` files that leak the environment, argv, memory layout or memory.
const PROC_SUFFIXES: &[&str] = &[
    "/fd/0",
    "/fd/1",
    "/fd/2",
    "/environ",
    "/cmdline",
    "/maps",
    "/smaps",
    "/smaps_rollup",
    "/numa_maps",
    "/mem",
    "/auxv",
    "/pagemap",
];

/// Fold `.` and `..` out of `path` lexically without following symlinks.
pub fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

const MAX_SYMLINK_HOPS: usize = 40;

/// Precomputed read-safety policy for one Hermes installation.
///
/// Building this once before listing a directory avoids re-scanning
/// `profiles/` and re-resolving credential bases for every entry.
pub struct ReadSafetyGuard {
    windows: bool,
    fold_case: bool,
    hub_bases: Vec<String>,
    credential_bases: Vec<String>,
}

impl Default for ReadSafetyGuard {
    fn default() -> Self {
        Self::for_home(
            &crate::paths::hermes_home(),
            cfg!(windows),
            cfg!(any(windows, target_os = "macos")),
        )
    }
}

impl ReadSafetyGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn for_home(hermes_home: &Path, windows: bool, fold_case: bool) -> Self {
        let active = resolve(hermes_home);
        let homes = install_homes(hermes_home, fold_case);
        let hub_bases = vec![deny_key(
            &resolve(&home_path(&active, "skills/.hub")),
            windows,
            fold_case,
        )];
        let credential_bases = homes
            .iter()
            .flat_map(|home| {
                CREDENTIAL_DIRS
                    .iter()
                    .chain(CREDENTIAL_FILES.iter())
                    .map(|name| deny_key(&resolve(&home_path(home, name)), windows, fold_case))
            })
            .collect();
        Self {
            windows,
            fold_case,
            hub_bases,
            credential_bases,
        }
    }

    pub fn read_block_error(&self, path: &Path) -> Option<String> {
        let raw = path.to_string_lossy();
        // The raw string, before any file system call: resolving `\\?\UNC\host\...`
        // or `\\host\share\...` already sends the user's credentials to that host.
        if is_nt_namespace_or_remote_unc(&raw, self.windows) {
            return Some(nt_namespace_block_message(&raw));
        }
        let local = local_drive_spelling(&raw, self.windows);
        let candidates = resolve_path_chain(&local);
        let matches_bases = |bases: &[String]| {
            candidates.iter().any(|candidate| {
                matches_any_base(&deny_key(candidate, self.windows, self.fold_case), bases)
            })
        };
        let reason = if is_device_path(&normalize_path_lexical(&local))
            || candidates.iter().any(|candidate| is_device_path(candidate))
        {
            "is a device or process file: reading it can hang or leak process state."
        } else if matches_bases(&self.hub_bases) {
            "is an internal skills hub cache file; use skills_list or skill_view instead."
        } else if matches_bases(&self.credential_bases) {
            "is a Hermes credential store and cannot be read directly."
        } else if candidates.iter().any(|candidate| {
            is_nt_namespace_or_remote_unc(&candidate.to_string_lossy(), self.windows)
        }) {
            return Some(nt_namespace_block_message(&raw));
        } else if candidates
            .iter()
            .any(|candidate| !candidate.is_dir() && is_project_env_name(candidate))
        {
            "is a secret-bearing environment file; read .env.example instead."
        } else {
            return None;
        };
        Some(format!("Access denied: {raw} {reason}"))
    }

    /// Fast read-safety check for a single pre-resolved directory entry (such
    /// as a non-symlink entry inside a directory whose canonical path is known).
    pub fn is_resolved_entry_blocked(&self, resolved_entry: &Path, is_dir: bool) -> bool {
        if is_device_path(resolved_entry) {
            return true;
        }
        let target = deny_key(resolved_entry, self.windows, self.fold_case);
        matches_any_base(&target, &self.hub_bases)
            || matches_any_base(&target, &self.credential_bases)
            || (!is_dir && is_project_env_name(resolved_entry))
            || is_nt_namespace_or_remote_unc(&resolved_entry.to_string_lossy(), self.windows)
    }
}

/// `Some("Access denied: ...")` when reading `path` could hang or expose a process
/// file, a Hermes credential store, the skills hub cache or a project `.env` file.
pub fn read_block_error(path: &Path) -> Option<String> {
    ReadSafetyGuard::new().read_block_error(path)
}

/// `fold_case`: the default file system ignores case (Windows and macOS), so
/// `~/.SSH` opens `~/.ssh` and credential names must match without it.
#[cfg(test)]
fn read_block_error_in(
    path: &Path,
    hermes_home: &Path,
    windows: bool,
    fold_case: bool,
) -> Option<String> {
    ReadSafetyGuard::for_home(hermes_home, windows, fold_case).read_block_error(path)
}

fn matches_any_base(target: &str, bases: &[String]) -> bool {
    bases.iter().any(|base| {
        target == base
            || target
                .strip_prefix(base.as_str())
                .is_some_and(|rest| rest.starts_with(MAIN_SEPARATOR))
    })
}

fn is_project_env_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| PROJECT_ENV_NAMES.contains(&fold(&name.to_string_lossy()).as_str()))
}

fn is_nt_namespace_or_remote_unc(raw: &str, windows: bool) -> bool {
    is_nt_namespace_path(raw) || is_remote_unc_path(raw, windows)
}

fn nt_namespace_block_message(raw: &str) -> String {
    format!(
        "Access denied: {raw} uses a Windows NT or device namespace prefix \
         (\\??\\, \\\\.\\ or \\\\?\\ other than a drive); use a normal absolute path."
    )
}

fn is_remote_unc_path(raw: &str, windows: bool) -> bool {
    let starts_unc = raw.starts_with(r"\\") || (windows && raw.starts_with("//"));
    if !starts_unc {
        return false;
    }
    let s = raw.replace('/', "\\");
    !s.starts_with(r"\\?\")
        && !s.starts_with(r"\\.\")
        && s.strip_prefix(r"\\")
            .and_then(|rest| rest.split_once('\\'))
            .is_some_and(|(host, _)| !host.is_empty() && !is_loopback_host(host))
}

/// Every `\\?\` form but a drive (`\\?\C:\`) can reach the NT object namespace:
/// `UNC\`, `GLOBAL\UNC\` and `GLOBALROOT\` a remote host, `PIPE\` a named pipe.
fn is_nt_namespace_path(raw: &str) -> bool {
    let s = raw.replace('/', "\\");
    s.starts_with(r"\??\")
        || s.starts_with(r"\\.\")
        || s.strip_prefix(r"\\?\").is_some_and(|rest| {
            !matches!(rest.as_bytes(), [letter, b':', tail @ ..]
                if letter.is_ascii_alphabetic() && matches!(tail.first(), None | Some(b'\\')))
        })
}

/// On Windows, a loopback administrative share (`\\localhost\C$\x`) names the
/// local `C:\x`; the name checks need that spelling.
fn local_drive_spelling(raw: &str, windows: bool) -> PathBuf {
    let s = raw.replace('/', "\\");
    let share = s.strip_prefix(r"\\").and_then(|rest| rest.split_once('\\'));
    if let Some((_, share)) = share.filter(|(host, _)| windows && is_loopback_host(host)) {
        let (drive, tail) = share.split_once('\\').unwrap_or((share, ""));
        if let [letter @ (b'a'..=b'z' | b'A'..=b'Z'), b'$'] = drive.as_bytes() {
            return PathBuf::from(format!("{}:\\{tail}", char::from(*letter)));
        }
    }
    PathBuf::from(raw)
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        host.as_str(),
        "localhost" | "[::1]" | "0--1.ipv6-literal.net"
    ) || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        || std::env::var("COMPUTERNAME")
            .ok()
            .filter(|name| !name.is_empty())
            .is_some_and(|name| host.split('.').next() == Some(&*name.to_ascii_lowercase()))
}

/// The active home, the install root and every profile home under it: a profile's
/// credentials are as private as the root's (`--profile` and the gateway set
/// `HERMES_HOME` to either). The root is the grandparent of a home inside `profiles`,
/// read from the path as given, made absolute and with `.` and `..` folded away
/// without following links (so `profiles/work/../other` still shows `profiles`, and a
/// profile folder that links elsewhere still finds it); each home is resolved afterwards.
fn install_homes(hermes_home: &Path, fold_case: bool) -> Vec<PathBuf> {
    let spelt = normalize_path_lexical(
        &std::path::absolute(hermes_home).unwrap_or_else(|_| hermes_home.to_path_buf()),
    );
    let root = match spelt.parent() {
        Some(parent)
            if parent.file_name().is_some_and(|name| {
                let name = name.to_string_lossy();
                if fold_case {
                    fold(&name) == "profiles"
                } else {
                    name == "profiles"
                }
            }) =>
        {
            parent.parent().unwrap_or(parent)
        }
        _ => &spelt,
    };
    let profiles = std::fs::read_dir(root.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    let mut homes = Vec::new();
    for home in [hermes_home.to_path_buf(), root.to_path_buf()]
        .into_iter()
        .chain(profiles.filter(|path| path.is_dir()))
    {
        push_unique(&mut homes, resolve(&home));
    }
    homes
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

/// Follow up to [`MAX_SYMLINK_HOPS`] symlinks (including dangling links and
/// symlinked directory components), returning every intermediate and final
/// resolved path so guards never skip an intermediate hop such as `/dev/stdin`.
pub fn resolve_path_chain(path: &Path) -> Vec<PathBuf> {
    if is_nt_namespace_or_remote_unc(&path.to_string_lossy(), cfg!(windows)) {
        return vec![path.to_path_buf()];
    }
    resolve_chain_from(std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn resolve_chain_from(mut current: PathBuf) -> Vec<PathBuf> {
    let mut visited = Vec::new();
    let mut hops_left = MAX_SYMLINK_HOPS;

    'outer: loop {
        // Stop before calling `read_link` or `canonicalize` on an NT-namespace
        // or remote UNC target so SMB/NTLM or device handles are never opened.
        if is_nt_namespace_or_remote_unc(&current.to_string_lossy(), cfg!(windows)) {
            push_unique(&mut visited, current);
            return visited;
        }
        let components: Vec<Component<'_>> = current.components().collect();
        let mut resolved = PathBuf::new();
        for (idx, component) in components.iter().enumerate() {
            match component {
                Component::Prefix(_) | Component::RootDir => {
                    resolved.push(component.as_os_str());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    let _ = resolved.pop();
                }
                Component::Normal(seg) => {
                    resolved.push(seg);
                    let tail = &components[idx + 1..];
                    if hops_left > 0 {
                        if let Ok(target) = std::fs::read_link(&resolved) {
                            if !matches!(
                                tail.iter().find(|c| !matches!(c, Component::CurDir)),
                                Some(Component::ParentDir)
                            ) {
                                push_unique(&mut visited, resolved.clone());
                            }
                            hops_left -= 1;
                            let mut next = if is_nt_namespace_or_remote_unc(
                                &target.to_string_lossy(),
                                cfg!(windows),
                            ) {
                                target
                            } else {
                                resolved
                                    .parent()
                                    .expect("pushed segment has a parent")
                                    .join(target)
                            };
                            for rem in tail {
                                next.push(rem.as_os_str());
                            }
                            current = next;
                            continue 'outer;
                        }
                    }
                    if let Ok(real) = std::fs::canonicalize(&resolved) {
                        resolved = real;
                    }
                }
            }
        }
        push_unique(&mut visited, resolved);
        return visited;
    }
}

fn resolve(path: &Path) -> PathBuf {
    resolve_path_chain(path)
        .pop()
        .expect("resolve_path_chain returns at least one path")
}

fn is_device_path(path: &Path) -> bool {
    let path = path.to_string_lossy().replace('\\', "/");
    DEVICE_PATHS.contains(&path.as_str())
        || (path.starts_with("/proc/") && PROC_SUFFIXES.iter().any(|s| path.ends_with(s)))
}

fn home_path(home: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(home.to_path_buf(), |path, part| path.join(part))
}

/// A path as compared for a deny: without the `\\?\` or `\\?\UNC\` that Windows'
/// canonical form adds, mapped from loopback admin shares to their drive spelling
/// on Windows, and folded for case where the file system ignores it.
fn deny_key(path: &Path, windows: bool, fold_case: bool) -> String {
    let text = path.to_string_lossy();
    let unprefixed = match text.strip_prefix(r"\\?\") {
        Some(rest)
            if matches!(rest.as_bytes(), [letter, b':', tail @ ..]
                if letter.is_ascii_alphabetic() && matches!(tail.first(), None | Some(b'\\'))) =>
        {
            std::borrow::Cow::Borrowed(rest)
        }
        Some(rest)
            if rest
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")) =>
        {
            std::borrow::Cow::Owned(format!(r"\\{}", &rest[4..]))
        }
        _ => std::borrow::Cow::Borrowed(text.as_ref()),
    };
    let local = local_drive_spelling(&unprefixed, windows);
    let text = local.to_string_lossy();
    if fold_case {
        fold(&text)
    } else {
        text.into_owned()
    }
}

/// Upper then lower case, which folds `ß`, `ſ` and the `ﬆ` ligature as Python's
/// `casefold` does.
fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
#[path = "file_safety_tests.rs"]
mod tests;
