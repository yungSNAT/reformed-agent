//! Read guard for local files the agent sends to a provider: a port of upstream
//! Hermes's `get_read_block_error` (`agent/file_safety.py`), which its
//! `raise_if_read_blocked` wraps. It checks paths only, so it is defence in depth:
//! the terminal tool can still read these files.

use std::path::{Path, PathBuf};

#[path = "file_safety_path.rs"]
mod path_guard;

use path_guard::{
    is_nt_namespace_or_remote_unc, local_drive_spelling, nt_namespace_block_message, push_unique,
    resolve_for, resolve_path_chain_detailed_for, resolve_path_chain_for,
};
pub use path_guard::{normalize_path_lexical, resolve_path_chain};
#[cfg(test)]
use path_guard::{resolve_chain_from, resolve_chain_with};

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
    unreadable_profile_roots: Vec<String>,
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
        Self::for_home_with(hermes_home, windows, fold_case, &mut RealInstallFs)
    }

    fn for_home_with(
        hermes_home: &Path,
        windows: bool,
        fold_case: bool,
        fs: &mut dyn InstallFs,
    ) -> Self {
        let raw = hermes_home.to_string_lossy();
        let normalized_home = if is_nt_namespace_or_remote_unc(&raw, windows) {
            hermes_home.to_path_buf()
        } else {
            local_drive_spelling(&raw, windows)
        };
        let active = resolve_for(&normalized_home, windows);
        let (homes, unreadable_roots) =
            install_homes_with(&normalized_home, windows, fold_case, fs);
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
        let unreadable_profile_roots = unreadable_roots
            .into_iter()
            .map(|root| deny_key(&root, windows, fold_case))
            .collect();
        Self {
            windows,
            fold_case,
            hub_bases,
            credential_bases,
            unreadable_profile_roots,
        }
    }

    fn check_read_chain_detailed(
        &self,
        path: &Path,
    ) -> (Option<String>, Vec<PathBuf>, Vec<PathBuf>) {
        let raw = path.to_string_lossy();
        // The raw string, before any file system call: resolving `\\?\UNC\host\...`
        // or `\\host\share\...` already sends the user's credentials to that host.
        if is_nt_namespace_or_remote_unc(&raw, self.windows) {
            return (
                Some(nt_namespace_block_message(&raw)),
                vec![path.to_path_buf()],
                Vec::new(),
            );
        }
        let local = local_drive_spelling(&raw, self.windows);
        let chain = resolve_path_chain_detailed_for(&local, self.windows);
        let error = self.classify_read_block(
            &raw,
            &local,
            &chain.candidates,
            &chain.traversed_symlinks,
            chain.hit_hop_limit,
        );
        (error, chain.candidates, chain.traversed_symlinks)
    }

    /// Validate `path` in one bounded `O(N)` resolution walk, returning
    /// `(block_error, resolved_chain)` so callers can check additional patterns
    /// across every hop without re-walking symlinks.
    pub fn check_read_chain(&self, path: &Path) -> (Option<String>, Vec<PathBuf>) {
        let (error, candidates, _) = self.check_read_chain_detailed(path);
        (error, candidates)
    }

    /// Validate a directory before listing it, returning `(block_error,
    /// resolved_chain, extra_profile_bases)` so non-symlink entries inherit the
    /// credential bases of any symlinked profile traversed along `dir`.
    pub fn check_read_dir(&self, dir: &Path) -> (Option<String>, Vec<PathBuf>, Vec<String>) {
        let (error, candidates, traversed_symlinks) = self.check_read_chain_detailed(dir);
        let extra_bases = if error.is_some() {
            Vec::new()
        } else {
            self.collect_unreadable_profile_bases(&traversed_symlinks)
        };
        (error, candidates, extra_bases)
    }

    pub fn read_block_error(&self, path: &Path) -> Option<String> {
        self.check_read_chain(path).0
    }

    fn classify_read_block(
        &self,
        raw: &str,
        local: &Path,
        candidates: &[PathBuf],
        traversed_symlinks: &[PathBuf],
        hit_hop_limit: bool,
    ) -> Option<String> {
        let matches_bases = |bases: &[String]| {
            candidates.iter().any(|candidate| {
                matches_any_base(
                    &deny_key(candidate, self.windows, self.fold_case),
                    bases,
                    self.windows,
                )
            })
        };
        let reason = if is_device_path(&normalize_path_lexical(local))
            || candidates.iter().any(|candidate| is_device_path(candidate))
        {
            "is a device or process file: reading it can hang or leak process state."
        } else if matches_bases(&self.hub_bases) {
            "is an internal skills hub cache file; use skills_list or skill_view instead."
        } else if matches_bases(&self.credential_bases)
            || self.matches_unreadable_profile(candidates, traversed_symlinks)
        {
            "is a Hermes credential store and cannot be read directly."
        } else if candidates.iter().any(|candidate| {
            is_nt_namespace_or_remote_unc(&candidate.to_string_lossy(), self.windows)
        }) {
            return Some(nt_namespace_block_message(raw));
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

    fn matches_unreadable_profile(
        &self,
        candidates: &[PathBuf],
        traversed_symlinks: &[PathBuf],
    ) -> bool {
        if self.unreadable_profile_roots.is_empty() {
            return false;
        }
        if candidates.iter().any(|candidate| {
            let key = deny_key(candidate, self.windows, self.fold_case);
            is_under_unreadable_profile_root(&key, &self.unreadable_profile_roots, self.windows)
        }) {
            return true;
        }
        let bases = self.collect_unreadable_profile_bases(traversed_symlinks);
        !bases.is_empty()
            && candidates.iter().any(|candidate| {
                matches_any_base(
                    &deny_key(candidate, self.windows, self.fold_case),
                    &bases,
                    self.windows,
                )
            })
    }

    fn collect_unreadable_profile_bases(&self, traversed_symlinks: &[PathBuf]) -> Vec<String> {
        if self.unreadable_profile_roots.is_empty() || traversed_symlinks.is_empty() {
            return Vec::new();
        }
        let mut bases = Vec::new();
        for link in traversed_symlinks {
            let key = deny_key(link, self.windows, self.fold_case);
            let Some(rest) =
                unreadable_profile_rel(&key, &self.unreadable_profile_roots, self.windows)
            else {
                continue;
            };
            let (chain, hit_limit) = resolve_path_chain_for(link, self.windows);
            if chain_has_unsafe_target(&chain, hit_limit, self.windows) {
                continue;
            }
            let target = chain
                .last()
                .expect("resolve_path_chain_for returns at least one path");
            self.push_profile_link_bases(rest, target, &mut bases);
        }
        bases
    }

    fn push_profile_link_bases(&self, rest: &str, target: &Path, bases: &mut Vec<String>) {
        let sep = if self.windows { '\\' } else { '/' };
        let prefix = if let Some((_, rel)) = rest.split_once(sep) {
            if matches_credential_rel(rel, sep) {
                bases.push(deny_key(target, self.windows, self.fold_case));
                return;
            }
            Some(rel)
        } else {
            None
        };
        for name in CREDENTIAL_DIRS.iter().chain(CREDENTIAL_FILES.iter()) {
            let Some(rel) = (match prefix {
                None => Some(*name),
                Some(prefix) => credential_suffix(name, prefix, sep),
            }) else {
                continue;
            };
            let resolved = resolve_for(&home_path(target, rel), self.windows);
            bases.push(deny_key(&resolved, self.windows, self.fold_case));
        }
    }

    /// Fast read-safety check for a single pre-resolved directory entry (such
    /// as a non-symlink entry inside a directory whose canonical path is known).
    pub fn is_resolved_entry_blocked(&self, resolved_entry: &Path, is_dir: bool) -> bool {
        self.is_resolved_entry_blocked_with(resolved_entry, is_dir, &[])
    }

    /// Like [`Self::is_resolved_entry_blocked`], also denying entries under
    /// `extra_bases` discovered along the listed directory's symlink chain.
    pub fn is_resolved_entry_blocked_with(
        &self,
        resolved_entry: &Path,
        is_dir: bool,
        extra_bases: &[String],
    ) -> bool {
        if is_device_path(resolved_entry) {
            return true;
        }
        let target = deny_key(resolved_entry, self.windows, self.fold_case);
        matches_any_base(&target, &self.hub_bases, self.windows)
            || matches_any_base(&target, &self.credential_bases, self.windows)
            || matches_any_base(&target, extra_bases, self.windows)
            || is_under_unreadable_profile_root(
                &target,
                &self.unreadable_profile_roots,
                self.windows,
            )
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

fn unreadable_profile_rel<'a>(
    key: &'a str,
    unreadable_roots: &[String],
    windows: bool,
) -> Option<&'a str> {
    let sep = if windows { '\\' } else { '/' };
    unreadable_roots.iter().find_map(|root| {
        key.strip_prefix(root.as_str())
            .and_then(|rest| rest.strip_prefix(sep))
            .filter(|rest| !rest.is_empty())
    })
}

fn strip_rel_prefix<'a>(path: &'a str, base_slash: &str, sep: char) -> Option<&'a str> {
    let mut rem = path;
    for (idx, part) in base_slash.split('/').enumerate() {
        if idx > 0 {
            rem = rem.strip_prefix(sep)?;
        }
        rem = rem.strip_prefix(part)?;
    }
    Some(rem)
}

