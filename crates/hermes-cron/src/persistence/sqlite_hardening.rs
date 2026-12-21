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

pub(super) fn retry_sqlite_busy<T, F>(op: F) -> Result<T, CronPersistenceError>
where
    F: FnMut() -> rusqlite::Result<T>,
{
    retry_sqlite_busy_with_step(
        SQLITE_INIT_MAX_RETRIES,
        SQLITE_INIT_BACKOFF_STEP_MS,
        SQLITE_INIT_MAX_WAIT,
        op,
    )
}

pub(super) fn retry_sqlite_busy_with_step<T, F>(
    max_retries: u32,
    backoff_step_ms: u64,
    max_wait: Duration,
    mut op: F,
) -> Result<T, CronPersistenceError>
where
    F: FnMut() -> rusqlite::Result<T>,
{
    let started = Instant::now();
    let mut retries = 0u32;
    loop {
        match op() {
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
            }
            Err(err) => return Err(CronPersistenceError::from(err)),
        }
    }
}

fn configure_connection(conn: &mut Connection) -> Result<(), CronPersistenceError> {
    conn.pragma_update(None, "busy_timeout", SQLITE_BUSY_TIMEOUT_MS)?;
    conn.pragma_update(None, "trusted_schema", "OFF")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    let mode: String =
        retry_sqlite_busy(|| conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0)))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(CronPersistenceError::Sqlite(format!(
            "cron jobs require WAL mode, SQLite returned {mode}"
        )));
    }
    retry_sqlite_busy(|| {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(CRON_JOBS_SCHEMA_SQL)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn transient_database_names_are_rejected_before_open() {
        for name in ["", ":memory:", "file:legacy.db?mode=rw", "FILE:other.db"] {
            let err = prepare_sqlite_path(Path::new(name)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn a_non_wal_connection_must_not_initialise_the_schema() {
        let mut conn = Connection::open_in_memory().unwrap();
        let err = configure_connection(&mut conn).unwrap_err();
        assert!(err.to_string().contains("memory"));
        assert!(!conn.table_exists(None, "cron_jobs").unwrap());
    }

    #[test]
    fn unix_mode_uid_and_windows_reparse_validators_enforce_invariants() {
        let path = Path::new("cron_jobs.db");
        for allowed in [0o600, 0o400, 0o100_600] {
            assert!(
                validate_unix_file_mode(path, allowed).is_ok(),
                "{allowed:o}"
            );
        }
        for permissive in [0o644, 0o660, 0o604, 0o777, 0o640, 0o606, 0o100_644] {
            let err = validate_unix_file_mode(path, permissive).expect_err("reject permissive");
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        }
        assert!(validate_unix_owner_uid(path, 1001, 1001).is_ok());
        let uid_err = validate_unix_owner_uid(path, 0, 1001).expect_err("reject foreign uid");
        assert_eq!(uid_err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!is_windows_link(false, 0x0080));
        assert!(is_windows_link(true, 0x0080));
        assert!(is_windows_link(false, 0x0400) && is_windows_link(false, 0x0410));
        let mode = validate_unix_file_mode(path, 0o100_644).unwrap_err();
        assert!(mode.to_string().contains("(mode 0644)"));
        let expected = [
            "cron_jobs.db-wal",
            "cron_jobs.db-shm",
            "cron_jobs.db-journal",
        ]
        .map(PathBuf::from);
        assert_eq!(sqlite_sidecar_paths(path), expected);
    }

    #[test]
    fn retry_sqlite_busy_handles_recovery_exhaustion_and_fatal_errors() {
        let mk = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        let mut tries = 0u32;
        let ok = retry_sqlite_busy(|| {
            tries += 1;
            if tries == 1 {
                Err(mk(rusqlite::ffi::SQLITE_BUSY))
            } else {
                Ok(7usize)
            }
        })
        .expect("transient busy recovers");
        assert_eq!((ok, tries), (7, 2));

        let mut locked = 0u32;
        let out = retry_sqlite_busy_with_step::<(), _>(3, 0, Duration::from_secs(1), || {
            locked += 1;
            assert!(locked <= 4, "retry budget exceeded");
            Err(mk(rusqlite::ffi::SQLITE_LOCKED))
        })
        .expect_err("exhausted retries fail");
        assert!(matches!(out, CronPersistenceError::Sqlite(_)) && locked == 4);

        let mut deadline_runs = 0u32;
        let deadline_err = retry_sqlite_busy_with_step::<(), _>(15, 5, Duration::ZERO, || {
            deadline_runs += 1;
            Err(mk(rusqlite::ffi::SQLITE_BUSY))
        })
        .expect_err("expired deadline stops retries");
        assert!(matches!(deadline_err, CronPersistenceError::Sqlite(_)) && deadline_runs == 1);

        let mut fatal_runs = 0u32;
        let fatal = retry_sqlite_busy_with_step::<(), _>(3, 0, Duration::from_secs(1), || {
            fatal_runs += 1;
            assert_eq!(fatal_runs, 1, "corrupt databases must not be retried");
            Err(mk(rusqlite::ffi::SQLITE_CORRUPT))
        })
        .expect_err("non-retryable fails immediately");
        assert!(matches!(fatal, CronPersistenceError::Sqlite(_)) && fatal_runs == 1);
    }

    #[test]
    fn link_count_check_handles_disappearing_sidecars_and_fails_closed() {
        let dir = tempdir().expect("create tempdir");
        let existing = dir.path().join("cron.db");
        fs::write(&existing, b"db").expect("write db");
        let vanished = dir.path().join("cron.db-wal");

        assert!(!path_is_missing(&existing).expect("existing check"));
        assert!(path_is_missing(&vanished).expect("vanished check"));
        check_link_count(&existing, Some(1), false, path_is_missing).expect("single link ok");
        assert_eq!(
            check_link_count(&existing, Some(2), true, path_is_missing)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            check_link_count(&vanished, None, false, path_is_missing)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        check_link_count(&vanished, None, true, path_is_missing)
            .expect("disappeared sidecar allowed");
        assert_eq!(
            check_link_count(&existing, None, true, path_is_missing)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn opens_only_precreated_files_without_following_links() {
        assert!(DB_FLAGS.contains(OpenFlags::SQLITE_OPEN_READ_WRITE));
        assert!(DB_FLAGS.contains(OpenFlags::SQLITE_OPEN_NO_MUTEX));
        assert!(DB_FLAGS.contains(OpenFlags::SQLITE_OPEN_NOFOLLOW));
        assert!(!DB_FLAGS.contains(OpenFlags::SQLITE_OPEN_CREATE));
        let invalid = probe_symlink_metadata(Path::new("bad\0name")).unwrap_err();
        assert_eq!(invalid.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_dangling_link_before_regular_file_checks() {
        let dir = tempdir().unwrap();
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink("missing", &link).unwrap();
        let meta = fs::symlink_metadata(&link).unwrap();
        let err = reject_symlink_or_reparse(&link, &meta).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn precreate_and_ancestor_helpers_handle_races_relative_and_invalid_paths() {
        let dir = tempdir().expect("create tempdir");
        let db = dir.path().join("raced.db");
        precreate_db_file(&db).expect("initial create");
        precreate_db_file(&db).expect("already-exists re-verify");
        let open_err = precreate_db_file(Path::new("bad\0name.db")).expect_err("nul path");
        assert_eq!(open_err.kind(), io::ErrorKind::InvalidInput);
        let probe_err = prepare_sqlite_path(Path::new("bad\0dir/cron.db")).expect_err("nul parent");
        assert_eq!(probe_err.kind(), io::ErrorKind::InvalidInput);
        let rel = Path::new("missing_relative_parent_w8/nested");
        check_ancestors(rel).expect("relative missing parent");
    }
}
