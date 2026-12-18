//! Durable, fail-closed Emergency Stop (`estop`) marker stored under `<hermes_home>/estop.json`.
//!
//! Writes use an atomic, owner-only (`0o600` on Unix) temporary file + sync + rename
//! while rejecting symlinks/reparse points on both the parent directory and the marker
//! path. Reads are strictly bounded (`<= 16 KiB`) and fail closed: any unreadable,
//! oversized, symlinked, non-regular, or corrupt marker reports
//! [`EstopStatus::CorruptFailClosed`] so execution cannot silently proceed.

use std::fmt::Display;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Canonical filename for the durable emergency-stop marker inside `<hermes_home>`.
pub const ESTOP_FILENAME: &str = "estop.json";
/// Current schema version written to `estop.json`.
pub const ESTOP_SCHEMA_VERSION: u32 = 1;
/// Maximum accepted byte length of `estop.json` (16 KiB).
pub const MAX_ESTOP_FILE_BYTES: u64 = 16 * 1024;
/// Maximum retained character count for `EstopState::actor`.
pub const MAX_ESTOP_ACTOR_CHARS: usize = 128;
/// Maximum retained character count for `EstopState::reason`.
pub const MAX_ESTOP_REASON_CHARS: usize = 1024;

#[cfg(windows)]
const WINDOWS_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const WINDOWS_DIR_SYNC_ACCESS: u32 = 0x0010_0083;
#[cfg(windows)]
const WINDOWS_DIR_SYNC_FLAGS: u32 = 0x0220_0000;
#[cfg(any(windows, test))]
const WINDOWS_REPARSE_POINT_ATTR: u32 = 0x0400;

fn default_estop_version() -> u32 {
    ESTOP_SCHEMA_VERSION
}

fn io_err(err: impl Display) -> EstopError {
    EstopError::Io(err.to_string())
}

fn err_to_string(err: impl Display) -> String {
    err.to_string()
}

/// Persisted emergency-stop marker state stored in `<hermes_home>/estop.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstopState {
    /// Marker schema version (defaults to [`ESTOP_SCHEMA_VERSION`] for compatibility).
    #[serde(default = "default_estop_version")]
    pub version: u32,
    /// UTC epoch timestamp in milliseconds when the stop was engaged.
    pub engaged_at_ms: u64,
    /// Operator or subsystem that engaged the emergency stop.
    pub actor: String,
    /// Human-readable reason for engaging the emergency stop.
    pub reason: String,
}

/// Observed state of the emergency-stop marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EstopStatus {
    /// No emergency-stop marker exists; execution is permitted.
    Clear,
    /// Emergency stop is actively engaged.
    Engaged(EstopState),
    /// Marker or its parent path is unreadable, symlinked, non-regular,
    /// oversized, or corrupt; execution is denied fail-closed.
    CorruptFailClosed { reason: String },
}

impl EstopStatus {
    /// Returns `true` only when execution is explicitly permitted (`Clear`).
    #[must_use]
    pub const fn is_clear(&self) -> bool {
        matches!(self, Self::Clear)
    }

    /// Returns `true` when execution must be blocked (`Engaged` or `CorruptFailClosed`).
    #[must_use]
    pub const fn is_blocking(&self) -> bool {
        !self.is_clear()
    }
}

/// Typed errors returned by [`EstopMarker`] mutations and execution checks.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EstopError {
    #[error("emergency stop engaged by '{actor}' at {engaged_at_ms}ms: {reason}")]
    Engaged {
        engaged_at_ms: u64,
        actor: String,
        reason: String,
    },
    #[error("emergency stop fail-closed (corrupt or unsafe marker): {reason}")]
    CorruptFailClosed { reason: String },
    #[error("invalid emergency stop {field}: {detail}")]
    InvalidInput { field: &'static str, detail: String },
    #[error("emergency stop path rejected: {0}")]
    UnsafePath(String),
    #[error("emergency stop I/O error: {0}")]
    Io(String),
}

/// Handle to the durable emergency-stop marker at `<hermes_home>/estop.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstopMarker {
    home_dir: PathBuf,
    path: PathBuf,
}

