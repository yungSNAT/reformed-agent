//! Outbound media delivery path validation and credential exclusion policy.
//!
//! Validates local file paths before platform adapters attach and transmit
//! them, resolving symlinks and denying system directories, home credential
//! paths, and sensitive agent home files.

use std::env;
use std::fs;
use std::iter;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub(super) const MEDIA_DELIVERY_ALLOW_DIRS_ENV: &str = "HERMES_MEDIA_ALLOW_DIRS";
pub(super) const MEDIA_DELIVERY_TRUST_RECENT_ENV: &str = "HERMES_MEDIA_TRUST_RECENT_FILES";
pub(super) const MEDIA_DELIVERY_TRUST_RECENT_SECONDS_ENV: &str =
    "HERMES_MEDIA_TRUST_RECENT_SECONDS";
pub(super) const MEDIA_DELIVERY_STRICT_ENV: &str = "HERMES_MEDIA_DELIVERY_STRICT";
pub(super) const MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS: u64 = 600;

/// System directory prefixes that media delivery never reads from.
pub const MEDIA_DELIVERY_DENIED_PREFIXES: &[&str] = &[
    "/etc", "/proc", "/sys", "/dev", "/root", "/boot", "/var/log", "/var/lib", "/var/run",
];

/// Home-relative credential directories and dotfiles blocked from media delivery.
pub const MEDIA_DELIVERY_DENIED_HOME_SUBPATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".config",
    ".azure",
    ".gcloud",
    ".claude",
    ".claude.json",
    ".codex",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "Library/Keychains",
];

/// Sensitive files inside the agent home directory blocked from media delivery.
pub const MEDIA_DELIVERY_DENIED_HERMES_FILES: &[&str] = &[
    ".env",
    "auth.json",
    "credentials",
    "config.yaml",
    "mcp_auth.json",
];

#[derive(Debug, Clone)]
pub(super) struct MediaDeliveryPolicy {
    pub(super) home: Option<PathBuf>,
    pub(super) hermes_home: PathBuf,
    pub(super) hermes_root: Option<PathBuf>,
    pub(super) allowed_roots: Vec<PathBuf>,
    pub(super) denied_prefixes: Vec<PathBuf>,
    pub(super) strict_mode: bool,
    pub(super) recent_window: Duration,
}

impl MediaDeliveryPolicy {
    pub(super) fn from_env() -> Self {
        let home = current_user_home();
        let hermes_home = hermes_config::hermes_home();
        let hermes_root = home.as_ref().map(|dir| dir.join(".hermes"));

        let mut allowed_roots = vec![PathBuf::from(super::default_cache_dir())];
        allowed_roots.extend(hermes_media_cache_roots(&hermes_home));
        allowed_roots.extend(extra_media_allow_roots_from_env());

        Self {
            home,
            hermes_home,
            hermes_root,
            allowed_roots,
            denied_prefixes: MEDIA_DELIVERY_DENIED_PREFIXES
                .iter()
                .map(PathBuf::from)
                .collect(),
            strict_mode: truthy_env(MEDIA_DELIVERY_STRICT_ENV, false),
            recent_window: media_delivery_recency_window_from_env(),
        }
    }
}

fn current_user_home() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn hermes_media_cache_roots(hermes_home: &Path) -> Vec<PathBuf> {
    [
        "image_cache",
        "audio_cache",
        "video_cache",
        "document_cache",
        "browser_screenshots",
        "cache/images",
        "cache/audio",
        "cache/videos",
        "cache/documents",
        "cache/screenshots",
    ]
    .into_iter()
    .map(|subpath| hermes_home.join(subpath))
    .collect()
}

const MEDIA_DELIVERY_PATH_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

pub(super) fn parse_media_allow_roots(raw: &str, home: Option<&Path>) -> Vec<PathBuf> {
    raw.split(MEDIA_DELIVERY_PATH_SEPARATOR)
        .flat_map(|chunk| chunk.split(','))
        .map(str::trim)
        .filter(|chunk| !chunk.is_empty())
        .filter_map(|chunk| expand_home_path(chunk, home))
        .filter(|path| path.is_absolute())
        .collect()
}

pub(super) fn extra_media_allow_roots_from_env() -> Vec<PathBuf> {
    let raw = env::var_os(MEDIA_DELIVERY_ALLOW_DIRS_ENV).unwrap_or_default();
    parse_media_allow_roots(&raw.to_string_lossy(), current_user_home().as_deref())
}

pub(super) fn parse_truthy_flag(raw: &str, default: bool) -> bool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" | "" => false,
        _ => default,
    }
}

pub(super) fn truthy_env(name: &str, default: bool) -> bool {
    match env::var(name) {
        Ok(raw) => parse_truthy_flag(&raw, default),
        Err(_) => default,
    }
}

pub(super) fn parse_recency_window(trust_recent: bool, raw_seconds: Option<&str>) -> Duration {
    if !trust_recent {
        return Duration::ZERO;
    }
    let seconds = raw_seconds
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS as f64);
    Duration::from_secs_f64(seconds)
}

