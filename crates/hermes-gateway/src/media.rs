// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Media caching for images, audio, and documents.
//!
//! Downloads and caches media files locally to avoid repeated downloads
//! and to enable sending files through platform APIs that require local paths.

use std::collections::HashSet;
use std::fs::Metadata;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tracing::debug;

use hermes_config::file_safety;
use hermes_config::paths::{
    auth_json_override, standard_agent_homes, HOME_TOKEN_FOLDERS, HOME_TOKEN_SOURCES,
    SENSITIVE_HERMES_PATHS, SENSITIVE_HOME_FILES,
};
use hermes_core::errors::GatewayError;
use hermes_core::sync::MutexExt;
use hermes_tools::tools::url_safety::{is_safe_url, CheckedFetchPolicy, SafePublicDnsResolver};

pub const SUPPORTED_DOCUMENT_TYPES: &[(&str, &str)] = &[
    (".pdf", "application/pdf"),
    (".md", "text/markdown"),
    (".txt", "text/plain"),
    (".csv", "text/csv"),
    (".json", "application/json"),
    (
        ".docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    (
        ".xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    (
        ".pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    (".zip", "application/zip"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedMedia {
    pub kind: String,
    pub media_type: String,
    pub path: PathBuf,
    pub display_name: String,
}

impl CachedMedia {
    pub fn context_note(&self) -> String {
        format!(
            "{} cached at {} ({})",
            self.display_name,
            self.path.display(),
            self.media_type
        )
    }
}

// ---------------------------------------------------------------------------
// MediaCacheConfig
// ---------------------------------------------------------------------------

/// Default cap for a single inbound/downloaded media payload.
///
/// This bounds the in-memory and on-disk blast radius of hostile media links or
/// unusually large platform uploads while keeping ordinary images, voice notes,
/// and short clips well inside the default.
pub const DEFAULT_INBOUND_MEDIA_MAX_BYTES: u64 = 128 * 1024 * 1024;

/// Configuration for the media cache.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaCacheConfig {
    /// Directory where cached files are stored.
    #[serde(default = "default_cache_dir")]
    pub cache_dir: String,

    /// Maximum total cache size in bytes (0 = unlimited).
    #[serde(default)]
    pub max_size: u64,

    /// Time-to-live for cached files in seconds (0 = no expiry).
    #[serde(default)]
    pub ttl_seconds: u64,

    /// Maximum size of a single downloaded file in bytes (0 = unlimited).
    #[serde(default)]
    pub max_file_size: u64,
}

impl Default for MediaCacheConfig {
    fn default() -> Self {
        Self {
            cache_dir: default_cache_dir(),
            max_size: 0,
            ttl_seconds: 0,
            max_file_size: DEFAULT_INBOUND_MEDIA_MAX_BYTES,
        }
    }
}

fn default_cache_dir() -> String {
    std::env::var("HERMES_MEDIA_CACHE_DIR")
        .unwrap_or_else(|_| "/tmp/hermes-media-cache".to_string())
}

const MEDIA_DELIVERY_ALLOW_DIRS_ENV: &str = "HERMES_MEDIA_ALLOW_DIRS";
const MEDIA_DELIVERY_TRUST_RECENT_ENV: &str = "HERMES_MEDIA_TRUST_RECENT_FILES";
const MEDIA_DELIVERY_TRUST_RECENT_SECONDS_ENV: &str = "HERMES_MEDIA_TRUST_RECENT_SECONDS";
const MEDIA_DELIVERY_STRICT_ENV: &str = "HERMES_MEDIA_DELIVERY_STRICT";
const MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS: u64 = 600;

const MEDIA_DELIVERY_DENIED_PREFIXES: &[&str] = &[
    "/etc", "/proc", "/sys", "/dev", "/root", "/boot", "/var/log", "/var/lib", "/var/run",
];

const MEDIA_DELIVERY_DENIED_HOME_SUBPATHS: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".config",
    ".azure",
    ".gcloud",
    "Library/Keychains",
];

/// Refused in an agent home besides `SENSITIVE_HERMES_PATHS`.
const MEDIA_DELIVERY_DENIED_HERMES_FILES: &[&str] = &["credentials", "config.yaml"];

#[derive(Debug, Clone)]
struct MediaDeliveryPolicy {
    /// The selected home, then the profile folder when it is another one.
    homes: Vec<PathBuf>,
    /// The home the environment names, the only one exempt from `denied_prefixes`.
    env_home: Option<PathBuf>,
    hermes_home: PathBuf,
    allowed_roots: Vec<PathBuf>,
    denied_prefixes: Vec<PathBuf>,
    strict_mode: bool,
    recent_window: Duration,
}

impl MediaDeliveryPolicy {
    fn from_env() -> Self {
        let hermes_home = hermes_config::hermes_home();

        let mut allowed_roots = vec![PathBuf::from(default_cache_dir())];
        allowed_roots.extend(hermes_media_cache_roots(&hermes_home));
        allowed_roots.extend(extra_media_allow_roots_from_env());

        Self {
            homes: hermes_config::paths::account_home_dirs(),
            env_home: hermes_config::paths::env_home_dir(),
            hermes_home,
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

fn extra_media_allow_roots_from_env() -> Vec<PathBuf> {
    let Some(raw) = std::env::var_os(MEDIA_DELIVERY_ALLOW_DIRS_ENV) else {
        return Vec::new();
    };
    let raw = raw.to_string_lossy();
    let home = hermes_config::paths::account_home_dir();
    let path_separator = if cfg!(windows) { ';' } else { ':' };
    raw.split(path_separator)
        .flat_map(|chunk| chunk.split(','))
        .map(str::trim)
        .filter(|chunk| !chunk.is_empty())
        .filter_map(|chunk| expand_home_path(chunk, home.as_deref()))
        .filter(|path| path.is_absolute())
        .collect()
}

fn truthy_env(name: &str, default: bool) -> bool {
    let Ok(raw) = std::env::var(name) else {
        return default;
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" | "" => false,
        _ => default,
    }
}

fn media_delivery_recency_window_from_env() -> Duration {
    if !truthy_env(MEDIA_DELIVERY_TRUST_RECENT_ENV, true) {
        return Duration::ZERO;
    }
    let seconds = std::env::var(MEDIA_DELIVERY_TRUST_RECENT_SECONDS_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS as f64);
    Duration::from_secs_f64(seconds)
}

fn expand_home_path(raw: &str, home: Option<&Path>) -> Option<PathBuf> {
    if raw.contains('\0') {
        return None;
    }
    if raw == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map(|home| home.join(rest));
    }
    Some(PathBuf::from(raw))
}

fn strip_model_path_wrapping(raw: &str) -> Option<String> {
    let mut candidate = raw.trim();
    if candidate.is_empty() || candidate.contains('\0') {
        return None;
    }

    if candidate.len() >= 2 {
        let first = candidate.chars().next().unwrap();
        let last = candidate.chars().last().unwrap();
        if first == last && matches!(first, '`' | '"' | '\'') {
            let start = first.len_utf8();
            let end = candidate.len() - last.len_utf8();
            candidate = candidate[start..end].trim();
        }
    }

    let candidate = candidate
        .trim_start_matches(['`', '"', '\''])
        .trim_end_matches(['`', '"', '\'', ',', '.', ';', ':', ')', '}', ']'])
        .trim();

    if candidate.is_empty() || candidate.contains('\0') {
        None
    } else {
        Some(candidate.to_string())
    }
}

fn canonicalize_or_absolute(path: &Path) -> Option<PathBuf> {
    canonicalize_or_absolute_for(path, cfg!(windows))
}

fn canonicalize_or_absolute_for(path: &Path, windows: bool) -> Option<PathBuf> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Some(canonical);
    }
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }
    if windows {
        let raw = path.to_string_lossy();
        let windows_rooted = raw.starts_with(r"\\")
            || matches!(
                raw.as_bytes(),
                [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic()
            );
        if windows_rooted {
            return Some(path.to_path_buf());
        }
    }
    std::env::current_dir().ok().map(|cwd| cwd.join(path))
}

fn media_delivery_denied_paths(policy: &MediaDeliveryPolicy) -> Vec<PathBuf> {
    let mut denied = policy.denied_prefixes.clone();
    denied.extend(auth_json_override());
    let home_paths = [
        MEDIA_DELIVERY_DENIED_HOME_SUBPATHS,
        SENSITIVE_HOME_FILES,
        HOME_TOKEN_SOURCES,
        HOME_TOKEN_FOLDERS,
    ]
    .concat();
    for home in &policy.homes {
        denied.extend(home_paths.iter().map(|subpath| home.join(subpath)));
    }
    let agent_paths = [MEDIA_DELIVERY_DENIED_HERMES_FILES, SENSITIVE_HERMES_PATHS].concat();
    let agent_homes = policy
        .homes
        .iter()
        .flat_map(|home| standard_agent_homes(home));
    for hermes_root in std::iter::once(policy.hermes_home.clone()).chain(agent_homes) {
        denied.extend(agent_paths.iter().map(|file| hermes_root.join(file)));
    }
    denied
}

fn path_under_denied_prefix(resolved: &Path, policy: &MediaDeliveryPolicy) -> bool {
    path_under_denied_prefix_for(
        resolved,
        policy,
        cfg!(windows),
        cfg!(any(windows, target_os = "macos")),
    )
}

