//! Read guard for local files the agent sends to a provider: a port of upstream
//! Hermes's `get_read_block_error` (`agent/file_safety.py`), which its
//! `raise_if_read_blocked` wraps. It checks paths only, so it is defence in depth:
//! the terminal tool can still read these files.

use std::net::IpAddr;
use std::path::{Path, PathBuf, MAIN_SEPARATOR};

use crate::context_references::normalize_path_lexical;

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

/// Credential files under the Hermes home.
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
];

/// Credential trees under the Hermes home. `auth` holds upstream's
/// `auth/google_oauth.json` and this fork's `auth/tokens.json`.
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

/// `Some("Access denied: ...")` when reading `path` could hang or expose a process
/// file, a Hermes credential store, the skills hub cache or a project `.env` file.
pub(crate) fn read_block_error(path: &Path) -> Option<String> {
    let fold_case = cfg!(any(windows, target_os = "macos"));
    read_block_error_in(
        path,
        &hermes_config::hermes_home(),
        cfg!(windows),
        fold_case,
    )
}

/// `fold_case`: the default file system ignores case (Windows and macOS), so
/// `~/.SSH` opens `~/.ssh` and credential names must match without it.
fn read_block_error_in(
    path: &Path,
    hermes_home: &Path,
    windows: bool,
    fold_case: bool,
) -> Option<String> {
    let raw = path.to_string_lossy();
    // The raw string, before any file system call: resolving `\\?\UNC\host\...`
    // already sends the user's credentials to that host.
    if is_nt_namespace_path(&raw) {
        return Some(format!(
            "Access denied: {raw} uses a Windows NT or device namespace prefix \
             (\\??\\, \\\\.\\, \\\\?\\UNC\\ or GLOBALROOT); use a normal absolute path."
        ));
    }
    let local = local_drive_spelling(&raw, windows);
    let resolved = resolve(&local);
    let home = resolve(hermes_home);
    let key = |path: &Path| deny_key(path, fold_case);
    let target = key(&resolved);
    let home_key = |name: &str| key(&home_path(&home, name));
    let under_home = |names: &[&str]| {
        names.iter().any(|name| {
            let base = home_key(name);
            target == base || target.starts_with(format!("{base}{MAIN_SEPARATOR}").as_str())
        })
    };
    let reason = if is_device_path(&normalize_path_lexical(&local)) || is_device_path(&resolved) {
        "is a device or process file: reading it can hang or leak process state."
    } else if under_home(&["skills/.hub"]) {
        "is an internal skills hub cache file; use skills_list or skill_view instead."
    } else if under_home(CREDENTIAL_DIRS)
        || CREDENTIAL_FILES.iter().any(|name| target == home_key(name))
    {
        "is a Hermes credential store and cannot be read directly."
    } else if resolved
        .file_name()
        .is_some_and(|name| PROJECT_ENV_NAMES.contains(&fold(&name.to_string_lossy()).as_str()))
    {
        "is a secret-bearing environment file; read .env.example instead."
    } else {
        return None;
    };
    Some(format!("Access denied: {raw} {reason}"))
}

fn is_nt_namespace_path(raw: &str) -> bool {
    let s = raw.replace('/', "\\");
    s.starts_with(r"\??\")
        || s.starts_with(r"\\.\")
        || s.strip_prefix(r"\\?\").is_some_and(|rest| {
            let rest = rest.to_ascii_uppercase();
            rest.starts_with(r"UNC\") || rest.starts_with(r"GLOBALROOT\")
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
        || std::env::var("COMPUTERNAME").is_ok_and(|name| host == name.to_ascii_lowercase())
}

fn resolve(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        normalize_path_lexical(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
    })
}

fn is_device_path(path: &Path) -> bool {
    let path = path.to_string_lossy();
    DEVICE_PATHS.contains(&&*path)
        || (path.starts_with("/proc/") && PROC_SUFFIXES.iter().any(|s| path.ends_with(s)))
}

fn home_path(home: &Path, relative: &str) -> PathBuf {
    relative
        .split('/')
        .fold(home.to_path_buf(), |path, part| path.join(part))
}

/// A path as compared for a deny: without the `\\?\` that Windows' canonical form
/// adds before a drive, and folded for case where the file system ignores it.
fn deny_key(path: &Path, fold_case: bool) -> String {
    let text = path.to_string_lossy();
    let text = text
        .strip_prefix(r"\\?\")
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(&text);
    if fold_case {
        fold(text)
    } else {
        text.into()
    }
}

/// Lower case, with the long s that APFS folds to `s`, as Python's `casefold`.
fn fold(text: &str) -> String {
    text.to_lowercase().replace('ſ', "s")
}

#[cfg(test)]
#[path = "file_safety_tests.rs"]
mod tests;
