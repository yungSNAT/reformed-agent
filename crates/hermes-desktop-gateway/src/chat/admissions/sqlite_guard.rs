//! Pre-open filesystem, mode, symlink, sidecar, and lock hardening for `desktop_admissions.db`.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags};

/// Lock file held exclusively by the active desktop gateway for a Hermes home.
pub(super) const LOCK_FILE: &str = "desktop_admissions.lock";

/// Windows file attribute bit marking a reparse point (symlink, NTFS junction, mount point).
#[cfg(any(windows, test))]
pub(super) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// SQLite sidecar suffixes verified alongside the database file before open.
const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

/// Maximum bounded attempts for transient `SQLITE_BUSY` / `SQLITE_LOCKED` setup errors.
pub(super) const BUSY_RETRY_ATTEMPTS: usize = 5;

/// Base backoff in milliseconds between bounded `SQLITE_BUSY` retries.
const BUSY_RETRY_BASE_MS: u64 = 10;

/// Polling interval while waiting for a stopping gateway to release `desktop_admissions.lock`.
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Returns `true` when Windows `file_attributes` carries `FILE_ATTRIBUTE_REPARSE_POINT`.
#[cfg(any(windows, test))]
pub(super) const fn is_windows_reparse_attributes(file_attributes: u32) -> bool {
    file_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Classification of an existing Unix file mode (`st_mode & 0o7777`).
#[cfg(any(unix, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnixFileMode {
    /// Already owner-only (`mode & 0o7077 == 0`).
    OwnerOnly,
    /// Legacy owner-writable file with group/other read or exec bits: tighten to `0o600`.
    TightenReadWrite,
    /// Legacy owner-read-only file with group/other read or exec bits: tighten to `0o400`.
    TightenReadOnly,
}

/// Validates an existing Unix file mode for `desktop_admissions.{db,lock}` and SQLite sidecars.
///
/// Fails closed on special bits (`0o7000`) or any group/other write bit (`0o022`). Legacy
/// owner-writable-only modes (`0o644` / `0o444`) return a tightening action for the open fd.
#[cfg(any(unix, test))]
pub(super) fn classify_unix_file_mode(mode: u32) -> Result<UnixFileMode, String> {
    let perm = mode & 0o7777;
    if perm & 0o7022 != 0 {
        return Err(format!(
            "refusing insecure file permissions (mode {perm:04o}): group/other write or special bits set"
        ));
    }
    if perm & 0o077 == 0 {
        return Ok(UnixFileMode::OwnerOnly);
    }
    if perm & 0o200 != 0 {
        Ok(UnixFileMode::TightenReadWrite)
    } else {
        Ok(UnixFileMode::TightenReadOnly)
    }
}

/// Validates a Unix parent directory mode (`st_mode & 0o7777`), refusing group/other writes.
#[cfg(any(unix, test))]
pub(super) fn validate_unix_parent_mode(mode: u32) -> Result<(), String> {
    let perm = mode & 0o7777;
    if perm & 0o022 != 0 {
        return Err(format!(
            "refusing group- or world-writable parent directory (mode {perm:04o})"
        ));
    }
    Ok(())
}

/// Validates that a Unix inode UID matches the current effective UID.
#[cfg(any(unix, test))]
pub(super) fn validate_unix_owner(file_uid: u32, current_euid: u32) -> Result<(), String> {
    if file_uid != current_euid {
        return Err(format!(
            "refusing entry owned by uid {file_uid}, expected euid {current_euid}"
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn effective_uid() -> io::Result<u32> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata("/proc/self").map(|meta| meta.uid())
}

#[cfg(all(unix, not(target_os = "linux")))]
fn effective_uid() -> io::Result<u32> {
    let output = std::process::Command::new("/usr/bin/id")
        .arg("-u")
        .output()?;
    if !output.status.success() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "failed to determine effective uid: /usr/bin/id exited with {}",
                output.status
            ),
        ));
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|err| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("invalid /usr/bin/id output: {err}"),
        )
    })?;
    text.trim().parse().map_err(|err| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("invalid effective uid from /usr/bin/id: {err}"),
        )
    })
}