fn matches_credential_rel(cred_rel: &str, sep: char) -> bool {
    CREDENTIAL_DIRS
        .iter()
        .chain(CREDENTIAL_FILES.iter())
        .any(|base| {
            strip_rel_prefix(cred_rel, base, sep)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(sep))
        })
}

fn credential_suffix<'a>(name: &'a str, prefix: &str, sep: char) -> Option<&'a str> {
    let mut rem = name;
    for part in prefix.split(sep) {
        rem = rem.strip_prefix(part)?.strip_prefix('/')?;
    }
    Some(rem)
}

fn is_under_unreadable_profile_root(
    target: &str,
    unreadable_roots: &[String],
    windows: bool,
) -> bool {
    let sep = if windows { '\\' } else { '/' };
    unreadable_profile_rel(target, unreadable_roots, windows)
        .and_then(|rest| rest.split_once(sep))
        .is_some_and(|(profile, cred_rel)| {
            !profile.is_empty() && matches_credential_rel(cred_rel, sep)
        })
}

fn is_project_env_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| PROJECT_ENV_NAMES.contains(&fold(&name.to_string_lossy()).as_str()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileEntryKind {
    Dir,
    LinkOrReparse,
    Other,
}

type ProfileDirEntry = std::io::Result<(PathBuf, std::io::Result<ProfileEntryKind>)>;

trait InstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool);
    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>>;
    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool>;
}