fn path_under_denied_prefix_for(
    resolved: &Path,
    policy: &MediaDeliveryPolicy,
    windows: bool,
    fold_case: bool,
) -> bool {
    let target = file_safety::deny_key(resolved, windows, fold_case);
    let env_home = policy
        .env_home
        .as_deref()
        .and_then(|home| canonicalize_or_absolute_for(home, windows))
        .map(|home| file_safety::deny_key(&home, windows, false));

    for denied in media_delivery_denied_paths(policy) {
        let Some(resolved_denied) = canonicalize_or_absolute_for(&denied, windows) else {
            continue;
        };
        let denied_key = file_safety::deny_key(&resolved_denied, windows, fold_case);
        if !file_safety::matches_any_base(&target, std::slice::from_ref(&denied_key), windows) {
            continue;
        }
        // Root-run gateways have $HOME=/root; the home tree itself can contain
        // legitimate deliverables, while credential subpaths remain separate
        // more-specific denylist entries. A home known only from the OS profile
        // stays denied, as for a root service without $HOME. Compare exact case
        // so case-sensitive volumes cannot exempt a distinct entry that folds
        // to the same key, whilst preserving Windows drive and loopback mapping.
        if env_home.as_ref() == Some(&file_safety::deny_key(&resolved_denied, windows, false)) {
            continue;
        }
        return true;
    }

    false
}

fn file_is_recently_produced(path: &Path, window: Duration) -> bool {
    if window.is_zero() {
        return false;
    }
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age <= window)
}

fn validate_media_delivery_path_with_policy(
    path: &str,
    policy: &MediaDeliveryPolicy,
) -> Option<PathBuf> {
    let candidate = strip_model_path_wrapping(path)?;
    let expanded = expand_home_path(&candidate, policy.homes.first().map(PathBuf::as_path))?;
    if !expanded.is_absolute() {
        return None;
    }

    let resolved = std::fs::canonicalize(&expanded).ok()?;
    if !resolved.is_file() {
        return None;
    }

    // A credential that links out of a blocked folder is refused by its own name too.
    let named = std::fs::canonicalize(expanded.parent()?)
        .ok()?
        .join(expanded.file_name()?);
    if hermes_tools::credential_guard::is_protected_file(&resolved)
        || hermes_tools::credential_guard::is_protected_file(&named)
    {
        return None;
    }

    for root in &policy.allowed_roots {
        let Some(resolved_root) = canonicalize_or_absolute(root) else {
            continue;
        };
        if resolved == resolved_root || resolved.starts_with(&resolved_root) {
            return Some(resolved);
        }
    }

    if path_under_denied_prefix(&resolved, policy) || path_under_denied_prefix(&named, policy) {
        return None;
    }
    (!policy.strict_mode || file_is_recently_produced(&resolved, policy.recent_window))
        .then_some(resolved)
}

/// Return a safe absolute file path for native platform media delivery.
///
/// Default mode accepts existing regular files outside credential and system
/// deny paths. Protected credential files are refused even under allow roots.
/// Strict mode (`HERMES_MEDIA_DELIVERY_STRICT=1`) requires either a
/// Hermes/operator allow root or a freshly-produced file inside the recency
/// window. Symlinks are resolved before allow/deny checks.
pub fn validate_media_delivery_path(path: &str) -> Option<PathBuf> {
    validate_media_delivery_path_with_policy(path, &MediaDeliveryPolicy::from_env())
}

// ---------------------------------------------------------------------------
// MediaCache
// ---------------------------------------------------------------------------

/// Refuses a media download URL that fails the shared `url_safety` check.
pub(crate) fn check_media_url(url: &str) -> Result<(), String> {
    if is_safe_url(url) {
        Ok(())
    } else {
        Err(format!(
            "Blocked: '{url}' is invalid, could not be resolved, or targets a private or internal address"
        ))
    }
}

pub(crate) const MEDIA_PROXY_ENV_KEYS: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

fn extract_proxy_host(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let address = raw.split_once("://").map_or(raw, |(_, rest)| rest);
    url::Url::parse(&format!("http://{address}"))
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
}

/// `is_safe_url` lets this host resolve to a fake IP over https.
const QQ_MEDIA_HOST: &str = "multimedia.nt.qq.com.cn";

/// Proxy tools in fake-IP mode answer every name from `198.18.0.0/15`.
fn is_fake_ip(addr: &SocketAddr) -> bool {
    matches!(addr.ip().to_canonical(), IpAddr::V4(ip) if matches!(ip.octets(), [198, 18 | 19, ..]))
}

/// All of `found` for a proxy, else its fake IPs, else what `checked` allows.
async fn allow_or_check(
    is_proxy: bool,
    mut found: Vec<SocketAddr>,
    checked: Resolving,
) -> Result<Addrs, Box<dyn std::error::Error + Send + Sync>> {
    if !is_proxy {
        found.retain(is_fake_ip);
        if found.is_empty() {
            return checked.await;
        }
    }
    Ok(Box::new(found.into_iter()))
}

/// Connect-time DNS-pinning resolver for gateway media downloads.
///
/// Validates every resolved IP via [`SafePublicDnsResolver`] right before the
/// socket connects (eliminating DNS-rebinding TOCTOU between URL validation
/// and connection), while still allowing explicitly configured HTTP/SOCKS
/// proxies to resolve to private addresses.
pub(crate) struct MediaDnsResolver {
    inner: SafePublicDnsResolver,
    proxy_hosts: Vec<String>,
}

impl MediaDnsResolver {
    pub(crate) fn from_env() -> Self {
        Self::with_proxy(&crate::adapter::AdapterProxyConfig::default())
    }

    pub(crate) fn with_proxy(proxy: &crate::adapter::AdapterProxyConfig) -> Self {
        let configured = [&proxy.http_proxy, &proxy.socks_proxy];
        let ambient = MEDIA_PROXY_ENV_KEYS
            .iter()
            .filter_map(|key| std::env::var(key).ok());
        Self {
            inner: SafePublicDnsResolver::new(CheckedFetchPolicy::HonorPrivateUrlsConfig),
            proxy_hosts: configured
                .into_iter()
                .flatten()
                .cloned()
                .chain(ambient)
                .filter_map(|raw| extract_proxy_host(&raw))
                .collect(),
        }
    }

    fn is_configured_proxy_host(&self, name: &str) -> bool {
        self.proxy_hosts.contains(&name.to_ascii_lowercase())
    }

    /// What a client may connect to for `name`. Only a host with an exception runs `lookup`.
    fn resolve_with(
        &self,
        name: Name,
        lookup: impl std::future::Future<Output = std::io::Result<Vec<SocketAddr>>> + Send + 'static,
    ) -> Resolving {
        let is_proxy = self.is_configured_proxy_host(name.as_str());
        let has_exception = is_proxy || name.as_str().eq_ignore_ascii_case(QQ_MEDIA_HOST);
        let checked = self.inner.resolve(name);
        if !has_exception {
            return checked;
        }
        Box::pin(async move { allow_or_check(is_proxy, lookup.await?, checked).await })
    }
}

impl Resolve for MediaDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        self.resolve_with(name, async move {
            let found = tokio::net::lookup_host((host, 0)).await;
            found.map(|addrs| addrs.collect())
        })
    }
}

/// Follows a redirect only to a URL that passes the same check as the first
/// URL, so a public host cannot bounce a download onto an internal one, and
/// within reqwest's default limit. Paired with [`MediaDnsResolver`] on the
/// client so connect-time DNS rebinding is also blocked.
pub(crate) fn checked_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if is_safe_url(attempt.url().as_str()) {
            reqwest::redirect::Policy::default().redirect(attempt)
        } else {
            let target = attempt.url().to_string();
            attempt.error(format!(
                "Blocked: redirect to '{target}' is invalid, could not be resolved, or targets a private or internal address"
            ))
        }
    })
}

/// Manages local caching of media files downloaded from URLs.
pub struct MediaCache {
    /// Root directory for cached files.
    cache_dir: PathBuf,

    /// Maximum total cache size in bytes (0 = unlimited).
    max_size: u64,

    /// Time-to-live in seconds (0 = no expiry).
    ttl_seconds: u64,

    /// Maximum size of a single downloaded file in bytes (0 = unlimited).
    max_file_size: u64,

    /// HTTP client for downloading files.
    client: reqwest::Client,

    /// Lazily initialized byte-size tracker avoiding O(N) scans per write.
    size_tracker: CacheSizeTracker,
}

struct WalkStats {
    removed_files: u64,
    remaining_bytes: u64,
}

type TtlScanSpec = (
    u64,
    SystemTime,
    fn(&Metadata) -> std::io::Result<SystemTime>,
);

fn account_scanned_file(
    path: &Path,
    metadata: Option<Metadata>,
    ttl: Option<TtlScanSpec>,
    stats: &mut WalkStats,
) {
    let Some(metadata) = metadata else {
        return;
    };
    let expired = ttl.is_some_and(|(ttl_seconds, now, modified_of)| {
        modified_of(&metadata).is_ok_and(|modified| {
            now.duration_since(modified).unwrap_or_default().as_secs() > ttl_seconds
        })
    });
    if expired && std::fs::remove_file(path).is_ok() {
        stats.removed_files += 1;
    } else {
        stats.remaining_bytes = stats.remaining_bytes.saturating_add(metadata.len());
    }
}

fn scan_dir_sync(
    root: &Path,
    ttl: Option<TtlScanSpec>,
    exclude: &HashSet<PathBuf>,
) -> Result<WalkStats, GatewayError> {
    let mut stack = vec![root.to_path_buf()];
    let mut stats = WalkStats {
        removed_files: 0,
        remaining_bytes: 0,
    };

    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| {
            GatewayError::ConnectionFailed(format!("Failed to read directory {:?}: {}", dir, e))
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(cache_err("Failed to read directory entry"))?;
            match entry.file_type() {
                Ok(file_type) if file_type.is_dir() => stack.push(entry.path()),
                Ok(file_type) if file_type.is_file() => {
                    let path = entry.path();
                    if !exclude.contains(&path) {
                        account_scanned_file(&path, entry.metadata().ok(), ttl, &mut stats);
                    }
                }
                _ => {}
            }
        }
    }

    Ok(stats)
}

