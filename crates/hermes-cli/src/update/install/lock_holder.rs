//! Structured update lock-holder metadata and fail-closed parser for `.hermes-update.lock`.

use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Lock file name created beside the binary during `update --apply`.
pub(super) const UPDATE_LOCK_FILE: &str = ".hermes-update.lock";

/// Maximum lock-file size read when inspecting an existing holder record.
pub(super) const MAX_LOCK_FILE_BYTES: usize = 16 * 1024;

/// Maximum byte length allowed for the `version` field in holder metadata.
pub(super) const MAX_VERSION_BYTES: usize = 128;

/// Tolerance for future clock skew when validating `started_at_unix`.
pub(super) const MAX_FUTURE_SKEW_SECS: u64 = 300;

/// Structured holder record stored in `.hermes-update.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LockHolderMetadata {
    pub(super) pid: u32,
    pub(super) started_at_unix: u64,
    pub(super) version: String,
}

impl LockHolderMetadata {
    /// Captures the current process's holder metadata.
    pub(super) fn current() -> Self {
        Self {
            pid: std::process::id(),
            started_at_unix: current_unix_timestamp(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Fail-closed inspection outcome for `.hermes-update.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LockHolderState {
    /// Valid structured holder metadata parsed within all bounds.
    Active(LockHolderMetadata),
    /// No lock file exists at the inspected path.
    Missing,
    /// Unreadable, symlinked, oversized, or invalid metadata.
    /// Callers must fail closed and never blindly delete or steal the lock.
    CorruptOrUnknown(String),
}

/// Returns the current Unix epoch timestamp in seconds, clamped to 0 before 1970.
pub(super) fn current_unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

/// Serializes holder metadata as a single-line JSON object without panicking.
pub(super) fn serialize_lock_holder(metadata: &LockHolderMetadata) -> Vec<u8> {
    let mut text = serde_json::json!({
        "pid": metadata.pid,
        "started_at_unix": metadata.started_at_unix,
        "version": metadata.version,
    })
    .to_string();
    text.push('\n');
    text.into_bytes()
}

#[cfg(any(windows, test))]
pub(super) fn is_reparse_point_attr(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    (attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if is_reparse_point_attr(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Refuses a missing, non-directory, or symlinked parent folder on non-Unix
/// hosts. On Windows `is_symlink` covers symbolic links and junctions only, so a
/// folder carrying another reparse tag (such as a cloud-sync placeholder) is
/// still accepted. Note: Windows leaf opens use `FILE_FLAG_OPEN_REPARSE_POINT`,
/// whilst parent-directory validation remains path-based.
#[cfg(not(unix))]
pub(super) fn validate_lock_parent(dir: &Path) -> io::Result<()> {
    let normalized = dir.components().as_path();
    let meta = fs::symlink_metadata(normalized)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "update lock directory must not be a symbolic link or junction",
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            ErrorKind::NotADirectory,
            "update lock parent path is not a directory",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn open_lock_dir_unix(dir: &Path) -> io::Result<std::os::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    let normalized = dir.components().as_path();
    let flags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    rustix::fs::open(normalized, flags, Mode::empty()).map_err(|errno| {
        if matches!(errno, rustix::io::Errno::LOOP | rustix::io::Errno::MLINK)
            || (errno == rustix::io::Errno::NOTDIR
                && fs::symlink_metadata(normalized).is_ok_and(|meta| meta.file_type().is_symlink()))
        {
            io::Error::new(
                ErrorKind::InvalidInput,
                "update lock directory must not be a symbolic link or junction",
            )
        } else {
            io::Error::from(errno)
        }
    })
}

#[cfg(unix)]
fn open_lock_for_create_unix(dir: &Path) -> io::Result<(std::os::fd::OwnedFd, fs::File)> {
    use rustix::fs::{Mode, OFlags};
    let dir_fd = open_lock_dir_unix(dir)?;
    let flags = OFlags::WRONLY
        .union(OFlags::CREATE)
        .union(OFlags::EXCL)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    let fd = rustix::fs::openat(
        &dir_fd,
        UPDATE_LOCK_FILE,
        flags,
        Mode::RUSR.union(Mode::WUSR),
    )?;
    Ok((dir_fd, fs::File::from(fd)))
}

#[cfg(unix)]
fn write_new_lock_payload_in_dir(
    dir_fd: &std::os::fd::OwnedFd,
    writer: &mut impl Write,
    payload: &[u8],
) -> io::Result<()> {
    if let Err(err) = writer.write_all(payload).and_then(|()| writer.flush()) {
        let _ = rustix::fs::unlinkat(dir_fd, UPDATE_LOCK_FILE, rustix::fs::AtFlags::empty());
        return Err(err);
    }
    Ok(())
}

#[cfg(not(unix))]
fn open_lock_for_create(dir: &Path, path: &Path) -> io::Result<fs::File> {
    validate_lock_parent(dir)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

#[cfg(not(unix))]
fn write_new_lock_payload(path: &Path, writer: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    if let Err(err) = writer.write_all(payload).and_then(|()| writer.flush()) {
        let _ = fs::remove_file(path);
        return Err(err);
    }
    Ok(())
}

/// Atomically creates `.hermes-update.lock` inside `dir` and writes `metadata`.
pub(super) fn create_lock_file(dir: &Path, metadata: &LockHolderMetadata) -> io::Result<PathBuf> {
    let path = dir.join(UPDATE_LOCK_FILE);
    let payload = serialize_lock_holder(metadata);
    #[cfg(unix)]
    let file = {
        let (dir_fd, mut file) = open_lock_for_create_unix(dir)?;
        write_new_lock_payload_in_dir(&dir_fd, &mut file, &payload)?;
        file
    };
    #[cfg(not(unix))]
    let file = {
        let mut file = open_lock_for_create(dir, &path)?;
        write_new_lock_payload(&path, &mut file, &payload)?;
        file
    };
    let _ = file.sync_all();
    Ok(path)
}

fn open_lock_for_read(path: &Path) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY
            .union(OFlags::NOFOLLOW)
            .union(OFlags::NONBLOCK)
            .union(OFlags::CLOEXEC);
        let fd = if let (Some(parent), Some(name)) = (
            path.parent().filter(|p| !p.as_os_str().is_empty()),
            path.file_name(),
        ) {
            let dir_fd = open_lock_dir_unix(parent)?;
            rustix::fs::openat(&dir_fd, name, flags, Mode::empty())?
        } else {
            rustix::fs::open(path, flags, Mode::empty())?
        };
        Ok(fs::File::from(fd))
    }
    #[cfg(not(unix))]
    {
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        opts.open(path)
    }
}

fn lock_io_error(err: io::Error) -> String {
    format!("cannot read lock file: {err}")
}

fn validate_lock_file_metadata(meta: &fs::Metadata) -> Result<(), String> {
    if is_symlink_or_reparse(meta) {
        return Err("lock file is a symbolic link or reparse point".to_string());
    }
    if !meta.is_file() {
        return Err("lock path is not a regular file".to_string());
    }
    if meta.len() > MAX_LOCK_FILE_BYTES as u64 {
        return Err(format!(
            "lock file exceeds {MAX_LOCK_FILE_BYTES} byte limit"
        ));
    }
    Ok(())
}

fn read_bounded_lock_reader(reader: impl Read, max_bytes: usize) -> Result<Vec<u8>, String> {
    let limit = max_bytes.saturating_add(1) as u64;
    let mut buf = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(lock_io_error)?;
    if buf.len() > max_bytes {
        return Err(format!("lock file exceeds {max_bytes} byte limit"));
    }
    Ok(buf)
}

fn read_regular_lock_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let mut file = match open_lock_for_read(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot open lock file: {err}")),
    };
    let meta = file.metadata().map_err(lock_io_error)?;
    validate_lock_file_metadata(&meta)?;
    let bytes = read_bounded_lock_reader(&mut file, MAX_LOCK_FILE_BYTES)?;
    Ok(Some(bytes))
}

fn parse_pid(map: &serde_json::Map<String, serde_json::Value>) -> Result<u32, String> {
    let raw = map
        .get("pid")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "lock metadata has invalid pid".to_string())?;
    let pid = u32::try_from(raw).map_err(|_| "lock metadata pid exceeds u32::MAX".to_string())?;
    if pid == 0 {
        return Err("lock metadata pid must be positive".to_string());
    }
    Ok(pid)
}

fn parse_started_at_unix(
    map: &serde_json::Map<String, serde_json::Value>,
    now_unix: u64,
) -> Result<u64, String> {
    let ts = map
        .get("started_at_unix")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "lock metadata has invalid started_at_unix".to_string())?;
    let future_limit = now_unix.saturating_add(MAX_FUTURE_SKEW_SECS);
    if ts > future_limit {
        return Err("lock metadata started_at_unix is too far in the future".to_string());
    }
    Ok(ts)
}

fn parse_version(map: &serde_json::Map<String, serde_json::Value>) -> Result<String, String> {
    let version = map
        .get("version")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "lock metadata has invalid version".to_string())?;
    if version.is_empty()
        || version.len() > MAX_VERSION_BYTES
        || version.chars().any(|ch| !ch.is_ascii_graphic())
    {
        return Err("lock metadata version is empty, oversized, or malformed".to_string());
    }
    Ok(version.to_string())
}

/// Parses raw lock-file bytes fail-closed under size and field bounds.
pub(super) fn parse_lock_holder_bytes(bytes: &[u8], now_unix: u64) -> LockHolderState {
    if bytes.len() > MAX_LOCK_FILE_BYTES {
        return LockHolderState::CorruptOrUnknown(format!(
            "lock metadata exceeds {MAX_LOCK_FILE_BYTES} byte limit"
        ));
    }
    let parsed: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(err) => {
            return LockHolderState::CorruptOrUnknown(format!("malformed lock JSON: {err}"));
        }
    };
    let Some(map) = parsed.as_object() else {
        return LockHolderState::CorruptOrUnknown(
            "lock metadata must be a JSON object".to_string(),
        );
    };
    match parse_holder_fields(map, now_unix) {
        Ok(holder) => LockHolderState::Active(holder),
        Err(reason) => LockHolderState::CorruptOrUnknown(reason),
    }
}

fn parse_holder_fields(
    map: &serde_json::Map<String, serde_json::Value>,
    now_unix: u64,
) -> Result<LockHolderMetadata, String> {
    Ok(LockHolderMetadata {
        pid: parse_pid(map)?,
        started_at_unix: parse_started_at_unix(map, now_unix)?,
        version: parse_version(map)?,
    })
}

/// Reads and validates an existing lock file fail-closed without following symlinks.
pub(super) fn inspect_lock_holder(path: &Path, now_unix: u64) -> LockHolderState {
    #[cfg(not(unix))]
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Err(err) = validate_lock_parent(parent) {
            return LockHolderState::CorruptOrUnknown(err.to_string());
        }
    }
    match read_regular_lock_bytes(path) {
        Ok(None) => LockHolderState::Missing,
        Ok(Some(bytes)) => parse_lock_holder_bytes(&bytes, now_unix),
        Err(reason) => LockHolderState::CorruptOrUnknown(reason),
    }
}

/// Formats a refusal message for an existing `.hermes-update.lock` without stealing it.
pub(super) fn describe_existing_lock(path: &Path) -> String {
    describe_existing_lock_at(path, current_unix_timestamp())
}

pub(super) fn describe_existing_lock_at(path: &Path, now_unix: u64) -> String {
    match inspect_lock_holder(path, now_unix) {
        LockHolderState::Active(holder) => format!(
            "another update is running (pid {}, version {}, {} exists); \
             if none is, delete that file and try again",
            holder.pid,
            holder.version,
            path.display()
        ),
        LockHolderState::Missing => format!(
            "another update is running ({} vanished during check); try again once it finishes",
            path.display()
        ),
        LockHolderState::CorruptOrUnknown(reason) => format!(
            "another update is running or lock metadata is invalid ({reason}; {} exists); \
             inspect and delete that file manually if no update is active",
            path.display()
        ),
    }
}

#[cfg(test)]
#[path = "lock_holder_tests.rs"]
mod lock_holder_tests;
