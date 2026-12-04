//! One window per Hermes home: an advisory lock on `<home>/desktop.lock`,
//! held for the life of the process and released by the operating system when
//! it ends, however it ends.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::{fmt, io};

pub const LOCK_FILE: &str = "desktop.lock";

/// Holds the lock until dropped.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

#[derive(Debug)]
pub struct LockError {
    pub path: PathBuf,
    pub source: io::Error,
}

impl LockError {
    /// Another process holds the lock.
    pub fn already_open(&self) -> bool {
        self.source.kind() == io::ErrorKind::WouldBlock
    }
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.already_open() {
            write!(
                f,
                "Reformed Agent Desktop is already open for this home (lock {}). Switch to that window.",
                self.path.display()
            )
        } else {
            write!(
                f,
                "Couldn't take the lock {}: {}",
                self.path.display(),
                self.source
            )
        }
    }
}

/// Creates `home` (owner-only, as the agent creates it) and locks its
/// `desktop.lock` without waiting.
pub fn acquire(home: &Path) -> Result<InstanceLock, LockError> {
    let path = home.join(LOCK_FILE);
    let error = |source| LockError {
        path: path.clone(),
        source,
    };
    hermes_config::create_dir_owner_only(home).map_err(error)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(error)?;
    file.try_lock().map_err(io::Error::from).map_err(error)?;
    Ok(InstanceLock { _file: file })
}