async fn scan_dir_async(
    root: PathBuf,
    ttl: Option<TtlScanSpec>,
    exclude: HashSet<PathBuf>,
) -> Result<WalkStats, GatewayError> {
    tokio::task::spawn_blocking(move || scan_dir_sync(&root, ttl, &exclude))
        .await
        .map_err(cache_err("Cache directory scan task failed"))?
}

#[derive(Default)]
struct SizeState {
    committed_bytes: u64,
    in_flight_bytes: u64,
    initialized: bool,
    recount_epoch: u64,
    cleanup_epoch: u64,
    active_temp_files: HashSet<PathBuf>,
}

impl SizeState {
    fn total_bytes(&self) -> u64 {
        self.committed_bytes.saturating_add(self.in_flight_bytes)
    }
}

struct CacheSizeTracker {
    state: Arc<Mutex<SizeState>>,
    /// Shared by writers during disk write/commit; held exclusively by directory
    /// scans so a scan cannot race with concurrent file creation or commits.
    io_lock: tokio::sync::RwLock<()>,
}

impl CacheSizeTracker {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(SizeState::default())),
            io_lock: tokio::sync::RwLock::new(()),
        }
    }

    fn is_initialized(&self) -> bool {
        self.state.lock_or_recover().initialized
    }

    fn current_total(&self) -> u64 {
        self.state.lock_or_recover().total_bytes()
    }

    fn snapshot_active_temp_files(&self) -> HashSet<PathBuf> {
        self.state.lock_or_recover().active_temp_files.clone()
    }

    fn epoch(&self, want_cleanup: bool) -> u64 {
        let state = self.state.lock_or_recover();
        if want_cleanup {
            state.cleanup_epoch
        } else {
            state.recount_epoch
        }
    }

    fn apply_scan(&self, remaining_bytes: u64, did_cleanup: bool) {
        let mut state = self.state.lock_or_recover();
        state.committed_bytes = remaining_bytes;
        state.initialized = true;
        state.recount_epoch = state.recount_epoch.wrapping_add(1);
        if did_cleanup {
            state.cleanup_epoch = state.cleanup_epoch.wrapping_add(1);
        }
    }

    fn record_commit_unreserved(&self, added: u64) {
        let mut state = self.state.lock_or_recover();
        if state.initialized {
            state.committed_bytes = state.committed_bytes.saturating_add(added);
        }
    }

    fn record_removed(&self, removed: u64) {
        let mut state = self.state.lock_or_recover();
        if state.initialized {
            state.committed_bytes = state.committed_bytes.saturating_sub(removed);
        }
    }

    fn new_empty_reservation(&self) -> SizeReservation<'_> {
        SizeReservation {
            tracker: self,
            reserved: 0,
            recounted: false,
        }
    }

    fn try_reserve(&self, incoming: u64, max_size: u64) -> Option<SizeReservation<'_>> {
        let mut state = self.state.lock_or_recover();
        if state
            .total_bytes()
            .checked_add(incoming)
            .is_none_or(|total| total > max_size)
        {
            return None;
        }
        state.in_flight_bytes = state.in_flight_bytes.saturating_add(incoming);
        Some(SizeReservation {
            tracker: self,
            reserved: incoming,
            recounted: false,
        })
    }

    async fn ensure_initialized(&self, cache_dir: &Path) {
        if self.is_initialized() {
            return;
        }
        let _guard = self.io_lock.write().await;
        if self.is_initialized() {
            return;
        }
        let excluded = self.snapshot_active_temp_files();
        if let Ok(stats) = scan_dir_async(cache_dir.to_path_buf(), None, excluded).await {
            self.apply_scan(stats.remaining_bytes, false);
        }
    }

    async fn rescan_if_stale(&self, cache_dir: &Path, epoch_before: u64, ttl_seconds: u64) {
        let want_cleanup = ttl_seconds > 0;
        let _guard = self.io_lock.write().await;
        if self.epoch(want_cleanup) == epoch_before {
            let ttl = want_cleanup.then(|| {
                (
                    ttl_seconds,
                    SystemTime::now(),
                    Metadata::modified as fn(&Metadata) -> std::io::Result<SystemTime>,
                )
            });
            let excluded = self.snapshot_active_temp_files();
            if let Ok(stats) = scan_dir_async(cache_dir.to_path_buf(), ttl, excluded).await {
                self.apply_scan(stats.remaining_bytes, want_cleanup);
            }
        }
    }

    async fn reserve_for_write(
        &self,
        cache_dir: &Path,
        incoming: u64,
        max_size: u64,
        ttl_seconds: u64,
    ) -> Result<SizeReservation<'_>, u64> {
        self.ensure_initialized(cache_dir).await;
        if let Some(reservation) = self.try_reserve(incoming, max_size) {
            return Ok(reservation);
        }

        let epoch_before = self.epoch(ttl_seconds > 0);
        self.rescan_if_stale(cache_dir, epoch_before, ttl_seconds)
            .await;
        self.try_reserve(incoming, max_size)
            .ok_or_else(|| self.current_total())
    }

    async fn grow_reservation(
        &self,
        reservation: &mut SizeReservation<'_>,
        cache_dir: &Path,
        delta: u64,
        max_size: u64,
    ) -> Result<(), u64> {
        if reservation.try_grow(delta, max_size) {
            return Ok(());
        }
        if !reservation.recounted {
            reservation.recounted = true;
            let epoch_before = self.epoch(false);
            self.rescan_if_stale(cache_dir, epoch_before, 0).await;
            if reservation.try_grow(delta, max_size) {
                return Ok(());
            }
        }
        Err(self.current_total().saturating_sub(reservation.reserved()))
    }
}

struct SizeReservation<'a> {
    tracker: &'a CacheSizeTracker,
    reserved: u64,
    recounted: bool,
}

impl SizeReservation<'_> {
    fn reserved(&self) -> u64 {
        self.reserved
    }

    fn try_grow(&mut self, delta: u64, max_size: u64) -> bool {
        let mut state = self.tracker.state.lock_or_recover();
        if state
            .total_bytes()
            .checked_add(delta)
            .is_none_or(|total| total > max_size)
        {
            return false;
        }
        state.in_flight_bytes = state.in_flight_bytes.saturating_add(delta);
        self.reserved = self.reserved.saturating_add(delta);
        true
    }

    fn commit(mut self, written_bytes: u64) {
        let mut state = self.tracker.state.lock_or_recover();
        state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
        if state.initialized {
            state.committed_bytes = state.committed_bytes.saturating_add(written_bytes);
        }
        self.reserved = 0;
    }
}

impl Drop for SizeReservation<'_> {
    fn drop(&mut self) {
        if self.reserved != 0 {
            let mut state = self.tracker.state.lock_or_recover();
            state.in_flight_bytes = state.in_flight_bytes.saturating_sub(self.reserved);
            self.reserved = 0;
        }
    }
}

struct TempFileGuard {
    path: Option<PathBuf>,
    active_temps: Option<Arc<Mutex<SizeState>>>,
}

impl TempFileGuard {
    #[cfg(test)]
    fn new(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            active_temps: None,
        }
    }

    fn tracked_locked(path: PathBuf, tracker: &CacheSizeTracker) -> Self {
        tracker
            .state
            .lock_or_recover()
            .active_temp_files
            .insert(path.clone());
        Self {
            path: Some(path),
            active_temps: Some(Arc::clone(&tracker.state)),
        }
    }

    async fn tracked(path: PathBuf, tracker: &CacheSizeTracker) -> Self {
        let _io_guard = tracker.io_lock.read().await;
        Self::tracked_locked(path, tracker)
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("temp file guard still armed")
    }

    fn disarm(&mut self) {
        if let Some(path) = self.path.take() {
            if let Some(state) = self.active_temps.take() {
                state.lock_or_recover().active_temp_files.remove(&path);
            }
        }
    }

    async fn remove_now(mut self) {
        if let Some(task) = self.start_removal() {
            let _ = task.await;
        }
    }

    fn start_removal(&mut self) -> Option<tokio::task::JoinHandle<()>> {
        let removal = TempFileRemoval {
            path: self.path.take()?,
            active_temps: self.active_temps.take(),
        };
        let handle = tokio::runtime::Handle::try_current().ok()?;
        Some(handle.spawn_blocking(move || drop(removal)))
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        drop(self.start_removal());
    }
}

// A stopped runtime can discard a queued task without running its body.
struct TempFileRemoval {
    path: PathBuf,
    active_temps: Option<Arc<Mutex<SizeState>>>,
}

impl Drop for TempFileRemoval {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        if let Some(state) = &self.active_temps {
            state.lock_or_recover().active_temp_files.remove(&self.path);
        }
    }
}

fn cache_err<E: std::fmt::Display>(context: &str) -> impl FnOnce(E) -> GatewayError + '_ {
    move |e| GatewayError::ConnectionFailed(format!("{context}: {e}"))
}

fn ensure_within(path: &Path, dir: &Path, safe_name: &str) -> Result<(), GatewayError> {
    if !is_path_within(path, dir) {
        return Err(GatewayError::ConnectionFailed(format!(
            "Refusing to cache file outside cache directory: {safe_name}"
        )));
    }
    Ok(())
}