#[cfg(unix)]
fn enforce_unix_file_security(path: &Path, file: &File, meta: &Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    validate_unix_owner(meta.uid(), effective_uid()?).map_err(|msg| {
        io::Error::new(
            ErrorKind::PermissionDenied,
            format!("{}: {msg}", path.display()),
        )
    })?;
    let action = classify_unix_file_mode(meta.mode()).map_err(|msg| {
        io::Error::new(
            ErrorKind::PermissionDenied,
            format!("{}: {msg}", path.display()),
        )
    })?;
    match action {
        UnixFileMode::OwnerOnly => Ok(()),
        UnixFileMode::TightenReadWrite => {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
        }
        UnixFileMode::TightenReadOnly => {
            file.set_permissions(std::fs::Permissions::from_mode(0o400))
        }
    }
}

#[cfg(unix)]
fn verify_and_tighten_unix_path(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    verify_regular_metadata(path, &meta)?;
    enforce_unix_file_security(path, &file, &meta)
}

/// Returns the SQLite sidecar paths (`-wal`, `-shm`, `-journal`) for `db`.
pub(super) fn sidecar_paths(db: &Path) -> [PathBuf; 3] {
    SIDECAR_SUFFIXES.map(|suffix| {
        let mut os = db.as_os_str().to_os_string();
        os.push(suffix);
        PathBuf::from(os)
    })
}

fn is_link_or_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        is_windows_reparse_attributes(meta.file_attributes()) || meta.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn verify_parent_metadata(parent: &Path, meta: &Metadata) -> io::Result<()> {
    if is_link_or_reparse(meta) || !meta.is_dir() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!(
                "refusing non-directory or symlinked parent {}",
                parent.display()
            ),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        validate_unix_owner(meta.uid(), effective_uid()?)
            .and_then(|()| validate_unix_parent_mode(meta.mode()))
            .map_err(|msg| {
                io::Error::new(
                    ErrorKind::PermissionDenied,
                    format!("{}: {msg}", parent.display()),
                )
            })?;
    }
    Ok(())
}

fn verify_regular_metadata(path: &Path, meta: &Metadata) -> io::Result<()> {
    if is_link_or_reparse(meta) || !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("refusing symlink or non-regular file {}", path.display()),
        ));
    }
    Ok(())
}

fn validate_parent_dir(parent: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(parent)?;
    verify_parent_metadata(parent, &meta)
}

fn symlink_metadata_if_present(path: &Path) -> io::Result<Option<Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn verify_existing_regular(path: &Path, meta: &Metadata) -> io::Result<()> {
    verify_regular_metadata(path, meta)?;
    #[cfg(unix)]
    verify_and_tighten_unix_path(path)?;
    Ok(())
}

fn verify_optional_regular_file(path: &Path) -> io::Result<()> {
    let Some(meta) = symlink_metadata_if_present(path)? else {
        return Ok(());
    };
    verify_existing_regular(path, &meta)
}

fn verify_required_regular_file(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    verify_existing_regular(path, &meta)
}

/// Verifies every existing SQLite sidecar (`-wal`, `-shm`, `-journal`) for `db`.
pub(super) fn verify_sidecars(db: &Path) -> io::Result<()> {
    for sidecar in sidecar_paths(db) {
        verify_optional_regular_file(&sidecar)?;
    }
    Ok(())
}

fn create_new_owner_only(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        crate::attach::owner_only::create_new(path)
    }
    #[cfg(not(windows))]
    {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        options.open(path)
    }
}

/// Creates `path` owner-only if absent, or verifies an existing entry fail-closed.
pub(super) fn ensure_owner_only_file(path: &Path) -> io::Result<()> {
    match symlink_metadata_if_present(path)? {
        Some(meta) => verify_existing_regular(path, &meta),
        None => create_new_owner_only(path).map(drop),
    }
}

#[cfg(unix)]
pub(super) fn open_or_create_lock(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    verify_regular_metadata(path, &meta)?;
    enforce_unix_file_security(path, &file, &meta)?;
    Ok(file)
}

#[cfg(not(unix))]
pub(super) fn open_or_create_lock(path: &Path) -> io::Result<File> {
    let Some(meta) = symlink_metadata_if_present(path)? else {
        return create_new_owner_only(path);
    };
    verify_regular_metadata(path, &meta)?;
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    verify_regular_metadata(path, &file.metadata()?)?;
    Ok(file)
}