impl EstopMarker {
    /// Construct a handle pointing to `<home_dir>/estop.json`.
    #[must_use]
    pub fn for_hermes_home(home_dir: impl Into<PathBuf>) -> Self {
        let home_dir = home_dir.into();
        let path = home_dir.join(ESTOP_FILENAME);
        Self { home_dir, path }
    }

    /// Return the parent Hermes home directory for this marker.
    #[must_use]
    pub fn home_dir(&self) -> &Path {
        &self.home_dir
    }

    /// Return the on-disk marker file path (`<home_dir>/estop.json`).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Atomically engage the emergency stop using the current UTC epoch millisecond clock.
    pub fn engage(&self, actor: &str, reason: &str) -> Result<EstopState, EstopError> {
        self.engage_at(actor, reason, now_epoch_ms())
    }

    /// Atomically engage the emergency stop at an explicit positive epoch millisecond timestamp.
    pub fn engage_at(
        &self,
        actor: &str,
        reason: &str,
        engaged_at_ms: u64,
    ) -> Result<EstopState, EstopError> {
        if engaged_at_ms == 0 {
            return Err(EstopError::InvalidInput {
                field: "engaged_at_ms",
                detail: "must be greater than zero".to_owned(),
            });
        }
        let state = EstopState {
            version: ESTOP_SCHEMA_VERSION,
            engaged_at_ms,
            actor: validate_text_field("actor", actor, MAX_ESTOP_ACTOR_CHARS)?,
            reason: validate_text_field("reason", reason, MAX_ESTOP_REASON_CHARS)?,
        };
        let payload = serde_json::to_vec_pretty(&state).map_err(io_err)?;
        write_atomic_owner_only(&self.home_dir, &self.path, &payload)?;
        Ok(state)
    }

    /// Remove a regular non-symlink `estop.json` marker.
    ///
    /// Returns `Ok(true)` if a marker was removed, or `Ok(false)` if no marker was present.
    /// Refuses symlinks and non-regular paths without following them.
    pub fn clear(&self) -> Result<bool, EstopError> {
        if !check_dir_metadata(&self.home_dir)? {
            return Ok(false);
        }
        if !verify_marker_target_safe(&self.path)? {
            return Ok(false);
        }
        fs::remove_file(&self.path).map_err(io_err)?;
        sync_dir_entry(&self.home_dir).map_err(io_err)?;
        Ok(true)
    }

    /// Inspect the on-disk marker with strict size and symlink guards, failing closed on any error.
    #[must_use]
    pub fn status(&self) -> EstopStatus {
        match read_marker_bytes(&self.home_dir, &self.path) {
            Ok(None) => EstopStatus::Clear,
            Ok(Some(bytes)) => match parse_estop_bytes(&bytes) {
                Ok(state) => EstopStatus::Engaged(state),
                Err(reason) => EstopStatus::CorruptFailClosed { reason },
            },
            Err(reason) => EstopStatus::CorruptFailClosed { reason },
        }
    }

    /// Return `Ok(())` only when the emergency stop is `Clear`; return a typed error otherwise.
    pub fn check_execution_allowed(&self) -> Result<(), EstopError> {
        execution_allowed_from_status(self.status())
    }