impl MediaCache {
    /// Create a new `MediaCache` with the given configuration.
    pub fn new(config: &MediaCacheConfig) -> Result<Self, GatewayError> {
        let cache_dir = PathBuf::from(&config.cache_dir);

        // Create the cache directory if it doesn't exist
        std::fs::create_dir_all(&cache_dir).map_err(|e| {
            GatewayError::ConnectionFailed(format!(
                "Failed to create cache directory {:?}: {}",
                cache_dir, e
            ))
        })?;

        let client = reqwest::Client::builder()
            .redirect(checked_redirects())
            .dns_resolver(Arc::new(MediaDnsResolver::from_env()))
            .build()
            .map_err(cache_err("Failed to build HTTP client"))?;

        Ok(Self {
            cache_dir,
            max_size: config.max_size,
            ttl_seconds: config.ttl_seconds,
            max_file_size: config.max_file_size,
            client,
            size_tracker: CacheSizeTracker::new(),
        })
    }

    /// Create a `MediaCache` with default configuration.
    pub fn with_defaults() -> Result<Self, GatewayError> {
        Self::new(&MediaCacheConfig::default())
    }

    /// Cache an image from a URL.
    pub async fn cache_image(&self, url: &str, file_name: &str) -> Result<PathBuf, GatewayError> {
        self.cache_file(url, "images", file_name).await
    }

    /// Cache an audio file from a URL.
    pub async fn cache_audio(&self, url: &str, file_name: &str) -> Result<PathBuf, GatewayError> {
        self.cache_file(url, "audio", file_name).await
    }

    /// Cache a document from a URL.
    pub async fn cache_document(
        &self,
        url: &str,
        file_name: &str,
    ) -> Result<PathBuf, GatewayError> {
        self.cache_file(url, "documents", file_name).await
    }

    /// Cache document bytes under a safe, unique leaf filename.
    pub async fn cache_document_from_bytes(
        &self,
        data: &[u8],
        file_name: Option<&str>,
    ) -> Result<CachedMedia, GatewayError> {
        let display_name = safe_leaf_name(file_name.unwrap_or(""), "document");
        let media_type =
            mime_for_document_name(&display_name).unwrap_or("application/octet-stream");
        let path = self
            .write_bytes_to_cache("documents", data, &display_name)
            .await?;
        Ok(CachedMedia {
            kind: "document".to_string(),
            media_type: media_type.to_string(),
            path,
            display_name,
        })
    }

    /// Cache image/video/document bytes using MIME and extension hints.
    pub async fn cache_media_bytes(
        &self,
        data: &[u8],
        file_name: Option<&str>,
        mime_type: Option<&str>,
        default_kind: Option<&str>,
    ) -> Result<Option<CachedMedia>, GatewayError> {
        let display_name = safe_leaf_name(file_name.unwrap_or(""), "media");
        let ext = Path::new(&display_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()));
        let mime = mime_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .or_else(|| {
                ext.as_deref()
                    .and_then(mime_from_extension)
                    .map(str::to_string)
            })
            .or_else(|| {
                default_kind
                    .filter(|kind| *kind == "image")
                    .map(|_| "image/png".to_string())
            })
            .unwrap_or_else(|| "application/octet-stream".to_string());

        // The folders that media delivery trusts, so the agent can send a file back.
        let (kind, folder) = if mime.starts_with("image/") {
            if !looks_like_image(data, &mime) {
                return Ok(None);
            }
            ("image", "images")
        } else if mime.starts_with("audio/") {
            ("audio", "audio")
        } else if mime.starts_with("video/") {
            ("video", "videos")
        } else if document_mime_supported(&mime)
            || ext
                .as_deref()
                .and_then(mime_for_extension)
                .map(document_mime_supported)
                .unwrap_or(false)
        {
            ("document", "documents")
        } else {
            return Ok(None);
        };

        let path = self
            .write_bytes_to_cache(folder, data, &display_name)
            .await?;
        Ok(Some(CachedMedia {
            kind: kind.to_string(),
            media_type: mime,
            path,
            display_name,
        }))
    }

    async fn write_bytes_to_cache(
        &self,
        subdir: &str,
        data: &[u8],
        display_name: &str,
    ) -> Result<PathBuf, GatewayError> {
        let incoming = data.len() as u64;
        self.validate_max_file_size(incoming, "inbound media payload")?;
        let reservation = if self.max_size > 0 {
            Some(
                self.size_tracker
                    .reserve_for_write(&self.cache_dir, incoming, self.max_size, self.ttl_seconds)
                    .await
                    .map_err(|current_size| {
                        GatewayError::ConnectionFailed(format!(
                            "Cache size limit exceeded while caching {} (current={}, incoming={}, max={})",
                            display_name, current_size, data.len(), self.max_size
                        ))
                    })?,
            )
        } else {
            None
        };

        let dest_dir = self.cache_dir.join(subdir);
        fs::create_dir_all(&dest_dir)
            .await
            .map_err(cache_err("Failed to create cache subdirectory"))?;
        let safe_name = safe_leaf_name(display_name, "media");
        let dest_path = dest_dir.join(format!("{}-{}", uuid::Uuid::new_v4(), safe_name));
        ensure_within(&dest_path, &dest_dir, &safe_name)?;
        let _io_guard = self.size_tracker.io_lock.read().await;
        let mut file_guard = TempFileGuard::tracked_locked(dest_path.clone(), &self.size_tracker);
        if let Err(err) = fs::write(&dest_path, data).await {
            file_guard.remove_now().await;
            return Err(cache_err("Failed to create file")(err));
        }

        file_guard.disarm();
        match reservation {
            Some(res) => res.commit(incoming),
            None => self.size_tracker.record_commit_unreserved(incoming),
        }
        Ok(dest_path)
    }

    fn validate_max_file_size(&self, size: u64, context: &str) -> Result<(), GatewayError> {
        if self.max_file_size > 0 && size > self.max_file_size {
            return Err(GatewayError::ConnectionFailed(format!(
                "File too large for {}: {} bytes exceeds max_file_size {}",
                context, size, self.max_file_size
            )));
        }
        Ok(())
    }

    /// Generic file caching implementation.
    async fn cache_file(
        &self,
        url: &str,
        subdir: &str,
        file_name: &str,
    ) -> Result<PathBuf, GatewayError> {
        check_media_url(url).map_err(GatewayError::ConnectionFailed)?;
        self.cache_file_from_request(url, subdir, file_name, self.client.get(url))
            .await
    }

    async fn cache_file_from_request(
        &self,
        url: &str,
        subdir: &str,
        file_name: &str,
        request: reqwest::RequestBuilder,
    ) -> Result<PathBuf, GatewayError> {
        self.cache_file_from_request_with_modified(
            url,
            subdir,
            file_name,
            request,
            Metadata::modified,
        )
        .await
    }

    async fn is_fresh_cache_hit(
        &self,
        dest_path: &Path,
        modified_of: fn(&Metadata) -> std::io::Result<SystemTime>,
    ) -> bool {
        if self.ttl_seconds == 0 {
            return fs::try_exists(dest_path).await.unwrap_or(false);
        }
        let Ok(modified) = fs::metadata(dest_path).await.and_then(|m| modified_of(&m)) else {
            return false;
        };
        SystemTime::now()
            .duration_since(modified)
            .unwrap_or_default()
            .as_secs()
            < self.ttl_seconds
    }

    async fn send_download_request(
        &self,
        url: &str,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, GatewayError> {
        let response = request.send().await.map_err(|e| {
            // A refused redirect's reason is the error's source.
            let cause = std::error::Error::source(&e)
                .map(|cause| format!(": {cause}"))
                .unwrap_or_default();
            GatewayError::ConnectionFailed(format!("Failed to download {}: {}{}", url, e, cause))
        })?;

        if !response.status().is_success() {
            return Err(GatewayError::ConnectionFailed(format!(
                "HTTP {} when downloading {}",
                response.status(),
                url
            )));
        }

        if let Some(content_length) = response.content_length() {
            self.validate_max_file_size(content_length, "Content-Length")?;
        }
        Ok(response)
    }

    async fn reserve_stream_bytes(
        &self,
        reservation: &mut SizeReservation<'_>,
        safe_name: &str,
        incoming_total: u64,
        delta: u64,
    ) -> Result<(), GatewayError> {
        self.size_tracker
            .grow_reservation(reservation, &self.cache_dir, delta, self.max_size)
            .await
            .map_err(|current_size| {
                GatewayError::ConnectionFailed(format!(
                    "Cache size limit exceeded while caching {} (current={}, incoming={}, max={})",
                    safe_name, current_size, incoming_total, self.max_size
                ))
            })
    }

    async fn prepare_download_reservation(
        &self,
        content_length: Option<u64>,
        safe_name: &str,
    ) -> Result<Option<SizeReservation<'_>>, GatewayError> {
        if self.max_size == 0 {
            return Ok(None);
        }
        self.size_tracker.ensure_initialized(&self.cache_dir).await;
        let mut res = self.size_tracker.new_empty_reservation();
        if let Some(len) = content_length {
            self.reserve_stream_bytes(&mut res, safe_name, len, len)
                .await?;
        }
        Ok(Some(res))
    }

    async fn stream_download_to_temp(
        &self,
        mut response: reqwest::Response,
        safe_name: &str,
        tmp_path: &Path,
        reservation: &mut Option<SizeReservation<'_>>,
    ) -> Result<u64, GatewayError> {
        let mut file = fs::File::create(tmp_path)
            .await
            .map_err(cache_err("Failed to create file"))?;
        let mut total = 0u64;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(cache_err("Failed to read response body"))?
        {
            total = total.saturating_add(chunk.len() as u64);
            self.validate_max_file_size(total, "downloaded body")?;
            if let Some(res) = reservation.as_mut() {
                let extra = total.saturating_sub(res.reserved());
                if extra != 0 {
                    self.reserve_stream_bytes(res, safe_name, total, extra)
                        .await?;
                }
            }
            file.write_all(&chunk)
                .await
                .map_err(cache_err("Failed to write file"))?;
        }
        file.flush()
            .await
            .map_err(cache_err("Failed to flush file"))?;
        Ok(total)
    }

    async fn commit_downloaded_file(
        &self,
        mut tmp_guard: TempFileGuard,
        dest_path: &Path,
        written_bytes: u64,
        reservation: Option<SizeReservation<'_>>,
    ) -> Result<(), GatewayError> {
        let _io_guard = self.size_tracker.io_lock.write().await;
        if let Ok(meta) = fs::symlink_metadata(dest_path).await {
            if let Err(err) = fs::remove_file(dest_path).await {
                tmp_guard.remove_now().await;
                return Err(cache_err("Failed to replace existing cached file")(err));
            }
            if meta.file_type().is_file() {
                self.size_tracker.record_removed(meta.len());
            }
        }
        if let Err(err) = fs::rename(tmp_guard.path(), dest_path).await {
            tmp_guard.remove_now().await;
            return Err(cache_err("Failed to move cached file")(err));
        }
        tmp_guard.disarm();
        match reservation {
            Some(res) => res.commit(written_bytes),
            None => self.size_tracker.record_commit_unreserved(written_bytes),
        }
        Ok(())
    }

    async fn cache_file_from_request_with_modified(
        &self,
        url: &str,
        subdir: &str,
        file_name: &str,
        request: reqwest::RequestBuilder,
        modified_of: fn(&Metadata) -> std::io::Result<SystemTime>,
    ) -> Result<PathBuf, GatewayError> {
        let dest_dir = self.cache_dir.join(subdir);
        fs::create_dir_all(&dest_dir).await.map_err(|e| {
            GatewayError::ConnectionFailed(format!(
                "Failed to create cache subdirectory {:?}: {}",
                dest_dir, e
            ))
        })?;

        let safe_name = sanitize_file_name(file_name)?;
        let dest_path = dest_dir.join(&safe_name);
        ensure_within(&dest_path, &dest_dir, &safe_name)?;

        if self.is_fresh_cache_hit(&dest_path, modified_of).await {
            debug!("Cache hit for {}", file_name);
            return Ok(dest_path);
        }

        debug!("Downloading {} -> {:?}", url, dest_path);
        let response = self.send_download_request(url, request).await?;
        let mut reservation = self
            .prepare_download_reservation(response.content_length(), &safe_name)
            .await?;

        let tmp_path = dest_dir.join(format!(
            ".{}.{}.part",
            safe_name,
            uuid::Uuid::new_v4().simple()
        ));
        ensure_within(&tmp_path, &dest_dir, &safe_name)?;
        let tmp_guard = TempFileGuard::tracked(tmp_path, &self.size_tracker).await;

        let total = match self
            .stream_download_to_temp(response, &safe_name, tmp_guard.path(), &mut reservation)
            .await
        {
            Ok(total) => total,
            Err(err) => {
                tmp_guard.remove_now().await;
                return Err(err);
            }
        };

        self.commit_downloaded_file(tmp_guard, &dest_path, total, reservation)
            .await?;

        debug!("Cached {} -> {:?}", url, dest_path);
        Ok(dest_path)
    }

    /// Remove expired cached files based on TTL.
    pub async fn cleanup_expired(&self, ttl_seconds: u64) -> Result<u64, GatewayError> {
        if ttl_seconds == 0 {
            return Ok(0);
        }

        let _guard = self.size_tracker.io_lock.write().await;
        let excluded = self.size_tracker.snapshot_active_temp_files();
        let stats = scan_dir_async(
            self.cache_dir.clone(),
            Some((ttl_seconds, SystemTime::now(), Metadata::modified)),
            excluded,
        )
        .await?;
        self.size_tracker.apply_scan(stats.remaining_bytes, true);
        Ok(stats.removed_files)
    }

    /// Clean up expired files in a directory off the async runtime.
    #[cfg(test)]
    async fn cleanup_dir_with_modified(
        dir: &Path,
        ttl_seconds: u64,
        now: SystemTime,
        modified_of: fn(&Metadata) -> std::io::Result<SystemTime>,
    ) -> Result<WalkStats, GatewayError> {
        scan_dir_async(
            dir.to_path_buf(),
            Some((ttl_seconds, now, modified_of)),
            HashSet::new(),
        )
        .await
    }

    /// Calculate the total size of all cached files on disk.
    #[cfg(test)]
    async fn calculate_cache_size(&self) -> Result<u64, GatewayError> {
        let stats = scan_dir_async(self.cache_dir.clone(), None, HashSet::new()).await?;
        Ok(stats.remaining_bytes)
    }

    /// Get the cache directory path.
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }
}