/// Validates `home` and sidecars, creates/opens the owner-only lock and database files, and
/// acquires an exclusive lock within `lock_wait`.
pub(super) fn claim_store(
    home: &Path,
    db_file: &str,
    lock_wait: Duration,
) -> Result<(PathBuf, File), String> {
    validate_parent_dir(home).map_err(|e| format!("cannot use {}: {e}", home.display()))?;
    let lock_path = home.join(LOCK_FILE);
    let db_path = home.join(db_file);
    verify_sidecars(&db_path)
        .map_err(|e| format!("cannot verify sidecars for {}: {e}", db_path.display()))?;
    let lock = open_or_create_lock(&lock_path)
        .map_err(|e| format!("cannot open {}: {e}", lock_path.display()))?;
    ensure_owner_only_file(&db_path)
        .map_err(|e| format!("cannot create {}: {e}", db_path.display()))?;
    acquire_exclusive_lock(&lock, &lock_path, lock_wait)?;
    Ok((db_path, lock))
}

fn acquire_exclusive_lock(lock: &File, path: &Path, lock_wait: Duration) -> Result<(), String> {
    let deadline = Instant::now() + lock_wait;
    while let Err(error) = lock.try_lock() {
        if Instant::now() >= deadline {
            return Err(format!("cannot lock {}: {error}", path.display()));
        }
        std::thread::sleep(LOCK_POLL_INTERVAL);
    }
    Ok(())
}

/// Verifies `home`, `<home>/<db_file>`, and SQLite sidecars before `forget()` opens SQLite.
///
/// Returns `Ok(None)` when `home` or `<home>/<db_file>` is absent (and no invalid sidecar is
/// planted), never following symlinks or Windows reparse points.
pub(super) fn prepare_forget(home: &Path, db_file: &str) -> io::Result<Option<PathBuf>> {
    let Some(home_meta) = symlink_metadata_if_present(home)? else {
        return Ok(None);
    };
    verify_parent_metadata(home, &home_meta)?;
    let db = home.join(db_file);
    let db_meta = symlink_metadata_if_present(&db)?;
    if let Some(meta) = &db_meta {
        verify_existing_regular(&db, meta)?;
    }
    verify_sidecars(&db)?;
    Ok(db_meta.map(|_| db))
}

fn cantopen(msg: String) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
        Some(msg),
    )
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidInput,
                format!("database path {} has no parent directory", path.display()),
            )
        })
}

/// Returns `true` for transient SQLite contention errors eligible for bounded retry.
pub(super) fn is_retryable_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(code.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Runs `op` with bounded exponential backoff on transient `SQLITE_BUSY` / `SQLITE_LOCKED`.
pub(super) fn retry_on_sqlite_busy<T>(
    max_attempts: usize,
    mut op: impl FnMut() -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let limit = max_attempts.max(1);
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if attempt < limit && is_retryable_sqlite_busy(&err) => {
                let delay_ms = BUSY_RETRY_BASE_MS.saturating_mul(1u64 << (attempt - 1).min(4));
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(err) => return Err(err),
        }
    }
}

fn verify_preopen_paths(db: &Path) -> io::Result<()> {
    let parent = parent_of(db)?;
    validate_parent_dir(parent)?;
    verify_required_regular_file(db)?;
    verify_sidecars(db)
}

fn configure_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "trusted_schema", "OFF")?;
    conn.pragma_update(None, "synchronous", "EXTRA")?;
    conn.pragma_update(None, "secure_delete", "ON")?;
    Ok(())
}

/// Verifies parent, database file, and sidecars before opening SQLite without `CREATE`/`URI`,
/// then applies `busy_timeout`, `trusted_schema = OFF`, `synchronous = EXTRA`, and
/// `secure_delete = ON`.
pub(super) fn open_guarded(db: &Path, busy_timeout: Duration) -> rusqlite::Result<Connection> {
    verify_preopen_paths(db).map_err(|err| cantopen(err.to_string()))?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags)?;
    conn.busy_timeout(busy_timeout)?;
    retry_on_sqlite_busy(BUSY_RETRY_ATTEMPTS, || configure_connection(&conn))?;
    Ok(conn)
}
