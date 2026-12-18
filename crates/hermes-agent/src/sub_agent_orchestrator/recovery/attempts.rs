//! Bounded recovery attempt tracking and symlink-safe marker persistence.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Maximum times a single pending record may be resurfaced before abandonment.
pub const MAX_RECOVERY_ATTEMPTS: u32 = 8;
/// Maximum recovered records rendered into a single recovery note.
pub const MAX_RECOVERED_RECORDS_PER_NOTE: usize = 10;
/// Maximum byte size accepted when reading a pending marker file (64 KiB).
pub const MAX_MARKER_BYTES: usize = 64 * 1024;
/// Maximum byte size accepted when reading a lineage JSON file (16 MiB).
pub(super) const MAX_LINEAGE_BYTES: usize = 16 * 1024 * 1024;

/// Lifecycle state stored inside a pending recovery marker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerStatus {
    #[default]
    Pending,
    Abandoned,
}

/// Persistent recovery metadata stored in a pending marker file.
///
/// Backward-compatible with legacy empty markers and JSON markers that omit
/// `recovery_attempts` or `status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingMarker {
    #[serde(default)]
    pub recovery_attempts: u32,
    #[serde(default)]
    pub status: MarkerStatus,
}

/// Outcome of recording one recovery attempt on a pending marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttemptStep {
    Resurface,
    FinalAttempt(u32),
}

impl PendingMarker {
    /// Returns true once the marker has been abandoned or reached the cap.
    #[must_use]
    pub(super) fn is_exhausted(&self) -> bool {
        self.status == MarkerStatus::Abandoned || self.recovery_attempts >= MAX_RECOVERY_ATTEMPTS
    }

    /// Increment `recovery_attempts` and mark `abandoned` on the final attempt.
    pub(super) fn record_attempt(&mut self) -> AttemptStep {
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        if self.recovery_attempts >= MAX_RECOVERY_ATTEMPTS {
            self.status = MarkerStatus::Abandoned;
            AttemptStep::FinalAttempt(self.recovery_attempts)
        } else {
            self.status = MarkerStatus::Pending;
            AttemptStep::Resurface
        }
    }
}

/// Format the omitted-records summary appended when more than
/// [`MAX_RECOVERED_RECORDS_PER_NOTE`] records are eligible.
#[must_use]
pub(super) fn format_omitted_notice(omitted: usize) -> String {
    format!("... and {omitted} additional recovered record(s) omitted")
}

/// Format the status suffix appended on the final recovery attempt.
#[must_use]
pub(super) fn format_final_attempt_suffix(attempt: u32) -> String {
    format!(" (final recovery attempt {attempt}/{MAX_RECOVERY_ATTEMPTS}; abandoned if undelivered)")
}

/// Returns true when `meta` (from `symlink_metadata`) is a symlink or Windows reparse point.
pub(super) fn is_symlink_or_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn is_safe_existing_dir(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|meta| !is_symlink_or_reparse(&meta) && meta.is_dir())
}

fn open_regular_no_follow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

/// Read a regular non-symlink file, failing cleanly if it exceeds `max_bytes`.
pub(super) fn read_bounded_regular_file(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    let pre = fs::symlink_metadata(path)?;
    if is_symlink_or_reparse(&pre) || !pre.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "refusing symlink or non-regular file",
        ));
    }
    let file = open_regular_no_follow(path)?;
    let mut bytes = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "file exceeds maximum allowed byte size",
        ));
    }
    Ok(bytes)
}

/// List non-hidden marker entry names inside `dir`, refusing symlinked directories.
pub(super) fn list_marker_names(dir: &Path) -> Vec<String> {
    let parent_ok = dir
        .parent()
        .is_none_or(|parent| parent.as_os_str().is_empty() || is_safe_existing_dir(parent));
    if !parent_ok || !is_safe_existing_dir(dir) {
        return Vec::new();
    }
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect()
}

/// Read and parse a pending recovery marker without following symlinks and
/// bounded to [`MAX_MARKER_BYTES`].
pub(super) fn read_marker(path: &Path) -> io::Result<PendingMarker> {
    let bytes = read_bounded_regular_file(path, MAX_MARKER_BYTES)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(PendingMarker::default());
    }
    serde_json::from_slice(&bytes).map_err(|err| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("invalid marker json: {err}"),
        )
    })
}

fn ensure_safe_dir(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "refusing non-directory or symlinked recovery dir",
            ));
        }
    }
    hermes_config::create_dir_owner_only(dir)
}

fn ensure_safe_regular_or_absent(path: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if is_symlink_or_reparse(&meta) || !meta.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "refusing non-regular or symlinked recovery marker",
            ));
        }
    }
    Ok(())
}

/// Atomically persist `marker` at `path` as an owner-only regular file (`0o600` on Unix).
pub(super) fn write_marker(path: &Path, marker: &PendingMarker) -> io::Result<()> {
    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "marker path has no parent directory",
        ));
    };
    if let Some(pending_root) = parent.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_safe_dir(pending_root)?;
    }
    ensure_safe_dir(parent)?;
    ensure_safe_regular_or_absent(path)?;
    let body = serde_json::to_vec(marker).map_err(io::Error::other)?;
    hermes_config::atomic_write_owner_only(path, &body).map_err(io::Error::other)
}

/// Ensure an already-exhausted marker is durably persisted as `abandoned`.
pub(super) fn abandon_if_needed(path: &Path, marker: &mut PendingMarker) {
    if marker.status != MarkerStatus::Abandoned {
        marker.status = MarkerStatus::Abandoned;
        if let Err(err) = write_marker(path, marker) {
            tracing::debug!(error = %err, "abandon recovery marker write failed");
        }
    }
}