fn sanitize_file_name(raw: &str) -> Result<String, GatewayError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GatewayError::ConnectionFailed(
            "File name must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(GatewayError::ConnectionFailed(format!(
            "Unsafe file name rejected: {}",
            trimmed
        )));
    }
    Ok(trimmed.to_string())
}

fn safe_leaf_name(raw: &str, fallback_stem: &str) -> String {
    let cleaned = raw.replace('\0', "");
    let leaf = Path::new(&cleaned)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .unwrap_or(fallback_stem);
    leaf.chars()
        .map(|ch| match ch {
            '/' | '\\' | '\0' => '_',
            _ => ch,
        })
        .collect()
}

fn mime_for_document_name(file_name: &str) -> Option<&'static str> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))?;
    mime_for_extension(&ext).filter(|mime| document_mime_supported(mime))
}

fn mime_from_extension(ext: &str) -> Option<&'static str> {
    let normalized = if ext.starts_with('.') {
        ext.to_ascii_lowercase()
    } else {
        format!(".{}", ext.to_ascii_lowercase())
    };
    match normalized.as_str() {
        ".png" => Some("image/png"),
        ".jpg" | ".jpeg" => Some("image/jpeg"),
        ".gif" => Some("image/gif"),
        ".webp" => Some("image/webp"),
        ".mp3" | ".mpeg" | ".mpga" => Some("audio/mpeg"),
        ".m4a" => Some("audio/mp4"),
        ".wav" => Some("audio/wav"),
        ".ogg" | ".oga" => Some("audio/ogg"),
        ".aac" => Some("audio/aac"),
        ".flac" => Some("audio/flac"),
        ".mp4" | ".m4v" => Some("video/mp4"),
        ".mov" => Some("video/quicktime"),
        _ => mime_for_extension(&normalized),
    }
}

fn mime_for_extension(ext: &str) -> Option<&'static str> {
    SUPPORTED_DOCUMENT_TYPES
        .iter()
        .find_map(|(known, mime)| (*known == ext).then_some(*mime))
}

fn document_mime_supported(mime: &str) -> bool {
    SUPPORTED_DOCUMENT_TYPES
        .iter()
        .any(|(_, supported)| *supported == mime)
}

fn looks_like_image(data: &[u8], mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => data.starts_with(&[0xff, 0xd8, 0xff]),
        "image/gif" => data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a"),
        "image/webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"),
        other if other.starts_with("image/svg") => false,
        _ => !data.is_empty(),
    }
}