    /// Async wrapper around [`Self::engage`] executed on Tokio's blocking pool.
    pub async fn engage_async(
        &self,
        actor: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<EstopState, EstopError> {
        let marker = self.clone();
        let actor = actor.into();
        let reason = reason.into();
        let joined = tokio::task::spawn_blocking(move || marker.engage(&actor, &reason)).await;
        flatten_blocking_result(joined.map_err(err_to_string))
    }

    /// Async wrapper around [`Self::clear`] executed on Tokio's blocking pool.
    pub async fn clear_async(&self) -> Result<bool, EstopError> {
        let marker = self.clone();
        let joined = tokio::task::spawn_blocking(move || marker.clear()).await;
        flatten_blocking_result(joined.map_err(err_to_string))
    }

    /// Async wrapper around [`Self::status`] executed on Tokio's blocking pool.
    pub async fn status_async(&self) -> EstopStatus {
        let marker = self.clone();
        let joined = tokio::task::spawn_blocking(move || marker.status()).await;
        status_from_blocking(joined.map_err(err_to_string))
    }

    /// Async wrapper around [`Self::check_execution_allowed`] executed on Tokio's blocking pool.
    pub async fn check_execution_allowed_async(&self) -> Result<(), EstopError> {
        execution_allowed_from_status(self.status_async().await)
    }
}

fn execution_allowed_from_status(status: EstopStatus) -> Result<(), EstopError> {
    match status {
        EstopStatus::Clear => Ok(()),
        EstopStatus::Engaged(state) => Err(EstopError::Engaged {
            engaged_at_ms: state.engaged_at_ms,
            actor: state.actor,
            reason: state.reason,
        }),
        EstopStatus::CorruptFailClosed { reason } => Err(EstopError::CorruptFailClosed { reason }),
    }
}

pub(super) fn status_from_blocking(result: Result<EstopStatus, String>) -> EstopStatus {
    match result {
        Ok(status) => status,
        Err(detail) => EstopStatus::CorruptFailClosed {
            reason: format!("estop status task failed: {detail}"),
        },
    }
}

pub(super) fn flatten_blocking_result<T>(
    result: Result<Result<T, EstopError>, String>,
) -> Result<T, EstopError> {
    match result {
        Ok(inner) => inner,
        Err(detail) => Err(EstopError::Io(format!(
            "estop blocking task failed: {detail}"
        ))),
    }
}

fn now_epoch_ms() -> u64 {
    jiff::Timestamp::now().as_millisecond().max(1) as u64
}

fn validate_text_field(
    field: &'static str,
    raw: &str,
    max_chars: usize,
) -> Result<String, EstopError> {
    if raw.chars().any(char::is_control) {
        return Err(EstopError::InvalidInput {
            field,
            detail: "must not contain control characters".to_owned(),
        });
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(EstopError::InvalidInput {
            field,
            detail: "must not be empty".to_owned(),
        });
    }
    if trimmed.chars().count() > max_chars {
        return Err(EstopError::InvalidInput {
            field,
            detail: format!("exceeds {max_chars} character limit"),
        });
    }
    Ok(trimmed.to_owned())
}

#[cfg(any(windows, test))]
pub(super) fn has_reparse_point_attr(attrs: u32) -> bool {
    (attrs & WINDOWS_REPARSE_POINT_ATTR) != 0
}

fn is_symlink_entry(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        meta.file_type().is_symlink() || has_reparse_point_attr(meta.file_attributes())
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn classify_dir_entry(meta: &Metadata) -> Result<bool, EstopError> {
    if is_symlink_entry(meta) {
        return Err(EstopError::UnsafePath(
            "estop parent directory must not be a symlink".to_owned(),
        ));
    }
    if !meta.is_dir() {
        return Err(EstopError::UnsafePath(
            "estop parent path is not a directory".to_owned(),
        ));
    }
    Ok(true)
}

fn check_dir_metadata(dir: &Path) -> Result<bool, EstopError> {
    if dir.as_os_str().is_empty() {
        return Err(EstopError::UnsafePath(
            "estop parent directory must not be empty".to_owned(),
        ));
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) => classify_dir_entry(&meta),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_err(err)),
    }
}

pub(super) fn verify_marker_target_safe(path: &Path) -> Result<bool, EstopError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_entry(&meta) => Err(EstopError::UnsafePath(
            "estop marker must not be a symlink".to_owned(),
        )),
        Ok(meta) if !meta.is_file() => Err(EstopError::UnsafePath(
            "estop marker must be a regular file".to_owned(),
        )),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_err(err)),
    }
}

pub(super) fn validate_opened_marker_meta(meta: &Metadata) -> Result<(), String> {
    if !meta.is_file() || is_symlink_entry(meta) {
        return Err("estop marker descriptor is not a regular non-symlink file".to_owned());
    }
    if meta.len() > MAX_ESTOP_FILE_BYTES {
        return Err(format!(
            "estop marker exceeds {MAX_ESTOP_FILE_BYTES} byte limit"
        ));
    }
    Ok(())
}

