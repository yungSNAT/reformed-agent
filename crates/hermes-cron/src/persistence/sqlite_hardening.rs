// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Pre-open filesystem hardening, WAL configuration, and bounded busy retry for
//! SQLite cron job persistence.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags};

use super::CronPersistenceError;

const SQLITE_BUSY_TIMEOUT_MS: i64 = 5_000;
const SQLITE_INIT_MAX_RETRIES: u32 = 15;
const SQLITE_INIT_BACKOFF_STEP_MS: u64 = 5;
const SQLITE_INIT_MAX_WAIT: Duration = Duration::from_secs(6);
const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];
const DB_FLAGS: OpenFlags = OpenFlags::SQLITE_OPEN_READ_WRITE
    .union(OpenFlags::SQLITE_OPEN_NO_MUTEX)
    .union(OpenFlags::SQLITE_OPEN_NOFOLLOW);

const CRON_JOBS_SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS cron_jobs (
    id TEXT PRIMARY KEY,
    data TEXT NOT NULL
);";

/// Open a hardened SQLite connection at `db_path` in WAL mode with schema ready.
pub(super) fn open_hardened_connection(db_path: &Path) -> Result<Connection, CronPersistenceError> {
    let resolved = prepare_sqlite_path(db_path).map_err(CronPersistenceError::Io)?;
    let mut conn = Connection::open_with_flags(&resolved, DB_FLAGS)?;
    configure_connection(&mut conn)?;
    Ok(conn)
}

/// Verify parent, sidecars, and database file before SQLite opens the path.
pub(super) fn prepare_sqlite_path(db_path: &Path) -> io::Result<PathBuf> {
    let raw = db_path.to_string_lossy();
    if raw.is_empty()
        || raw == ":memory:"
        || raw
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("file:"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cron jobs require a persistent SQLite file",
        ));
    }
    let resolved = if db_path.is_absolute() {
        db_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(db_path)
    };
    ensure_owner_only_parent(&resolved)?;
    verify_sqlite_sidecars(&resolved)?;
    verify_or_create_db_file(&resolved)?;
    Ok(resolved)
}

/// Return the SQLite `-wal`, `-shm`, and `-journal` sidecar paths for `db_path`.
pub(super) fn sqlite_sidecar_paths(db_path: &Path) -> [PathBuf; 3] {
    SIDECAR_SUFFIXES.map(|suffix| {
        let mut raw = db_path.as_os_str().to_os_string();
        raw.push(suffix);
        PathBuf::from(raw)
    })
}

fn perm_denied(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

#[cfg(any(windows, test))]
fn is_windows_link(symlink: bool, attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    symlink || attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(any(unix, test))]
pub(super) fn validate_unix_file_mode(path: &Path, mode: u32) -> io::Result<()> {
    if mode & 0o077 != 0 {
        let perms = mode & 0o777;
        return Err(perm_denied(format!(
            "refusing overly permissive SQLite file {} (mode {perms:04o}). Stop all writers, verify ownership and restrict this file to mode 0600 before retrying",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(any(unix, test))]
pub(super) fn validate_unix_owner_uid(
    path: &Path,
    file_uid: u32,
    expected_uid: u32,
) -> io::Result<()> {
    if file_uid != expected_uid {
        return Err(perm_denied(format!(
            "refusing SQLite file {} owned by uid {file_uid}; expected {expected_uid}",
            path.display()
        )));
    }
    Ok(())
}

fn reject_symlink_or_reparse(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    let blocked = {
        use std::os::windows::fs::MetadataExt;
        is_windows_link(meta.file_type().is_symlink(), meta.file_attributes())
    };
    #[cfg(not(windows))]
    let blocked = meta.file_type().is_symlink();
    if blocked {
        let msg = format!("refusing symlink or reparse point at {}", path.display());
        return Err(perm_denied(msg));
    }
    Ok(())
}

fn probe_symlink_metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn verify_existing_dir(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    reject_symlink_or_reparse(path, meta)?;
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("SQLite parent path is not a directory: {}", path.display()),
        ));
    }
    Ok(())
}

fn check_ancestors(parent: &Path) -> io::Result<()> {
    for ancestor in parent.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        let Some(meta) = probe_symlink_metadata(ancestor)? else {
            continue;
        };
        verify_existing_dir(ancestor, &meta)?;
    }
    Ok(())
}

fn create_owner_only_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn ensure_owner_only_parent(db_path: &Path) -> io::Result<()> {
    let parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    check_ancestors(parent)?;
    if probe_symlink_metadata(parent)?.is_none() {
        create_owner_only_dir(parent)?;
    }
    let meta = fs::symlink_metadata(parent)?;
    verify_existing_dir(parent, &meta)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        validate_unix_owner_uid(parent, meta.uid(), rustix::process::geteuid().as_raw())?;
        if meta.mode() & 0o022 != 0 {
            return Err(perm_denied(format!(
                "refusing group or world writable SQLite directory {}",
                parent.display()
            )));
        }
    }
    Ok(())
}

fn path_is_missing(path: &Path) -> io::Result<bool> {
    Ok(probe_symlink_metadata(path)?.is_none())
}

