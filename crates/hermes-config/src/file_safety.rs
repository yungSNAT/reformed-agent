//! Read guard for local files the agent sends to a provider: a port of upstream
//! Hermes's `get_read_block_error` (`agent/file_safety.py`), which its
//! `raise_if_read_blocked` wraps. It checks paths only, so it is defence in depth:
//! the terminal tool can still read these files.

use std::path::{Path, PathBuf};

#[path = "file_safety_path.rs"]
mod path_guard;

#[cfg(test)]
use path_guard::resolve_chain_from;
use path_guard::{
    is_nt_namespace_or_remote_unc, local_drive_spelling, nt_namespace_block_message, push_unique,
    resolve_for, resolve_path_chain_for,
};
pub use path_guard::{normalize_path_lexical, resolve_path_chain};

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
        let active = resolve_for(hermes_home, windows);
        let homes = install_homes(hermes_home, windows, fold_case);
        let key = |path: &Path| deny_key(&resolve_for(path, windows), windows, fold_case);
        let hub_bases = vec![key(&home_path(&active, "skills/.hub"))];
        let credential_bases = homes
            .iter()
            .flat_map(|home| {
                CREDENTIAL_DIRS
                    .iter()
                    .chain(CREDENTIAL_FILES.iter())
                    .map(|name| key(&home_path(home, name)))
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
        let (candidates, hit_hop_limit) = resolve_path_chain_for(&local, self.windows);
        let matches_bases = |bases: &[String]| {
            candidates.iter().any(|candidate| {
                matches_any_base(
                    &deny_key(candidate, self.windows, self.fold_case),
                    bases,
                    self.windows,
                )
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
        } else if hit_hop_limit {
            "exceeds the symlink resolution limit."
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
        matches_any_base(&target, &self.hub_bases, self.windows)
            || matches_any_base(&target, &self.credential_bases, self.windows)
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

fn matches_any_base(target: &str, bases: &[String], windows: bool) -> bool {
    let sep = if windows { '\\' } else { '/' };
    bases.iter().any(|base| {
        target == base
            || target
                .strip_prefix(base.as_str())
                .is_some_and(|rest| rest.starts_with(sep))
    })
}

fn is_project_env_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| PROJECT_ENV_NAMES.contains(&fold(&name.to_string_lossy()).as_str()))
}

/// The active home, the install root and every profile home under it: a profile's
/// credentials are as private as the root's (`--profile` and the gateway set
/// `HERMES_HOME` to either). The root is the grandparent of a home inside `profiles`,
/// read from the path as given, made absolute and with `.` and `..` folded away
/// without following links (so `profiles/work/../other` still shows `profiles`, and a
/// profile folder that links elsewhere still finds it); each home is resolved afterwards.
fn install_homes(hermes_home: &Path, windows: bool, fold_case: bool) -> Vec<PathBuf> {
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
        push_unique(&mut homes, resolve_for(&home, windows));
    }
    homes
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
        Some(rest) if matches!(rest.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic()) => {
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