pub(super) fn check_bounded_len(len: usize) -> Result<(), String> {
    if len as u64 > MAX_ESTOP_FILE_BYTES {
        return Err(format!(
            "estop marker exceeds {MAX_ESTOP_FILE_BYTES} byte limit"
        ));
    }
    Ok(())
}

fn open_marker_readonly_nofollow(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    #[cfg(windows)]
    opts.custom_flags(WINDOWS_OPEN_REPARSE_POINT);
    opts.open(path)
}

fn read_open_marker_bounded(file: File) -> Result<Vec<u8>, String> {
    let meta = file.metadata().map_err(err_to_string)?;
    validate_opened_marker_meta(&meta)?;
    let mut buf = Vec::new();
    file.take(MAX_ESTOP_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(err_to_string)?;
    check_bounded_len(buf.len())?;
    Ok(buf)
}

fn read_marker_bytes(home_dir: &Path, path: &Path) -> Result<Option<Vec<u8>>, String> {
    if !check_dir_metadata(home_dir).map_err(err_to_string)? {
        return Ok(None);
    }
    if !verify_marker_target_safe(path).map_err(err_to_string)? {
        return Ok(None);
    }
    let file = open_marker_readonly_nofollow(path).map_err(err_to_string)?;
    read_open_marker_bounded(file).map(Some)
}

fn parse_estop_bytes(bytes: &[u8]) -> Result<EstopState, String> {
    let state: EstopState = serde_json::from_slice(bytes).map_err(err_to_string)?;
    if state.version != ESTOP_SCHEMA_VERSION {
        return Err(format!(
            "unsupported estop schema version {}",
            state.version
        ));
    }
    if state.engaged_at_ms == 0 {
        return Err("estop engaged_at_ms must be non-zero".to_owned());
    }
    let actor =
        validate_text_field("actor", &state.actor, MAX_ESTOP_ACTOR_CHARS).map_err(err_to_string)?;
    let reason = validate_text_field("reason", &state.reason, MAX_ESTOP_REASON_CHARS)
        .map_err(err_to_string)?;
    Ok(EstopState {
        version: state.version,
        engaged_at_ms: state.engaged_at_ms,
        actor,
        reason,
    })
}

fn prepare_parent_dir_for_write(home_dir: &Path) -> Result<(), EstopError> {
    if !check_dir_metadata(home_dir)? {
        fs::create_dir_all(home_dir).map_err(io_err)?;
        check_dir_metadata(home_dir)?;
    }
    Ok(())
}

fn create_private_temp_file(tmp_path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    #[cfg(windows)]
    opts.custom_flags(WINDOWS_OPEN_REPARSE_POINT);
    opts.open(tmp_path)
}

fn sync_dir_entry(dir: &Path) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    #[cfg(not(windows))]
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC);
    #[cfg(windows)]
    opts.access_mode(WINDOWS_DIR_SYNC_ACCESS)
        .custom_flags(WINDOWS_DIR_SYNC_FLAGS);
    opts.open(dir)?.sync_all()
}

fn write_and_commit_temp(
    home_dir: &Path,
    tmp_path: &Path,
    target_path: &Path,
    payload: &[u8],
) -> Result<(), EstopError> {
    let mut file = create_private_temp_file(tmp_path).map_err(io_err)?;
    file.write_all(payload).map_err(io_err)?;
    file.sync_all().map_err(io_err)?;
    drop(file);
    check_dir_metadata(home_dir)?;
    verify_marker_target_safe(target_path)?;
    fs::rename(tmp_path, target_path).map_err(io_err)?;
    sync_dir_entry(home_dir).map_err(io_err)?;
    Ok(())
}

fn write_atomic_owner_only(
    home_dir: &Path,
    target_path: &Path,
    payload: &[u8],
) -> Result<(), EstopError> {
    prepare_parent_dir_for_write(home_dir)?;
    verify_marker_target_safe(target_path)?;
    let tmp_path = home_dir.join(format!(".estop.{}.tmp", Uuid::new_v4().simple()));
    let outcome = write_and_commit_temp(home_dir, &tmp_path, target_path, payload);
    if outcome.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    outcome
}

#[cfg(test)]
#[path = "estop_tests.rs"]
mod tests;
