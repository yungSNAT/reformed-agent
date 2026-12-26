//! Durable-write storage failure classification and `ENOSPC` diagnostics.
//!
//! Classifies `std::io::Error` values and wrapped storage error text into a
//! small set of actionable local-storage failure kinds (`DiskFull`,
//! `ReadOnly`, `Locked`, `Unavailable`) without misclassifying unrelated
//! in-memory queue, buffer, or channel fullness messages as disk exhaustion.

use std::fmt;
use std::io;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

/// Unix `ENOSPC` (No space left on device).
#[cfg(unix)]
pub const UNIX_ENOSPC: i32 = libc::ENOSPC;
/// Linux `ENOSPC` for callers decoding Unix diagnostics on other platforms.
#[cfg(not(unix))]
pub const UNIX_ENOSPC: i32 = 28;
/// Native Unix `EDQUOT` (Disk quota exceeded).
#[cfg(unix)]
pub const UNIX_EDQUOT: i32 = libc::EDQUOT;
/// Linux `EDQUOT` for callers decoding Unix diagnostics on other platforms.
#[cfg(not(unix))]
pub const UNIX_EDQUOT: i32 = 122;
/// Unix `EROFS` (Read-only file system).
#[cfg(unix)]
pub const UNIX_EROFS: i32 = libc::EROFS;
/// Linux `EROFS` for callers decoding Unix diagnostics on other platforms.
#[cfg(not(unix))]
pub const UNIX_EROFS: i32 = 30;
/// Unix `EIO` (Input/output error).
#[cfg(unix)]
pub const UNIX_EIO: i32 = libc::EIO;
/// Linux `EIO` for callers decoding Unix diagnostics on other platforms.
#[cfg(not(unix))]
pub const UNIX_EIO: i32 = 5;
/// Unix `ENXIO` (No such device or address).
#[cfg(unix)]
pub const UNIX_ENXIO: i32 = libc::ENXIO;
/// Linux `ENXIO` for callers decoding Unix diagnostics on other platforms.
#[cfg(not(unix))]
pub const UNIX_ENXIO: i32 = 6;
/// Windows `ERROR_WRITE_PROTECT` (The media is write protected).
pub const WINDOWS_ERROR_WRITE_PROTECT: i32 = 19;
/// Windows `ERROR_NOT_READY` (The device is not ready).
pub const WINDOWS_ERROR_NOT_READY: i32 = 21;
/// Windows `ERROR_SHARING_VIOLATION`.
pub const WINDOWS_ERROR_SHARING_VIOLATION: i32 = 32;
/// Windows `ERROR_LOCK_VIOLATION`.
pub const WINDOWS_ERROR_LOCK_VIOLATION: i32 = 33;
/// Windows `ERROR_HANDLE_DISK_FULL` (The disk is full).
pub const WINDOWS_ERROR_HANDLE_DISK_FULL: i32 = 39;
/// Windows `ERROR_DISK_FULL` (There is not enough space on the disk).
pub const WINDOWS_ERROR_DISK_FULL: i32 = 112;
/// Windows `ERROR_IO_DEVICE` (I/O device error).
pub const WINDOWS_ERROR_IO_DEVICE: i32 = 1117;
/// Windows `ERROR_DISK_QUOTA_EXCEEDED` (Disk quota exceeded).
pub const WINDOWS_ERROR_DISK_QUOTA_EXCEEDED: i32 = 1295;

const DISK_FULL_PHRASES: &[&str] = &[
    "no space left on device",
    "no space left on disk",
    "disk full",
    "disk is full",
    "disk_full",
    "not enough space on the disk",
    "disk quota exceeded",
    "disc quota exceeded",
    "storage quota was exceeded",
    "sqlite_full",
    "enospc",
    "edquot",
];

const READ_ONLY_PHRASES: &[&str] = &[
    "read-only file system",
    "read-only filesystem",
    "readonly database",
    "sqlite_readonly",
    "erofs",
];

const LOCKED_PHRASES: &[&str] = &[
    "database is locked",
    "database table is locked",
    "sqlite_busy",
];

const UNAVAILABLE_PHRASES: &[&str] = &[
    "disk i/o error",
    "input/output error",
    "device not configured",
];

/// Actionable category for local storage and durable-write failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageFailureKind {
    /// The target filesystem has no free space or exceeded its disk quota.
    DiskFull,
    /// The target filesystem or database cannot be modified because it is read-only.
    ReadOnly,
    /// Another writer or transaction holds a conflicting lock on the storage target.
    Locked,
    /// The underlying storage device or I/O path failed or disappeared.
    Unavailable,
}

impl StorageFailureKind {
    /// All storage failure kinds in deterministic order.
    pub const ALL: [Self; 4] = [
        Self::DiskFull,
        Self::ReadOnly,
        Self::Locked,
        Self::Unavailable,
    ];