pub(super) fn media_delivery_recency_window_from_env() -> Duration {
    let trust_recent = truthy_env(MEDIA_DELIVERY_TRUST_RECENT_ENV, true);
    let raw_seconds = env::var(MEDIA_DELIVERY_TRUST_RECENT_SECONDS_ENV).ok();
    parse_recency_window(trust_recent, raw_seconds.as_deref())
}

pub(super) fn expand_home_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if raw.contains('\0') {
        return None;
    }
    if raw == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map(|dir| dir.join(rest));
    }
    Some(PathBuf::from(raw))
}

fn strip_matching_quote_pair(candidate: &str) -> &str {
    for quote in ['`', '"', '\''] {
        if let Some(inner) = candidate
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner.trim();
        }
    }
    candidate
}

pub(super) fn strip_model_path_wrapping(raw: &str) -> Option<String> {
    let candidate = raw.trim();
    if candidate.is_empty() || candidate.contains('\0') {
        return None;
    }
    let unwrapped = strip_matching_quote_pair(candidate)
        .trim_start_matches(['`', '"', '\''])
        .trim_end_matches(['`', '"', '\'', ',', '.', ';', ':', ')', '}', ']'])
        .trim();
    (!unwrapped.is_empty()).then(|| unwrapped.to_string())
}

pub(super) fn canonicalize_or_absolute(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = fs::canonicalize(path) {
        return Some(canonical);
    }
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    env::current_dir().ok().map(|cwd| cwd.join(path))
}

pub(super) fn media_delivery_denied_paths(policy: &MediaDeliveryPolicy) -> Vec<PathBuf> {
    let mut denied = policy.denied_prefixes.clone();
    if let Some(home) = policy.home.as_ref() {
        denied.extend(
            MEDIA_DELIVERY_DENIED_HOME_SUBPATHS
                .iter()
                .map(|subpath| home.join(subpath)),
        );
    }
    for hermes_root in iter::once(&policy.hermes_home).chain(policy.hermes_root.iter()) {
        denied.extend(
            MEDIA_DELIVERY_DENIED_HERMES_FILES
                .iter()
                .map(|file| hermes_root.join(file)),
        );
    }
    denied
}

fn path_under_allowed_root(resolved: &Path, allowed_roots: &[PathBuf]) -> bool {
    allowed_roots
        .iter()
        .filter_map(|root| canonicalize_or_absolute(root))
        .any(|root| resolved == root || resolved.starts_with(&root))
}

pub(super) fn path_under_denied_prefix(resolved: &Path, policy: &MediaDeliveryPolicy) -> bool {
    let home = policy.home.as_deref().and_then(canonicalize_or_absolute);

    media_delivery_denied_paths(policy)
        .into_iter()
        .filter_map(|denied| canonicalize_or_absolute(&denied))
        .filter(|denied| resolved == denied || resolved.starts_with(denied))
        // Root-run gateways have $HOME=/root; the home tree itself can contain
        // legitimate deliverables, while credential subpaths remain separate
        // more-specific denylist entries.
        .any(|denied| home.as_deref() != Some(denied.as_path()))
}

pub(super) fn file_is_recently_produced(path: &Path, window: Duration) -> bool {
    if window.is_zero() {
        return false;
    }
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age <= window)
}

fn resolve_candidate_regular_file(path: &str, home: Option<&Path>) -> Option<PathBuf> {
    let candidate = strip_model_path_wrapping(path)?;
    let expanded = expand_home_path(&candidate, home)?;
    if !expanded.is_absolute() {
        return None;
    }
    let resolved = fs::canonicalize(&expanded).ok()?;
    resolved.is_file().then_some(resolved)
}

pub(super) fn validate_media_delivery_path_with_policy(
    path: &str,
    policy: &MediaDeliveryPolicy,
) -> Option<PathBuf> {
    let resolved = resolve_candidate_regular_file(path, policy.home.as_deref())?;
    if path_under_allowed_root(&resolved, &policy.allowed_roots) {
        return Some(resolved);
    }
    if path_under_denied_prefix(&resolved, policy) {
        return None;
    }
    let permitted =
        !policy.strict_mode || file_is_recently_produced(&resolved, policy.recent_window);
    permitted.then_some(resolved)
}

/// Return a safe absolute file path for native platform media delivery.
///
/// Default mode accepts existing regular files outside credential and system
/// deny paths. Strict mode (`HERMES_MEDIA_DELIVERY_STRICT=1`) requires either a
/// Hermes/operator allow root or a freshly-produced file inside the recency
/// window. Symlinks are resolved before allow/deny checks.
#[must_use]
pub fn validate_media_delivery_path(path: &str) -> Option<PathBuf> {
    validate_media_delivery_path_with_policy(path, &MediaDeliveryPolicy::from_env())
}

#[cfg(test)]
#[path = "delivery_policy_tests.rs"]
mod tests;