struct RealInstallFs;

#[cfg(windows)]
fn is_link_or_reparse(ft: std::fs::FileType) -> bool {
    !ft.is_file()
}

#[cfg(not(windows))]
fn is_link_or_reparse(ft: std::fs::FileType) -> bool {
    ft.is_symlink()
}

impl InstallFs for RealInstallFs {
    fn resolve_chain(&mut self, path: &Path, windows: bool) -> (Vec<PathBuf>, bool) {
        resolve_path_chain_for(path, windows)
    }

    fn read_dir(&mut self, dir: &Path) -> std::io::Result<Vec<ProfileDirEntry>> {
        let entries = std::fs::read_dir(dir)?;
        Ok(entries
            .map(|res| {
                res.map(|entry| {
                    let kind = entry.file_type().map(|ft| {
                        if ft.is_dir() {
                            ProfileEntryKind::Dir
                        } else if is_link_or_reparse(ft) {
                            ProfileEntryKind::LinkOrReparse
                        } else {
                            ProfileEntryKind::Other
                        }
                    });
                    (entry.path(), kind)
                })
            })
            .collect())
    }

    fn is_dir(&mut self, path: &Path) -> std::io::Result<bool> {
        std::fs::metadata(path).map(|m| m.is_dir())
    }
}

fn chain_has_unsafe_target(chain: &[PathBuf], hit_hop_limit: bool, windows: bool) -> bool {
    hit_hop_limit
        || chain
            .iter()
            .any(|hop| is_nt_namespace_or_remote_unc(&hop.to_string_lossy(), windows))
}

