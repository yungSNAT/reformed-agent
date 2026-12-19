//! Exclusive cross-platform advisory lockfile guard for [`crate::http_store::HttpMcpServerStore`].

use std::ffi::OsStr;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use hermes_config::file_identity;
use hermes_config::file_identity_from_file;
use hermes_config::FileIdentity;

use crate::McpError;

/// Default advisory lock filename beside `mcp-servers.json`.
pub const DEFAULT_LOCK_FILENAME: &str = "mcp-servers.lock";
/// Default maximum time to wait for the exclusive store lock.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(10);

/// Guard holding an OS-kernel exclusive advisory lock on the store lockfile.
///
/// The lock is released automatically when dropped. The lockfile itself is
/// never unlinked so concurrent waiters never lock an unlinked inode.
#[derive(Debug)]
pub(crate) struct StoreLockGuard {
    _file: File,
}

/// Derives the advisory lockfile path for a backing store file path.
#[must_use]
pub(crate) fn lock_path_for(store_path: &Path) -> PathBuf {
    if store_path.extension().and_then(OsStr::to_str) == Some("json") {
        return store_path.with_extension("lock");
    }
    let mut name = store_path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

/// Acquires an exclusive advisory lock on the sibling lockfile with bounded retries.
pub(crate) fn acquire_store_lock(
    store_path: &Path,
    timeout: Duration,
) -> Result<StoreLockGuard, McpError> {
    let lock_path = lock_path_for(store_path);
    let (file, opened) = open_verified_lock_file(&lock_path)?;
    retry_exclusive_lock_with(&lock_path, timeout, || file.try_lock())?;
    verify_identity_options(Some(opened), regular_lock_identity(&lock_path)?)?;
    Ok(StoreLockGuard { _file: file })
}

fn open_verified_lock_file(lock_path: &Path) -> Result<(File, FileIdentity), McpError> {
    ensure_parent_dir(lock_path)?;
    check_lock_metadata(fs::symlink_metadata(lock_path))?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    let on_disk = regular_lock_identity(lock_path)?;
    let opened = verify_identity_options(file_identity_from_file(&file), on_disk)?;
    Ok((file, opened))
}

pub(crate) fn regular_lock_identity(lock_path: &Path) -> Result<Option<FileIdentity>, McpError> {
    check_lock_metadata(fs::symlink_metadata(lock_path))?;
    Ok(file_identity(lock_path))
}

pub(crate) fn ensure_parent_dir(lock_path: &Path) -> Result<(), McpError> {
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub(crate) fn check_lock_metadata(meta: io::Result<fs::Metadata>) -> Result<(), McpError> {
    match meta {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(McpError::Config(
            "MCP HTTP server lock path must be a regular file".to_string(),
        )),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(McpError::Io(err.to_string())),
    }
}

pub(crate) fn verify_identity_options(
    opened: Option<FileIdentity>,
    on_disk: Option<FileIdentity>,
) -> Result<FileIdentity, McpError> {
    let Some(opened) = opened else {
        return Err(McpError::Io(
            "Failed to read MCP store lock file identity".to_string(),
        ));
    };
    let Some(on_disk) = on_disk else {
        return Err(McpError::Config(
            "MCP store lock path disappeared during lock acquisition".to_string(),
        ));
    };
    if !opened.same_file(&on_disk) || opened.links != 1 {
        return Err(McpError::Config(
            "MCP store lock path was replaced or has multiple hard links".to_string(),
        ));
    }
    Ok(opened)
}

pub(crate) fn retry_exclusive_lock_with<F>(
    lock_path: &Path,
    timeout: Duration,
    mut try_lock: F,
) -> Result<(), McpError>
where
    F: FnMut() -> Result<(), TryLockError>,
{
    let start = Instant::now();
    loop {
        match try_lock() {
            Ok(()) => return Ok(()),
            Err(TryLockError::WouldBlock) => {
                let Some(remaining) = timeout
                    .checked_sub(start.elapsed())
                    .filter(|d| !d.is_zero())
                else {
                    return Err(map_try_lock_err(TryLockError::WouldBlock, lock_path));
                };
                thread::sleep(LOCK_RETRY_INTERVAL.min(remaining));
            }
            Err(err) => return Err(map_try_lock_err(err, lock_path)),
        }
    }
}

pub(crate) fn map_try_lock_err(err: TryLockError, lock_path: &Path) -> McpError {
    let display_path = lock_path.display();
    match err {
        TryLockError::WouldBlock => McpError::Io(format!(
            "Timed out waiting for exclusive MCP store lock '{display_path}'"
        )),
        TryLockError::Error(io_err) => McpError::Io(format!(
            "Failed to lock MCP store '{display_path}': {io_err}"
        )),
    }
}