fn is_path_within(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_cache_config_default() {
        let config = MediaCacheConfig::default();
        assert!(!config.cache_dir.is_empty());
        assert_eq!(config.max_size, 0);
        assert_eq!(config.ttl_seconds, 0);
        assert_eq!(config.max_file_size, DEFAULT_INBOUND_MEDIA_MAX_BYTES);
    }

    #[tokio::test]
    async fn media_cache_creates_dir() {
        let dir = tempfile::tempdir().unwrap();
        let config = MediaCacheConfig {
            cache_dir: dir.path().to_string_lossy().to_string(),
            max_size: 0,
            ttl_seconds: 0,
            max_file_size: 0,
        };
        let cache = MediaCache::new(&config).unwrap();
        assert!(cache.cache_dir().exists());
    }

    #[test]
    fn sanitize_file_name_rejects_path_traversal_patterns() {
        assert!(sanitize_file_name("../evil.txt").is_err());
        assert!(sanitize_file_name("..\\evil.txt").is_err());
        assert!(sanitize_file_name("/tmp/evil.txt").is_err());
        assert!(sanitize_file_name("subdir/file.txt").is_err());
        assert!(sanitize_file_name("safe.txt").is_ok());
    }

    #[tokio::test]
    async fn cache_document_from_bytes_preserves_safe_leaf_and_uniqueness() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(&MediaCacheConfig {
            cache_dir: dir.path().to_string_lossy().to_string(),
            max_size: 0,
            ttl_seconds: 0,
            max_file_size: 0,
        })
        .unwrap();

        let first = cache
            .cache_document_from_bytes(b"a", Some("../../report.pdf"))
            .await
            .unwrap();
        let second = cache
            .cache_document_from_bytes(b"b", Some("../../report.pdf"))
            .await
            .unwrap();

        assert_eq!(first.kind, "document");
        assert_eq!(first.media_type, "application/pdf");
        assert_eq!(first.display_name, "report.pdf");
        assert_ne!(first.path, second.path);
        assert!(first.path.starts_with(dir.path().join("documents")));
        assert_eq!(tokio::fs::read(first.path).await.unwrap(), b"a");
    }

    #[tokio::test]
    async fn cache_media_bytes_routes_supported_kinds_and_rejects_invalid_image() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(&MediaCacheConfig {
            cache_dir: dir.path().to_string_lossy().to_string(),
            max_size: 0,
            ttl_seconds: 0,
            max_file_size: 0,
        })
        .unwrap();
        let png_1px = [
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0,
        ];

        let image = cache
            .cache_media_bytes(&png_1px, Some("photo.png"), Some("image/png"), None)
            .await
            .unwrap()
            .expect("valid png");
        assert_eq!(image.kind, "image");
        assert_eq!(image.media_type, "image/png");

        let doc = cache
            .cache_media_bytes(b"%PDF-1.4", Some("report.pdf"), None, None)
            .await
            .unwrap()
            .expect("pdf");
        assert_eq!(doc.kind, "document");
        assert!(doc.context_note().contains("report.pdf"));

        let audio = cache
            .cache_media_bytes(
                b"mp4-aac-bytes",
                Some("audio_message.mp4"),
                Some("audio/mp4"),
                None,
            )
            .await
            .unwrap()
            .expect("audio/mp4");
        assert_eq!(audio.kind, "audio");
        assert_eq!(audio.media_type, "audio/mp4");
        assert!(audio.path.starts_with(dir.path().join("audio")));

        let m4a = cache
            .cache_media_bytes(b"m4a-bytes", Some("clip.m4a"), None, None)
            .await
            .unwrap()
            .expect("m4a extension");
        assert_eq!(m4a.kind, "audio");
        assert_eq!(m4a.media_type, "audio/mp4");

        let invalid = cache
            .cache_media_bytes(b"<html>", Some("bad.png"), Some("image/png"), None)
            .await
            .unwrap();
        assert!(invalid.is_none());
        assert!(looks_like_image(b"nonempty", "image/x-custom"));
    }

    #[tokio::test]
    async fn cache_media_bytes_evicts_expired_entries_before_failing_capacity() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(&MediaCacheConfig {
            cache_dir: dir.path().to_string_lossy().to_string(),
            max_size: 8,
            ttl_seconds: 1,
            max_file_size: 8,
        })
        .unwrap();
        let sub = dir.path().join("documents");
        std::fs::create_dir_all(&sub).unwrap();
        let stale = sub.join("old.pdf");
        std::fs::write(&stale, b"1234").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();

        // Exact capacity fit keeps existing files untouched.
        let first = cache
            .cache_document_from_bytes(b"5678", Some("a.pdf"))
            .await
            .unwrap();
        assert!(first.path.exists());
        assert!(stale.exists());

        // Exceeding capacity evicts the expired file and succeeds.
        let second = cache
            .cache_document_from_bytes(b"9012", Some("b.pdf"))
            .await
            .unwrap();
        assert!(second.path.exists());
        assert!(!stale.exists());

        // Once only fresh entries remain at capacity, further writes are rejected.
        let err = cache
            .cache_document_from_bytes(b"3456", Some("c.pdf"))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Cache size limit exceeded"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn cache_media_bytes_rejects_oversized_payload_before_write() {
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(&MediaCacheConfig {
            cache_dir: dir.path().to_string_lossy().to_string(),
            max_size: 0,
            ttl_seconds: 0,
            max_file_size: 4,
        })
        .unwrap();

        let err = cache
            .cache_media_bytes(b"%PDF-1.4", Some("report.pdf"), None, None)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("inbound media payload"));
        assert!(!dir.path().join("documents").exists());
    }

    #[test]
    fn supported_document_types_have_expected_extensions_and_mimes() {
        for (ext, mime) in SUPPORTED_DOCUMENT_TYPES {
            assert!(ext.starts_with('.'));
            assert!(mime.contains('/'));
        }
        for ext in [".pdf", ".md", ".txt", ".zip", ".docx", ".xlsx", ".pptx"] {
            assert!(SUPPORTED_DOCUMENT_TYPES
                .iter()
                .any(|(known, _)| *known == ext));
        }
    }

    #[test]
    fn is_path_within_blocks_escape_attempts() {
        let root = PathBuf::from("/tmp/hermes-cache-test");
        let ok = root.join("documents").join("file.txt");
        let bad = PathBuf::from("/tmp/hermes-cache-test-2/file.txt");
        assert!(is_path_within(&ok, &root));
        assert!(!is_path_within(&bad, &root));
    }

    fn test_media_policy(
        home: &Path,
        hermes_home: &Path,
        denied_prefixes: Vec<PathBuf>,
    ) -> MediaDeliveryPolicy {
        MediaDeliveryPolicy {
            homes: vec![home.to_path_buf()],
            env_home: Some(home.to_path_buf()),
            hermes_home: hermes_home.to_path_buf(),
            allowed_roots: Vec::new(),
            denied_prefixes,
            strict_mode: false,
            recent_window: Duration::from_secs(MEDIA_DELIVERY_TRUST_RECENT_DEFAULT_SECONDS),
        }
    }

    #[test]
    fn media_delivery_accepts_running_users_home_deliverable_when_home_prefix_denied() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("root");
        let hermes_home = fake_home.join(".reformed-agent");
        let workdir = fake_home.join("work");
        std::fs::create_dir_all(&workdir).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let doc = workdir.join("proposal.docx");
        std::fs::write(&doc, b"PK\x03\x04").unwrap();
        let policy = test_media_policy(&fake_home, &hermes_home, vec![fake_home.clone()]);

        assert_eq!(
            validate_media_delivery_path_with_policy(&doc.to_string_lossy(), &policy),
            Some(std::fs::canonicalize(&doc).unwrap())
        );
    }

    #[test]
    fn media_delivery_blocks_home_credential_subdir_under_home_exception() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("root");
        let hermes_home = fake_home.join(".reformed-agent");
        let ssh_dir = fake_home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let key = ssh_dir.join("id_rsa");
        std::fs::write(&key, b"test fixture credential marker").unwrap();
        let policy = test_media_policy(&fake_home, &hermes_home, vec![fake_home.clone()]);

        assert!(
            validate_media_delivery_path_with_policy(&key.to_string_lossy(), &policy).is_none()
        );
    }

    #[test]
    fn media_delivery_blocks_hermes_env_under_home_exception() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("root");
        let hermes_home = fake_home.join(".hermes");
        std::fs::create_dir_all(&hermes_home).unwrap();
        let env_file = hermes_home.join(".env");
        std::fs::write(&env_file, b"OPENROUTER_API_KEY=sk-test").unwrap();
        let policy = test_media_policy(&fake_home, &hermes_home, vec![fake_home.clone()]);

        assert!(
            validate_media_delivery_path_with_policy(&env_file.to_string_lossy(), &policy)
                .is_none()
        );
    }

    #[test]
    fn media_delivery_blocks_other_users_home_when_not_running_home() {
        let tmp = tempfile::tempdir().unwrap();
        let my_home = tmp.path().join("home/me");
        let other_home = tmp.path().join("root");
        let hermes_home = my_home.join(".reformed-agent");
        std::fs::create_dir_all(&my_home).unwrap();
        std::fs::create_dir_all(&other_home).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let other_doc = other_home.join("secret.docx");
        std::fs::write(&other_doc, b"PK\x03\x04").unwrap();
        let policy = test_media_policy(
            &my_home,
            &hermes_home,
            vec![my_home.clone(), other_home.clone()],
        );

        assert!(
            validate_media_delivery_path_with_policy(&other_doc.to_string_lossy(), &policy)
                .is_none()
        );
    }

    #[cfg(unix)]
    #[test]
    fn media_delivery_blocks_workdir_symlink_to_home_credential() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().join("root");
        let hermes_home = fake_home.join(".reformed-agent");
        let ssh_dir = fake_home.join(".ssh");
        let workdir = fake_home.join("work");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&workdir).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let key = ssh_dir.join("id_rsa");
        std::fs::write(&key, b"test fixture credential marker").unwrap();
        let link = workdir.join("innocent.pdf");
        std::os::unix::fs::symlink(&key, &link).unwrap();
        let linked_out = key.with_file_name("linked_key");
        std::fs::write(workdir.join("dotfile"), b"fixture").unwrap();
        std::os::unix::fs::symlink(workdir.join("dotfile"), &linked_out).unwrap();
        let policy = test_media_policy(&fake_home, &hermes_home, vec![fake_home.clone()]);

        for path in [&link, &linked_out] {
            let label = path.display();
            assert!(
                validate_media_delivery_path_with_policy(&path.to_string_lossy(), &policy)
                    .is_none(),
                "{label}"
            );
        }
    }

    #[test]
    fn media_delivery_blocks_credentials_in_both_homes() {
        let tmp = tempfile::tempdir().unwrap();
        let (selected, profile) = (tmp.path().join("selected"), tmp.path().join("profile"));
        let mut policy = test_media_policy(
            &selected,
            &tmp.path().join("active"),
            vec![selected.clone()],
        );
        policy.homes.push(profile.clone());
        for home in [&selected, &profile] {
            for (file, delivered) in [
                (".ssh/id_fixture", false),
                (".hermes/.env", false),
                (".reformed-agent/.env", false),
                (".reformed-agent/auth/tokens.json", false),
                (".reformed-agent/config.yaml", false),
                (".hermes-agent-ultra/mcp-tokens/fixture.json", false),
                (".codex/auth.json", false),
                (".hindsight/profiles/fixture.env", false),
                (".netrc", false),
                (".reformed-agent/notes.txt", true),
                ("report.pdf", true),
            ] {
                let path = home.join(file);
                let label = path.display();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, b"fixture").unwrap();
                assert_eq!(
                    validate_media_delivery_path_with_policy(&path.to_string_lossy(), &policy),
                    delivered.then(|| std::fs::canonicalize(&path).unwrap()),
                    "{label}"
                );
            }
        }
        assert_eq!(
            validate_media_delivery_path_with_policy("~/report.pdf", &policy),
            Some(std::fs::canonicalize(selected.join("report.pdf")).unwrap())
        );
    }

    #[test]
    fn media_delivery_keeps_a_denied_home_the_environment_does_not_name() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("report.pdf");
        std::fs::write(&file, b"%PDF-1.4").unwrap();
        let mut policy = test_media_policy(&root, &tmp.path().join("active"), vec![root.clone()]);
        policy.env_home = None;

        assert_eq!(
            validate_media_delivery_path_with_policy(&file.to_string_lossy(), &policy),
            None
        );
    }

    #[test]
    fn media_delivery_blocks_windows_loopback_admin_share_and_folds_case() {
        let home = PathBuf::from(r"C:\Users\Me");
        let hermes_home = PathBuf::from(r"C:\Users\Me\.reformed-agent");
        let policy = test_media_policy(&home, &hermes_home, vec![PathBuf::from("C:/Users/Me")]);

        for blocked in [
            r"\\localhost\C$\Users\Me\.ssh\id_rsa",
            r"\\?\UNC\localhost\C$\Users\Me\.ssh\id_rsa",
            r"\\127.0.0.1\C$\Users\Me\.ssh\id_rsa",
            r"\\?\C:\Users\Me\.SSH\id_rsa",
            r"\\localhost\C$\Users\Me\.reformed-agent\auth\tokens.json",
        ] {
            assert!(
                path_under_denied_prefix_for(Path::new(blocked), &policy, true, true),
                "{blocked}"
            );
        }

        // Sibling names and regular deliverables under env_home stay allowed.
        for allowed in [
            r"\\localhost\C$\Users\Me\.ssh_other\id_rsa",
            r"\\localhost\C$\Users\Me\work\report.pdf",
        ] {
            assert!(
                !path_under_denied_prefix_for(Path::new(allowed), &policy, true, true),
                "{allowed}"
            );
        }

        // env_home exemption also matches across loopback share vs drive spelling,
        // while credential subpaths under that home remain denied.
        let mut share_env_policy = policy.clone();
        share_env_policy.env_home = Some(PathBuf::from(r"\\localhost\C$\Users\Me"));
        assert!(
            !path_under_denied_prefix_for(
                Path::new(r"C:\Users\Me\work\report.pdf"),
                &share_env_policy,
                /*windows=*/ true,
                /*fold_case=*/ true
            ),
            "deliverable under share env_home"
        );
        assert!(
            path_under_denied_prefix_for(
                Path::new(r"C:\Users\Me\.ssh\id_rsa"),
                &share_env_policy,
                /*windows=*/ true,
                /*fold_case=*/ true
            ),
            "credential under share env_home"
        );

        // Without env_home, a denied home stays refused even through a loopback share.
        let mut no_env_policy = policy;
        no_env_policy.env_home = None;
        assert!(
            path_under_denied_prefix_for(
                Path::new(r"\\localhost\C$\Users\Me\work\report.pdf"),
                &no_env_policy,
                /*windows=*/ true,
                /*fold_case=*/ true
            ),
            "denied home without env_home"
        );

        // Windows drive-root trailing separator denies everything on that drive.
        let root_policy = test_media_policy(&home, &hermes_home, vec![PathBuf::from(r"C:\")]);
        assert!(
            path_under_denied_prefix_for(
                Path::new(r"\\localhost\C$\tmp\secret.txt"),
                &root_policy,
                /*windows=*/ true,
                /*fold_case=*/ true
            ),
            "under windows drive root"
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonicalize_or_absolute_for_respects_windows_flag_on_unix() {
        let win_path = Path::new(r"C:\Users\Me");
        assert_eq!(
            canonicalize_or_absolute_for(win_path, /*windows=*/ true),
            Some(win_path.to_path_buf())
        );
        assert_ne!(
            canonicalize_or_absolute_for(win_path, /*windows=*/ false),
            Some(win_path.to_path_buf())
        );
        let rel = Path::new("relative/file.txt");
        assert_eq!(
            canonicalize_or_absolute_for(rel, /*windows=*/ true),
            Some(std::env::current_dir().unwrap().join(rel))
        );
    }

    #[test]
    fn env_home_exemption_preserves_case_and_windows_drive_equivalence() {
        let mut mac_policy = test_media_policy(
            Path::new("/Volumes/CaseDisk/Agent"),
            Path::new("/Volumes/CaseDisk/Agent/.reformed-agent"),
            vec![],
        );
        mac_policy.env_home = Some(PathBuf::from("/Volumes/CaseDisk/Agent"));
        mac_policy.denied_prefixes = vec![PathBuf::from("/Volumes/CaseDisk/agent")];
        assert!(path_under_denied_prefix_for(
            Path::new("/Volumes/CaseDisk/agent"),
            &mac_policy,
            false,
            true,
        ));
        mac_policy.denied_prefixes = vec![PathBuf::from("/Volumes/CaseDisk/Agent")];
        assert!(!path_under_denied_prefix_for(
            Path::new("/Volumes/CaseDisk/Agent/report.pdf"),
            &mac_policy,
            false,
            true,
        ));

        let mut win_policy = test_media_policy(
            Path::new(r"C:\Users\Agent"),
            Path::new(r"C:\Users\Agent\.reformed-agent"),
            vec![],
        );
        win_policy.env_home = Some(PathBuf::from(r"C:\Users\Agent"));
        win_policy.denied_prefixes = vec![PathBuf::from(r"\\localhost\C$\Users\Agent")];
        assert!(!path_under_denied_prefix_for(
            Path::new(r"C:\Users\Agent\report.pdf"),
            &win_policy,
            true,
            true,
        ));
        win_policy.denied_prefixes = vec![PathBuf::from(r"\\localhost\C$\Users\Agent\.ssh")];
        assert!(path_under_denied_prefix_for(
            Path::new(r"C:\Users\Agent\.ssh\id_ed25519"),
            &win_policy,
            true,
            true,
        ));
    }

    #[test]
    fn canonicalize_or_absolute_and_allowed_roots_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let hermes_home = home.join(".reformed-agent");
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let report = allowed.join("report.pdf");
        std::fs::write(&report, b"%PDF-1.4").unwrap();
        let canon = std::fs::canonicalize(&report).unwrap();
        assert_eq!(canonicalize_or_absolute(&report), Some(canon.clone()));

        let mut policy = test_media_policy(&home, &hermes_home, vec![allowed.clone()]);
        policy.allowed_roots = vec![allowed];
        assert_eq!(
            validate_media_delivery_path_with_policy(&report.to_string_lossy(), &policy),
            Some(canon)
        );
    }

    #[test]
    fn media_delivery_blocks_protected_credential_files_even_under_allowed_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let hermes_home = home.join(".reformed-agent");
        let allowed = tmp.path().join("allowed");
        std::fs::create_dir_all(home.join("certs")).unwrap();
        std::fs::create_dir_all(home.join("deploy")).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let server_key = home.join("certs/server.key");
        let upper_key = home.join("certs/API.KEY");
        let deploy_env = home.join("deploy/.env.production");
        let allowed_env = allowed.join(".env.production");
        let allowed_upper_env = allowed.join(".ENV.LOCAL");
        let home_report = home.join("report.pdf");
        let allowed_report = allowed.join("report.pdf");
        for path in [
            &server_key,
            &upper_key,
            &deploy_env,
            &allowed_env,
            &allowed_upper_env,
            &home_report,
            &allowed_report,
        ] {
            std::fs::write(path, b"fixture").unwrap();
        }
        let mut policy = test_media_policy(&home, &hermes_home, vec![home.clone()]);
        policy.allowed_roots = vec![allowed];

        for blocked in [
            &server_key,
            &upper_key,
            &deploy_env,
            &allowed_env,
            &allowed_upper_env,
        ] {
            assert_eq!(
                validate_media_delivery_path_with_policy(&blocked.to_string_lossy(), &policy),
                None
            );
        }
        for ok in [&home_report, &allowed_report] {
            assert_eq!(
                validate_media_delivery_path_with_policy(&ok.to_string_lossy(), &policy),
                Some(std::fs::canonicalize(ok).unwrap())
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn media_delivery_blocks_symlinks_to_or_named_as_protected_files() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let hermes_home = home.join(".reformed-agent");
        let allowed = tmp.path().join("allowed");
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(home.join("certs")).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let server_key = home.join("certs/server.key");
        let allowed_report = allowed.join("report.pdf");
        std::fs::write(&server_key, b"fixture key").unwrap();
        std::fs::write(&allowed_report, b"%PDF-1.4").unwrap();
        let outside_link = home.join("deliverable.txt");
        let allowed_link = allowed.join("deliverable.txt");
        let named_link = allowed.join(".env.production");
        let safe_parent = home.join("safe_link");
        let ssh_note = ssh_dir.join("note.txt");
        std::os::unix::fs::symlink(&server_key, &outside_link).unwrap();
        std::os::unix::fs::symlink(&server_key, &allowed_link).unwrap();
        std::os::unix::fs::symlink(&allowed_report, &named_link).unwrap();
        std::os::unix::fs::symlink(&ssh_dir, &safe_parent).unwrap();
        std::os::unix::fs::symlink(&allowed_report, &ssh_note).unwrap();
        let via_safe_parent = safe_parent.join("note.txt");
        // Non-is_protected_file denied dir exercises the denied-prefix `||` check on both sides.
        let docker_dir = home.join(".docker");
        let other_dir = tmp.path().join("other");
        std::fs::create_dir_all(&docker_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        let docker_note = docker_dir.join("note.txt");
        let outside_report = other_dir.join("report.pdf");
        std::fs::write(&docker_note, b"fixture").unwrap();
        std::fs::write(&outside_report, b"%PDF-1.4").unwrap();
        let docker_to_outside = docker_dir.join("report.pdf");
        let outside_to_docker = other_dir.join("to_docker.txt");
        std::os::unix::fs::symlink(&outside_report, &docker_to_outside).unwrap();
        std::os::unix::fs::symlink(&docker_note, &outside_to_docker).unwrap();

        let mut policy = test_media_policy(&home, &hermes_home, vec![home.clone()]);
        policy.allowed_roots = vec![allowed];

        for blocked in [
            &outside_link,
            &allowed_link,
            &named_link,
            &via_safe_parent,
            &docker_to_outside,
            &outside_to_docker,
        ] {
            assert_eq!(
                validate_media_delivery_path_with_policy(&blocked.to_string_lossy(), &policy),
                None
            );
        }
        assert_eq!(
            validate_media_delivery_path_with_policy(&outside_report.to_string_lossy(), &policy),
            Some(std::fs::canonicalize(&outside_report).unwrap())
        );
    }

    #[test]
    fn media_delivery_normalizes_wrapped_absolute_safe_path() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let hermes_home = home.join(".reformed-agent");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&hermes_home).unwrap();
        let report = tmp.path().join("deliverable.pdf");
        std::fs::write(&report, b"%PDF-1.4").unwrap();
        let policy = test_media_policy(&home, &hermes_home, vec![tmp.path().join("other-home")]);
        let wrapped = format!("`{}.`", report.display());

        assert_eq!(
            validate_media_delivery_path_with_policy(&wrapped, &policy),
            Some(std::fs::canonicalize(&report).unwrap())
        );
    }

    #[test]
    fn media_helpers_reject_outside_cache_and_handle_short_paths() {
        assert_eq!(strip_model_path_wrapping("a").as_deref(), Some("a"));
        let err =
            ensure_within(Path::new("/etc/passwd"), Path::new("/tmp/cache"), "passwd").unwrap_err();
        assert!(err.to_string().contains("outside cache directory"));
        let io_err = cache_err("Failed to test")(std::io::Error::other("boom"));
        assert!(io_err.to_string().contains("Failed to test: boom"));
    }

    #[tokio::test]
    async fn cache_expired_ttl_falls_through_and_cleanup_skips_dangling_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(&MediaCacheConfig {
            cache_dir: tmp.path().to_string_lossy().into_owned(),
            ttl_seconds: 1,
            ..MediaCacheConfig::default()
        })
        .unwrap();
        let sub = tmp.path().join("images");
        std::fs::create_dir_all(&sub).unwrap();
        let stale = sub.join("old.bin");
        let f = std::fs::File::create(&stale).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();
        drop(f);

        // Expired cached file falls through the TTL check and attempts the request (which fails on closed port).
        let reserved = tokio::net::TcpSocket::new_v4().expect("socket");
        reserved
            .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind");
        let addr = reserved.local_addr().unwrap();
        // macOS drops, not refuses, a connection to a port that is not listening.
        #[cfg(target_os = "macos")]
        drop(reserved);
        let url = format!("http://{addr}/old.bin");
        let req = cache.client.get(&url);
        let err = cache
            .cache_file_from_request(&url, "images", "old.bin", req)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Failed to download"), "{err}");

        #[cfg(unix)]
        std::os::unix::fs::symlink(sub.join("missing.bin"), sub.join("dangling.bin")).unwrap();
        let removed = cache.cleanup_expired(1).await.unwrap();
        assert_eq!(removed, 1);

        // An unavailable modification time forces a fresh download and preserves the file on cleanup.
        let missing_mtime =
            |_: &Metadata| Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
        let unstat = sub.join("unstat.bin");
        std::fs::write(&unstat, b"x").unwrap();
        let err = cache
            .cache_file_from_request_with_modified(
                &url,
                "images",
                "unstat.bin",
                cache.client.get(&url),
                missing_mtime,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Failed to download"), "{err}");
        let now = SystemTime::now() + Duration::from_secs(60);
        let stats = MediaCache::cleanup_dir_with_modified(&sub, 1, now, missing_mtime)
            .await
            .unwrap();
        assert_eq!(stats.removed_files, 0);
        assert_eq!(std::fs::read(unstat).unwrap(), b"x");
    }

    #[test]
    fn proxy_host_is_read_from_each_form_of_proxy_address() {
        for (raw, expected) in [
            ("", None),
            ("   ", None),
            ("http://[::1", None),
            ("proxy.corp:3128", Some("proxy.corp")),
            (" http://user@Proxy.Corp:3128 ", Some("proxy.corp")),
            ("socks5://proxy.corp:1080", Some("proxy.corp")),
        ] {
            assert_eq!(extract_proxy_host(raw).as_deref(), expected, "{raw:?}");
        }
    }

    #[tokio::test]
    async fn only_a_proxy_or_a_fake_ip_skips_the_address_check() {
        for (is_proxy, found, allowed) in [
            (true, vec!["127.0.0.1", "198.18.0.23"], Some(2)),
            (false, vec![], None),
            (false, vec!["127.0.0.1"], None),
            (false, vec!["198.18.0.23", "198.19.255.1"], Some(2)),
            (false, vec!["::ffff:198.18.0.23"], Some(1)),
            // The other addresses are left out, so a private one is never dialled.
            (false, vec!["198.18.0.23", "10.0.0.1"], Some(1)),
            (false, vec!["198.18.0.23", "2402:4e00::1"], Some(1)),
            (false, vec!["198.17.255.255"], None),
            (false, vec!["198.20.0.0"], None),
            (false, vec!["2001:db8::1"], None),
        ] {
            let refused: Resolving = Box::pin(async {
                Err::<Addrs, Box<dyn std::error::Error + Send + Sync>>("refused".into())
            });
            let answer = allow_or_check(is_proxy, socket_addrs(&found), refused).await;
            let kept = answer.ok().map(Iterator::collect::<Vec<_>>);
            let expected = allowed.map(|count| socket_addrs(&found[..count]));
            assert_eq!(kept, expected, "{is_proxy} {found:?}");
        }
    }

    fn socket_addrs(ips: &[&str]) -> Vec<SocketAddr> {
        ips.iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 0))
            .collect()
    }

    /// Runs `test` in a process of its own and returns true, or clears the proxy variables of
    /// that process and returns false.
    fn isolated_without_proxies(test: &str) -> bool {
        if crate::test_child::run_isolated_in_module(module_path!(), test) {
            return true;
        }
        for key in MEDIA_PROXY_ENV_KEYS {
            std::env::remove_var(key);
        }
        std::env::set_var("HERMES_ALLOW_PRIVATE_URLS", "false");
        false
    }

    #[tokio::test]
    async fn media_resolver_exempts_only_the_configured_proxy_hosts() {
        use crate::adapter::AdapterProxyConfig;

        if isolated_without_proxies("media_resolver_exempts_only_the_configured_proxy_hosts") {
            return;
        }
        let direct = MediaDnsResolver::from_env();
        for host in ["localhost", "metadata.google.internal"] {
            assert!(direct.resolve(host.parse().unwrap()).await.is_err());
        }

        let address = || Some("http://LocalHost:3128".to_string());
        let mut resolvers = vec![
            MediaDnsResolver::with_proxy(&AdapterProxyConfig {
                http_proxy: address(),
                socks_proxy: None,
            }),
            MediaDnsResolver::with_proxy(&AdapterProxyConfig {
                http_proxy: None,
                socks_proxy: address(),
            }),
        ];
        for key in MEDIA_PROXY_ENV_KEYS {
            std::env::set_var(key, "http://LocalHost:3128");
            resolvers.push(MediaDnsResolver::from_env());
            std::env::remove_var(key);
        }
        let found = ["198.18.0.23", "10.0.0.1"];
        for (idx, resolver) in resolvers.iter().enumerate() {
            let mut answer = resolver
                .resolve("localhost".parse().unwrap())
                .await
                .unwrap();
            assert!(answer.next().unwrap().ip().is_loopback(), "{idx}");

            // The proxy gets each address and the QQ host the fake one. The last host, whose
            // name is always refused, gets none.
            for (host, allowed) in [
                ("LOCALHOST", Some(2)),
                ("Multimedia.nt.qq.com.cn", Some(1)),
                ("metadata.google.internal", None),
            ] {
                let lookup = std::future::ready(Ok(socket_addrs(&found)));
                let answer = resolver.resolve_with(host.parse().unwrap(), lookup).await;
                let kept = answer.ok().map(Iterator::collect::<Vec<_>>);
                let expected = allowed.map(|count| socket_addrs(&found[..count]));
                assert_eq!(kept, expected, "{idx} {host}");
            }
        }
    }

    #[tokio::test]
    async fn media_clients_refuse_a_name_that_resolves_to_loopback() {
        use crate::adapter::{AdapterProxyConfig, BasePlatformAdapter};

        if isolated_without_proxies("media_clients_refuse_a_name_that_resolves_to_loopback") {
            return;
        }
        let server = wiremock::MockServer::start().await;
        let address = format!("http://localhost:{}", server.address().port());
        let dir = tempfile::tempdir().unwrap();
        let cache = MediaCache::new(&MediaCacheConfig {
            cache_dir: dir.path().to_string_lossy().to_string(),
            ..MediaCacheConfig::default()
        })
        .unwrap();
        let adapter = BasePlatformAdapter::new("fixture");
        for client in [&cache.client, adapter.media_client().unwrap()] {
            let error = client.get(&address).send().await.unwrap_err();
            assert!(
                format!("{error:?}").contains("BlockedDnsError"),
                "{error:?}"
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());

        // The same name works as the proxy. The server answers 404, as it has no mocks.
        let proxied = BasePlatformAdapter::new("fixture").with_proxy(AdapterProxyConfig {
            http_proxy: Some(address),
            socks_proxy: None,
        });
        let request = proxied.media_client().unwrap().get("http://media.example/");
        assert_eq!(request.send().await.unwrap().status(), 404);
    }
}

#[cfg(test)]
#[path = "media_cache_tests.rs"]
mod cache_tests;

#[cfg(test)]
#[path = "media_cache_download_tests.rs"]
mod cache_download_tests;

#[cfg(test)]
#[path = "media_cache_guard_tests.rs"]
mod cache_guard_tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "media_coverage_gen.rs"]
mod coverage_gen;