fn install_root_for(spelt: &Path, fold_case: bool) -> &Path {
    match spelt.parent() {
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
        _ => spelt,
    }
}

fn record_unreadable_profiles(
    unreadable_roots: &mut Vec<PathBuf>,
    profiles_dir: &Path,
    profiles_chain: &[PathBuf],
) {
    push_unique(unreadable_roots, profiles_dir.to_path_buf());
    for hop in profiles_chain {
        push_unique(unreadable_roots, hop.clone());
    }
}

fn inspect_profile_entry(
    entry: ProfileDirEntry,
    windows: bool,
    fs: &mut dyn InstallFs,
    homes: &mut Vec<PathBuf>,
) -> bool {
    let Ok((entry_path, kind_res)) = entry else {
        return false;
    };
    let Ok(kind) = kind_res else {
        return false;
    };
    if kind == ProfileEntryKind::Other {
        return true;
    }
    let (entry_chain, entry_hit_limit) = fs.resolve_chain(&entry_path, windows);
    if chain_has_unsafe_target(&entry_chain, entry_hit_limit, windows) {
        return true;
    }
    let target = entry_chain.last().unwrap_or(&entry_path);
    match fs.is_dir(target) {
        Ok(true) => {
            push_unique(homes, target.to_path_buf());
            true
        }
        Ok(false) => true,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            true
        }
        Err(_) => false,
    }
}

/// The active home, the install root and every profile home under it: a profile's
/// credentials are as private as the root's (`--profile` and the gateway set
/// `HERMES_HOME` to either). The root is the grandparent of a home inside `profiles`,
/// read from the path as given, made absolute and with `.` and `..` folded away
/// without following links (so `profiles/work/../other` still shows `profiles`, and a
/// profile folder that links elsewhere still finds it); each home is resolved afterwards.
fn install_homes_with(
    hermes_home: &Path,
    windows: bool,
    fold_case: bool,
    fs: &mut dyn InstallFs,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut homes = Vec::new();
    if is_nt_namespace_or_remote_unc(&hermes_home.to_string_lossy(), windows) {
        push_unique(&mut homes, hermes_home.to_path_buf());
        return (homes, Vec::new());
    }
    let spelt = normalize_path_lexical(
        &std::path::absolute(hermes_home).unwrap_or_else(|_| hermes_home.to_path_buf()),
    );
    let root = install_root_for(&spelt, fold_case);
    push_unique(&mut homes, resolve_for(hermes_home, windows));
    push_unique(&mut homes, resolve_for(root, windows));

    let profiles_dir = root.join("profiles");
    let mut unreadable_roots = Vec::new();
    let (profiles_chain, profiles_hit_limit) = fs.resolve_chain(&profiles_dir, windows);
    if chain_has_unsafe_target(&profiles_chain, profiles_hit_limit, windows) {
        if profiles_hit_limit {
            push_unique(&mut unreadable_roots, profiles_dir);
        }
        return (homes, unreadable_roots);
    }

    let resolved_profiles = profiles_chain.last().unwrap_or(&profiles_dir);
    let entries = match fs.read_dir(resolved_profiles) {
        Ok(entries) => entries,
        Err(err) => {
            if !matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                record_unreadable_profiles(&mut unreadable_roots, &profiles_dir, &profiles_chain);
            }
            return (homes, unreadable_roots);
        }
    };

    for entry in entries {
        if !inspect_profile_entry(entry, windows, fs, &mut homes) {
            record_unreadable_profiles(&mut unreadable_roots, &profiles_dir, &profiles_chain);
        }
    }
    (homes, unreadable_roots)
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
