//! Read guard for local files the agent sends to a provider: a port of upstream
//! Hermes's `get_read_block_error` (`agent/file_safety.py`), which its
//! `raise_if_read_blocked` wraps. It checks paths only, so it is defence in depth:
//! the terminal tool can still read these files.

use std::path::{Path, PathBuf};

#[path = "file_safety_path.rs"]
mod path_guard;
#[path = "file_safety_profiles.rs"]
mod profiles;

pub use path_guard::{
    canonical_local_io_path, canonical_local_io_path_for, normalize_path_lexical,
    resolve_path_chain,
};
use path_guard::{
    is_nt_namespace_or_remote_unc, local_drive_spelling, nt_namespace_block_message, resolve_for,
    resolve_path_chain_detailed_for, ResolvedPathChain,
};
#[cfg(test)]
use path_guard::{
    resolve_chain_from, resolve_chain_with, resolve_path_chain_for, ChainFs, MAX_SYMLINK_HOPS,
};
#[cfg(all(test, unix))]
use profiles::RealInstallFs;
use profiles::{
    install_homes_with, is_under_unreadable_profile_root as under_unreadable_root,
    matches_any_credential_store_path, RealInstallFs as DefaultInstallFs,
};
#[cfg(test)]
use profiles::{
    is_under_unreadable_profile_root, InstallFs, ProfileDirEntry, ProfileEntryKind, ResolveBudget,
};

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
        Self::for_home_with(hermes_home, windows, fold_case, &mut DefaultInstallFs)
    }

    fn for_home_with(
        hermes_home: &Path,
        windows: bool,
        fold_case: bool,
        fs: &mut dyn profiles::InstallFs,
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
    ) -> (Option<String>, Vec<PathBuf>, Vec<String>) {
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
        let mut chain = resolve_path_chain_detailed_for(&local, self.windows);
        let (error, extra_bases) = self.classify_read_block(&raw, &local, &mut chain);
        (error, chain.candidates, extra_bases)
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
        self.check_read_chain_detailed(dir)
    }

    pub fn read_block_error(&self, path: &Path) -> Option<String> {
        self.check_read_chain(path).0
    }

    fn classify_unreadable_or_env(
        &self,
        chain: &mut ResolvedPathChain,
    ) -> Result<Vec<String>, String> {
        let (matched, extra_bases, hit_limit) = self.matches_unreadable_profile(
            &chain.candidates,
            &chain.traversed_symlinks,
            &mut chain.hops_left,
            &mut chain.link_cache,
        );
        if hit_limit {
            return Err("exceeds the symlink resolution limit.".into());
        }
        if matched {
            return Err("is a Hermes credential store and cannot be read directly.".into());
        }
        if chain
            .candidates
            .iter()
            .any(|candidate| !candidate.is_dir() && is_project_env_name(candidate))
        {
            return Err("is a secret-bearing environment file; read .env.example instead.".into());
        }
        Ok(extra_bases)
    }

    fn classify_read_block(
        &self,
        raw: &str,
        local: &Path,
        chain: &mut ResolvedPathChain,
    ) -> (Option<String>, Vec<String>) {
        let candidates = &chain.candidates;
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
            "is a device or process file: reading it can hang or leak process state.".into()
        } else if matches_bases(&self.hub_bases) {
            "is an internal skills hub cache file; use skills_list or skill_view instead.".into()
        } else if matches_bases(&self.credential_bases) {
            "is a Hermes credential store and cannot be read directly.".into()
        } else if candidates.iter().any(|candidate| {
            is_nt_namespace_or_remote_unc(&candidate.to_string_lossy(), self.windows)
        }) {
            return (Some(nt_namespace_block_message(raw)), Vec::new());
        } else if chain.hit_hop_limit {
            "exceeds the symlink resolution limit.".into()
        } else {
            match self.classify_unreadable_or_env(chain) {
                Ok(extra_bases) => return (None, extra_bases),
                Err(reason) => reason,
            }
        };
        (Some(format!("Access denied: {raw} {reason}")), Vec::new())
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
            || (!self.unreadable_profile_roots.is_empty()
                && (under_unreadable_root(&target, &self.unreadable_profile_roots, self.windows)
                    || matches_any_credential_store_path(&target, self.windows)))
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
/// on Windows, using backslashes on Windows, and folded for case where the file
/// system ignores it.
fn deny_key(path: &Path, windows: bool, fold_case: bool) -> String {
    let raw = path.to_string_lossy();
    let normalized = if windows {
        std::borrow::Cow::Owned(raw.replace('/', "\\"))
    } else {
        raw
    };
    let unprefixed = match normalized.strip_prefix(r"\\?\") {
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
        _ => std::borrow::Cow::Borrowed(normalized.as_ref()),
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