fn check_link_count(
    path: &Path,
    links: Option<u64>,
    allow_disappear: bool,
    is_missing: fn(&Path) -> io::Result<bool>,
) -> io::Result<()> {
    if links == Some(1) {
        return Ok(());
    }
    if links.is_none() && allow_disappear && is_missing(path)? {
        return Ok(());
    }
    Err(perm_denied(format!(
        "SQLite file must have exactly one hard link: {}",
        path.display()
    )))
}

fn verify_existing_regular_file(
    path: &Path,
    meta: &fs::Metadata,
    allow_disappear: bool,
) -> io::Result<()> {
    reject_symlink_or_reparse(path, meta)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing non-regular SQLite path {}", path.display()),
        ));
    }
    #[cfg(unix)]
    let links = Some(std::os::unix::fs::MetadataExt::nlink(meta));
    #[cfg(windows)]
    let links = hermes_config::file_identity(path).map(|id| id.links);
    check_link_count(path, links, allow_disappear, path_is_missing)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        validate_unix_file_mode(path, meta.mode())?;
        validate_unix_owner_uid(path, meta.uid(), rustix::process::geteuid().as_raw())?;
    }
    Ok(())
}

pub(super) fn precreate_db_file(db_path: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Err(err) = options.open(db_path) {
        if err.kind() != io::ErrorKind::AlreadyExists {
            return Err(err);
        }
        let meta = fs::symlink_metadata(db_path)?;
        return verify_existing_regular_file(db_path, &meta, false);
    }
    Ok(())
}

fn verify_or_create_db_file(db_path: &Path) -> io::Result<()> {
    if let Some(meta) = probe_symlink_metadata(db_path)? {
        return verify_existing_regular_file(db_path, &meta, false);
    }
    precreate_db_file(db_path)
}

fn verify_sqlite_sidecars(db_path: &Path) -> io::Result<()> {
    for sidecar in sqlite_sidecar_paths(db_path) {
        if let Some(meta) = probe_symlink_metadata(&sidecar)? {
            verify_existing_regular_file(&sidecar, &meta, true)?;
        }
    }
    Ok(())
}

fn is_transient_lock_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

pub(super) fn retry_sqlite_busy_with_step<T, F>(
    max_retries: u32,
    backoff_step_ms: u64,
    max_wait: Duration,
    mut op: F,
) -> Result<T, CronPersistenceError>
where
    F: FnMut(Duration) -> rusqlite::Result<T>,
{
    let started = Instant::now();
    let mut retries = 0u32;
    loop {
        let attempt_budget = max_wait.saturating_sub(started.elapsed());
        match op(attempt_budget) {
            Ok(value) => return Ok(value),
            Err(err) if retries < max_retries && is_transient_lock_error(&err) => {
                let remaining = max_wait.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Err(CronPersistenceError::from(err));
                }
                retries += 1;
                let delay =
                    Duration::from_millis(backoff_step_ms.saturating_mul(u64::from(retries)))
                        .min(remaining);
                thread::sleep(delay);
                if max_wait.saturating_sub(started.elapsed()).is_zero() {
                    return Err(CronPersistenceError::from(err));
                }
            }
            Err(err) => return Err(CronPersistenceError::from(err)),
        }
    }
}

fn attempt_busy_timeout_ms(remaining: Duration) -> i64 {
    i64::try_from(remaining.as_millis())
        .unwrap_or(SQLITE_BUSY_TIMEOUT_MS)
        .min(SQLITE_BUSY_TIMEOUT_MS)
}

fn retry_conn_busy<T, F>(
    conn: &mut Connection,
    started: Instant,
    max_wait: Duration,
    mut op: F,
) -> Result<T, CronPersistenceError>
where
    F: FnMut(&mut Connection) -> rusqlite::Result<T>,
{
    retry_sqlite_busy_with_step(
        SQLITE_INIT_MAX_RETRIES,
        SQLITE_INIT_BACKOFF_STEP_MS,
        max_wait.saturating_sub(started.elapsed()),
        |remaining| {
            conn.pragma_update(None, "busy_timeout", attempt_busy_timeout_ms(remaining))?;
            op(conn)
        },
    )
}

fn configure_connection(conn: &mut Connection) -> Result<(), CronPersistenceError> {
    configure_connection_with_wait(conn, SQLITE_INIT_MAX_WAIT)
}

fn configure_connection_with_wait(
    conn: &mut Connection,
    max_wait: Duration,
) -> Result<(), CronPersistenceError> {
    let started = Instant::now();
    conn.pragma_update(None, "trusted_schema", "OFF")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    let mode: String = retry_conn_busy(conn, started, max_wait, |conn| {
        conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
    })?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(CronPersistenceError::Sqlite(format!(
            "cron jobs require WAL mode, SQLite returned {mode}"
        )));
    }
    retry_conn_busy(conn, started, max_wait, |conn| {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(CRON_JOBS_SCHEMA_SQL)
    })?;
    conn.pragma_update(None, "busy_timeout", SQLITE_BUSY_TIMEOUT_MS)?;
    Ok(())
}

#[cfg(test)]
#[path = "sqlite_hardening_tests.rs"]
mod tests;