    /// Canonical snake_case identifier for wire and telemetry payloads.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DiskFull => "disk_full",
            Self::ReadOnly => "read_only",
            Self::Locked => "locked",
            Self::Unavailable => "unavailable",
        }
    }

    /// Human-readable cause label embedded in durable-write diagnostics.
    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::DiskFull => "disk full",
            Self::ReadOnly => "read-only filesystem",
            Self::Locked => "storage locked",
            Self::Unavailable => "storage unavailable",
        }
    }
}

impl fmt::Display for StorageFailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classifies a Unix raw OS error code (`errno`) into a [`StorageFailureKind`].
#[must_use]
pub const fn classify_unix_os_error(code: i32) -> Option<StorageFailureKind> {
    match code {
        UNIX_ENOSPC | UNIX_EDQUOT => Some(StorageFailureKind::DiskFull),
        UNIX_EROFS => Some(StorageFailureKind::ReadOnly),
        UNIX_EIO | UNIX_ENXIO => Some(StorageFailureKind::Unavailable),
        _ => None,
    }
}

/// Classifies a Windows Win32 raw OS error code into a [`StorageFailureKind`].
#[must_use]
pub const fn classify_windows_os_error(code: i32) -> Option<StorageFailureKind> {
    match code {
        WINDOWS_ERROR_HANDLE_DISK_FULL
        | WINDOWS_ERROR_DISK_FULL
        | WINDOWS_ERROR_DISK_QUOTA_EXCEEDED => Some(StorageFailureKind::DiskFull),
        WINDOWS_ERROR_WRITE_PROTECT => Some(StorageFailureKind::ReadOnly),
        WINDOWS_ERROR_SHARING_VIOLATION | WINDOWS_ERROR_LOCK_VIOLATION => {
            Some(StorageFailureKind::Locked)
        }
        WINDOWS_ERROR_NOT_READY | WINDOWS_ERROR_IO_DEVICE => Some(StorageFailureKind::Unavailable),
        _ => None,
    }
}

#[cfg(unix)]
const fn classify_platform_os_error(code: i32) -> Option<StorageFailureKind> {
    classify_unix_os_error(code)
}

#[cfg(windows)]
const fn classify_platform_os_error(code: i32) -> Option<StorageFailureKind> {
    classify_windows_os_error(code)
}

#[cfg(not(any(unix, windows)))]
const fn classify_platform_os_error(_code: i32) -> Option<StorageFailureKind> {
    None
}

const fn classify_io_error_kind(kind: io::ErrorKind) -> Option<StorageFailureKind> {
    match kind {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            Some(StorageFailureKind::DiskFull)
        }
        io::ErrorKind::ReadOnlyFilesystem => Some(StorageFailureKind::ReadOnly),
        _ => None,
    }
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn contains_ascii_phrase(haystack: &str, phrase: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(phrase) {
        let start = offset + pos;
        let end = start + phrase.len();
        let left_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn contains_any_phrase(haystack: &str, phrases: &[&str]) -> bool {
    phrases
        .iter()
        .any(|phrase| contains_ascii_phrase(haystack, phrase))
}

/// Classifies a storage error message string into a [`StorageFailureKind`].
#[must_use]
pub fn classify_error_text(message: &str) -> Option<StorageFailureKind> {
    let lower = message.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if contains_any_phrase(&lower, DISK_FULL_PHRASES) {
        return Some(StorageFailureKind::DiskFull);
    }
    if contains_any_phrase(&lower, READ_ONLY_PHRASES) {
        return Some(StorageFailureKind::ReadOnly);
    }
    if contains_any_phrase(&lower, LOCKED_PHRASES) {
        return Some(StorageFailureKind::Locked);
    }
    if contains_any_phrase(&lower, UNAVAILABLE_PHRASES) {
        return Some(StorageFailureKind::Unavailable);
    }
    None
}

/// Classifies a [`std::io::Error`] using platform OS error codes, [`io::ErrorKind`],
/// and fallback error message inspection.
#[must_use]
pub fn classify_io_error(err: &io::Error) -> Option<StorageFailureKind> {
    if let Some(kind) = err.raw_os_error().and_then(classify_platform_os_error) {
        return Some(kind);
    }
    if let Some(kind) = classify_io_error_kind(err.kind()) {
        return Some(kind);
    }
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::AlreadyExists
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::PermissionDenied
    ) {
        return None;
    }
    classify_error_text(&err.to_string())
}

/// Formats a durable-write I/O error with operation, path, and explicit storage cause
/// diagnostics (for example `"disk full"` on `ENOSPC` / `ERROR_DISK_FULL`).
#[must_use]
pub fn format_durable_write_error(operation: &str, path: &Path, err: &io::Error) -> String {
    match classify_io_error(err) {
        Some(kind) => format!(
            "{operation} failed for {} ({}): {err}",
            path.display(),
            kind.summary()
        ),
        None => format!("{operation} failed for {}: {err}", path.display()),
    }
}

#[cfg(test)]
#[path = "storage_error_tests.rs"]
mod tests;
