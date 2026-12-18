//! Pre-open filesystem hardening, WAL configuration, and bounded busy retry for
//! SQLite cron job persistence.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OpenFlags};

use super::CronPersistenceError;

const SQLITE_BUSY_TIMEOUT_MS: i64 = 5_000;
const SQLITE_INIT_MAX_RETRIES: u32 = 15;
const SQLITE_INIT_BACKOFF_STEP_MS: u64 = 5;
const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

const CRON_JOBS_SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS cron_jobs (
    id TEXT PRIMARY KEY,
    data TEXT NOT NULL
);";

#[cfg(target_vendor = "apple")]
const UNIX_O_NOFOLLOW: i32 = 0x0100;

#[cfg(any(target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
const UNIX_O_NOFOLLOW: i32 = 0x0100;

#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
const UNIX_O_NOFOLLOW: i32 = 0x8000;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "powerpc", target_arch = "powerpc64")
))]
const UNIX_O_NOFOLLOW: i32 = 0x8000;

#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
    ))
))]
const UNIX_O_NOFOLLOW: i32 = 0x0002_0000;

#[cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
    ))
))]
const UNIX_O_NOFOLLOW: i32 = 0;

/// Open a hardened SQLite connection at `db_path` in WAL mode with schema ready.
pub(super) fn open_hardened_connection(db_path: &Path) -> Result<Connection, CronPersistenceError> {
    prepare_sqlite_path(db_path).map_err(CronPersistenceError::Io)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(db_path, flags)?;
    configure_connection(&mut conn)?;
    Ok(conn)
}

/// Verify parent, sidecars, and database file before SQLite opens the path.
pub(super) fn prepare_sqlite_path(db_path: &Path) -> io::Result<()> {
    ensure_owner_only_parent(db_path)?;
    verify_sqlite_sidecars(db_path)?;
    verify_or_create_db_file(db_path)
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
pub(super) fn is_windows_reparse_point(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(any(unix, test))]
pub(super) fn validate_unix_file_mode(path: &Path, mode: u32) -> io::Result<()> {
    if mode & 0o077 != 0 {
        let perms = mode & 0o777;
        return Err(perm_denied(format!(
            "refusing overly permissive SQLite file {} (mode {perms:04o})",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(any(unix, test))]
pub(super) fn parse_proc_effective_uid(status: &str) -> Option<u32> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            return rest.split_whitespace().nth(1)?.parse::<u32>().ok();
        }
    }
    None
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

#[cfg(unix)]
fn current_effective_uid() -> Option<u32> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    parse_proc_effective_uid(&status)
}

fn reject_symlink_or_reparse(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    let blocked = {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || is_windows_reparse_point(meta.file_attributes())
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

pub(super) fn check_nearest_existing_ancestor(parent: &Path) -> io::Result<()> {
    for ancestor in parent.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        let Some(meta) = probe_symlink_metadata(ancestor)? else {
            continue;
        };
        return verify_existing_dir(ancestor, &meta);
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
    let Some(parent) = db_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    if let Some(meta) = probe_symlink_metadata(parent)? {
        return verify_existing_dir(parent, &meta);
    }
    check_nearest_existing_ancestor(parent)?;
    create_owner_only_dir(parent)?;
    let meta = fs::symlink_metadata(parent)?;
    verify_existing_dir(parent, &meta)
}

fn verify_existing_regular_file(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    reject_symlink_or_reparse(path, meta)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing non-regular SQLite path {}", path.display()),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        validate_unix_file_mode(path, meta.mode())?;
        if let Some(expected_uid) = current_effective_uid() {
            validate_unix_owner_uid(path, meta.uid(), expected_uid)?;
        }
    }
    Ok(())
}

pub(super) fn precreate_db_file(db_path: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(UNIX_O_NOFOLLOW);
    }
    match options.open(db_path) {
        Ok(_file) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            let meta = fs::symlink_metadata(db_path)?;
            verify_existing_regular_file(db_path, &meta)
        }
        Err(err) => Err(err),
    }
}

fn verify_or_create_db_file(db_path: &Path) -> io::Result<()> {
    if let Some(meta) = probe_symlink_metadata(db_path)? {
        return verify_existing_regular_file(db_path, &meta);
    }
    precreate_db_file(db_path)
}

fn verify_sqlite_sidecars(db_path: &Path) -> io::Result<()> {
    for sidecar in sqlite_sidecar_paths(db_path) {
        if let Some(meta) = probe_symlink_metadata(&sidecar)? {
            verify_existing_regular_file(&sidecar, &meta)?;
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
    retry_sqlite_busy_with_step(SQLITE_INIT_MAX_RETRIES, SQLITE_INIT_BACKOFF_STEP_MS, op)
}

pub(super) fn retry_sqlite_busy_with_step<T, F>(
    max_retries: u32,
    backoff_step_ms: u64,
    mut op: F,
) -> Result<T, CronPersistenceError>
where
    F: FnMut() -> rusqlite::Result<T>,
{
    let mut retries = 0u32;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(err) if retries < max_retries && is_transient_lock_error(&err) => {
                retries += 1;
                let delay = backoff_step_ms.saturating_mul(u64::from(retries));
                thread::sleep(Duration::from_millis(delay));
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
    retry_sqlite_busy(|| {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(CRON_JOBS_SCHEMA_SQL)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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
        let ok_status = "Uid:\t1000\t1001\t1000\n";
        assert_eq!(parse_proc_effective_uid(ok_status), Some(1001));
        assert_eq!(parse_proc_effective_uid("Name:\thermes\n"), None);
        assert_eq!(parse_proc_effective_uid("Uid:\t1000\n"), None);
        assert_eq!(parse_proc_effective_uid("Uid:\t1000\tbad\n"), None);
        assert!(validate_unix_owner_uid(path, 1001, 1001).is_ok());
        let uid_err = validate_unix_owner_uid(path, 0, 1001).expect_err("reject foreign uid");
        assert_eq!(uid_err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!is_windows_reparse_point(0x0080));
        assert!(is_windows_reparse_point(0x0400) && is_windows_reparse_point(0x0410));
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
        let out = retry_sqlite_busy_with_step::<(), _>(3, 0, || {
            locked += 1;
            Err(mk(rusqlite::ffi::SQLITE_LOCKED))
        })
        .expect_err("exhausted retries fail");
        assert!(matches!(out, CronPersistenceError::Sqlite(_)) && locked == 4);

        let mut fatal_runs = 0u32;
        let fatal = retry_sqlite_busy_with_step::<(), _>(3, 0, || {
            fatal_runs += 1;
            Err(mk(rusqlite::ffi::SQLITE_CORRUPT))
        })
        .expect_err("non-retryable fails immediately");
        assert!(matches!(fatal, CronPersistenceError::Sqlite(_)) && fatal_runs == 1);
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
        check_nearest_existing_ancestor(rel).expect("relative missing parent");
    }
}
