//! Cross-platform security and regression tests for `admissions::sqlite_guard`.

use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, ErrorCode};

use super::sqlite_guard::{
    claim_store, classify_unix_file_mode, ensure_owner_only_file, is_retryable_sqlite_busy,
    is_windows_reparse_attributes, open_guarded, open_or_create_lock, prepare_forget,
    retry_on_sqlite_busy, sidecar_paths, validate_unix_owner, validate_unix_parent_mode,
    verify_sidecars, UnixFileMode, FILE_ATTRIBUTE_REPARSE_POINT, LOCK_FILE,
};
use super::{forget, Admissions, BUSY_TIMEOUT, FILE};

#[test]
fn alter_table_non_duplicate_error_propagates() {
    let home = tempfile::tempdir().expect("create tempdir");
    let store = Admissions::claim(home.path()).expect("claim admissions store");
    let noop = |_: &Connection| Ok(());
    store.with(noop).expect("initialize schema");
    let conn = Connection::open(&store.db).expect("open admissions db");
    conn.execute("DROP TABLE desktop_admissions", [])
        .expect("drop admissions table");
    let extra_cols: String = (0..1998).map(|i| format!(", c{i} INTEGER")).collect();
    conn.execute(
        &format!("CREATE TABLE desktop_admissions (session_id TEXT, input_id TEXT{extra_cols})"),
        [],
    )
    .expect("create wide admissions table");
    drop(conn);
    let err = store.with(noop).expect_err("too many columns must fail");
    assert!(err.contains("too many columns"), "{err}");
}

#[test]
fn classify_unix_file_mode_covers_owner_only_legacy_and_rejected_bits() {
    for ok_mode in [0o600, 0o400, 0o100600, 0o100400] {
        assert_eq!(
            classify_unix_file_mode(ok_mode),
            Ok(UnixFileMode::OwnerOnly),
            "mode {ok_mode:o}"
        );
    }
    for rw_legacy in [0o644, 0o640, 0o604, 0o755] {
        assert_eq!(
            classify_unix_file_mode(rw_legacy),
            Ok(UnixFileMode::TightenReadWrite),
            "mode {rw_legacy:o}"
        );
    }
    for ro_legacy in [0o444, 0o440, 0o404] {
        assert_eq!(
            classify_unix_file_mode(ro_legacy),
            Ok(UnixFileMode::TightenReadOnly),
            "mode {ro_legacy:o}"
        );
    }
    for bad in [
        0o660, 0o664, 0o666, 0o620, 0o602, 0o777, 0o4600, 0o2600, 0o1600,
    ] {
        let err = classify_unix_file_mode(bad).expect_err("permissive/special mode must fail");
        assert!(
            err.contains("insecure file permissions"),
            "mode {bad:o}: {err}"
        );
    }
}

#[test]
fn validate_unix_parent_mode_and_owner_checks() {
    for ok_dir in [0o700, 0o755, 0o040700] {
        assert!(
            validate_unix_parent_mode(ok_dir).is_ok(),
            "parent mode {ok_dir:o}"
        );
    }
    for bad_dir in [0o770, 0o775, 0o777, 0o720, 0o702] {
        let err = validate_unix_parent_mode(bad_dir).expect_err("writable parent must fail");
        assert!(
            err.contains("writable parent directory"),
            "mode {bad_dir:o}: {err}"
        );
    }
    assert!(validate_unix_owner(1000, 1000).is_ok());
    let err = validate_unix_owner(0, 1000).expect_err("mismatched uid must fail");
    assert!(err.contains("expected euid 1000"), "{err}");
}

#[test]
fn windows_reparse_attribute_mask_and_sidecar_paths() {
    assert!(!is_windows_reparse_attributes(0));
    assert!(!is_windows_reparse_attributes(0x0020));
    assert!(is_windows_reparse_attributes(FILE_ATTRIBUTE_REPARSE_POINT));
    assert!(is_windows_reparse_attributes(
        0x0010 | FILE_ATTRIBUTE_REPARSE_POINT
    ));

    let sidecars = sidecar_paths(Path::new("desktop_admissions.db"));
    assert_eq!(
        sidecars,
        [
            Path::new("desktop_admissions.db-wal").to_path_buf(),
            Path::new("desktop_admissions.db-shm").to_path_buf(),
            Path::new("desktop_admissions.db-journal").to_path_buf(),
        ]
    );
}

#[test]
fn open_guarded_sets_pragmas_and_rejects_missing_or_parentless_db() {
    let home = tempfile::tempdir().expect("create tempdir");
    let store = Admissions::claim(home.path()).expect("claim store");
    let (trusted, sync, secure_del) = store
        .with(|db| {
            let trusted: i64 = db.pragma_query_value(None, "trusted_schema", |r| r.get(0))?;
            let sync: i64 = db.pragma_query_value(None, "synchronous", |r| r.get(0))?;
            let secure_del: i64 = db.pragma_query_value(None, "secure_delete", |r| r.get(0))?;
            Ok((trusted, sync, secure_del))
        })
        .expect("query connection pragmas");
    assert_eq!((trusted, sync, secure_del), (0, 3, 1));

    let no_parent =
        open_guarded(Path::new(FILE), BUSY_TIMEOUT).expect_err("parentless path must be refused");
    assert!(
        no_parent.to_string().contains("no parent directory"),
        "{no_parent}"
    );

    let empty = tempfile::tempdir().expect("create empty tempdir");
    let missing_db = empty.path().join(FILE);
    let err = open_guarded(&missing_db, BUSY_TIMEOUT).expect_err("missing db must not be created");
    assert!(
        !missing_db.exists(),
        "open_guarded must not create missing db: {err}"
    );
}

fn sqlite_code_err(code: std::ffi::c_int) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None)
}

#[test]
fn is_retryable_sqlite_busy_classifies_error_codes() {
    assert!(is_retryable_sqlite_busy(&sqlite_code_err(
        rusqlite::ffi::SQLITE_BUSY
    )));
    assert!(is_retryable_sqlite_busy(&sqlite_code_err(
        rusqlite::ffi::SQLITE_LOCKED
    )));
    assert!(!is_retryable_sqlite_busy(&sqlite_code_err(
        rusqlite::ffi::SQLITE_CONSTRAINT
    )));
    assert!(!is_retryable_sqlite_busy(&rusqlite::Error::InvalidQuery));
}

#[test]
fn retry_on_sqlite_busy_retries_transient_errors_and_stops_on_fatal() {
    let mut tries = 0usize;
    let value = retry_on_sqlite_busy(4, || {
        tries += 1;
        match tries {
            1 => Err(sqlite_code_err(rusqlite::ffi::SQLITE_BUSY)),
            2 => Err(sqlite_code_err(rusqlite::ffi::SQLITE_LOCKED)),
            _ => Ok(42usize),
        }
    })
    .expect("transient busy errors should succeed on retry");
    assert_eq!((tries, value), (3, 42));

    let mut exhausted = 0usize;
    let err = retry_on_sqlite_busy(2, || -> rusqlite::Result<()> {
        exhausted += 1;
        Err(sqlite_code_err(rusqlite::ffi::SQLITE_BUSY))
    })
    .expect_err("exhausted retries must return error");
    assert_eq!(exhausted, 2);
    assert!(matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _) if code.code == ErrorCode::DatabaseBusy
    ));

    let mut fatal_tries = 0usize;
    let fatal = retry_on_sqlite_busy(3, || -> rusqlite::Result<()> {
        fatal_tries += 1;
        Err(rusqlite::Error::InvalidQuery)
    })
    .expect_err("non-busy error must not retry");
    assert_eq!(fatal_tries, 1);
    assert!(matches!(fatal, rusqlite::Error::InvalidQuery));
}

#[test]
fn claim_and_forget_refuse_invalid_parents_locks_and_dbs() {
    let base = tempfile::tempdir().expect("create tempdir");
    let missing_home = base.path().join("does-not-exist");
    assert!(Admissions::claim(&missing_home).is_err());
    assert_eq!(forget(&missing_home, "s-1"), Ok(()));

    let file_parent = base.path().join("not-a-dir");
    std::fs::write(&file_parent, b"x").expect("write file parent");
    assert!(Admissions::claim(&file_parent).is_err());
    let err = forget(&file_parent, "s-1").expect_err("file parent must fail forget");
    assert!(
        err.starts_with("the session's desktop prompts were not removed"),
        "{err}"
    );

    let lock_dir_home = tempfile::tempdir().expect("create lock_dir_home");
    std::fs::create_dir(lock_dir_home.path().join(LOCK_FILE)).expect("mkdir lock");
    assert!(Admissions::claim(lock_dir_home.path()).is_err());

    let db_dir_home = tempfile::tempdir().expect("create db_dir_home");
    std::fs::create_dir(db_dir_home.path().join(FILE)).expect("mkdir db");
    assert!(Admissions::claim(db_dir_home.path()).is_err());
    assert!(forget(db_dir_home.path(), "s-1").is_err());
}

#[test]
fn directory_sidecars_refused_and_regular_sidecar_allowed() {
    for suffix in ["-wal", "-shm", "-journal"] {
        let home = tempfile::tempdir().expect("create sidecar home");
        let sidecar = home.path().join(format!("{FILE}{suffix}"));
        std::fs::create_dir(&sidecar).expect("mkdir sidecar");
        assert!(Admissions::claim(home.path()).is_err(), "claim {suffix}");
        assert!(
            forget(home.path(), "s-1").is_err(),
            "forget absent db {suffix}"
        );

        let populated = tempfile::tempdir().expect("create populated home");
        let store = Admissions::claim(populated.path()).expect("claim valid store");
        store.with(|_| Ok(())).expect("init store");
        let planted = populated.path().join(format!("{FILE}{suffix}"));
        std::fs::create_dir(&planted).expect("plant dir sidecar");
        assert!(store.with(|_| Ok(())).is_err(), "open {suffix}");
        drop(store);
        assert!(forget(populated.path(), "s-1").is_err(), "forget {suffix}");
    }

    let valid = tempfile::tempdir().expect("create valid sidecar home");
    let db = valid.path().join(FILE);
    std::fs::write(valid.path().join(format!("{FILE}-journal")), b"").expect("write journal");
    verify_sidecars(&db).expect("regular sidecar file should pass");
}

#[test]
fn invalid_nul_paths_fail_closed_across_guard_helpers() {
    let home = tempfile::tempdir().expect("create tempdir");
    let nul_path = Path::new("invalid\0entry");
    assert!(verify_sidecars(nul_path).is_err());
    assert!(ensure_owner_only_file(nul_path).is_err());
    assert!(open_or_create_lock(nul_path).is_err());
    assert!(prepare_forget(nul_path, FILE).is_err());
    assert!(prepare_forget(home.path(), "invalid\0db").is_err());
}

#[test]
fn forget_handles_absent_db_valid_store_and_legacy_schema() {
    let empty = tempfile::tempdir().expect("create empty home");
    assert_eq!(forget(empty.path(), "s-1"), Ok(()));

    let home = tempfile::tempdir().expect("create active home");
    let store = Admissions::claim(home.path()).expect("claim store");
    store
        .with(|db| {
            db.execute(
                "INSERT INTO desktop_session_defaults \
                 (session_id, model, reasoning_effort, settings_revision, updated_at) \
                 VALUES ('s-1', 'local:m', NULL, 1, 0)",
                [],
            )?;
            Ok(())
        })
        .expect("insert defaults row");
    drop(store);
    assert_eq!(forget(home.path(), "s-1"), Ok(()));

    let legacy = tempfile::tempdir().expect("create legacy home");
    let legacy_db = legacy.path().join(FILE);
    ensure_owner_only_file(&legacy_db).expect("create owner-only legacy db");
    let conn = Connection::open(&legacy_db).expect("open legacy db");
    conn.execute_batch("CREATE TABLE desktop_admissions (session_id TEXT NOT NULL);")
        .expect("create legacy table");
    drop(conn);
    assert_eq!(forget(legacy.path(), "s-1"), Ok(()));
}

#[test]
fn claim_store_times_out_when_locked_and_refuses_readonly_lock() {
    let home = tempfile::tempdir().expect("create locked home");
    let first = claim_store(home.path(), FILE, Duration::from_millis(20)).expect("first claim");
    let second = claim_store(home.path(), FILE, Duration::from_millis(20))
        .expect_err("contended lock must time out");
    assert!(second.contains("cannot lock"), "{second}");
    drop(first);

    #[cfg(windows)]
    {
        let ro_home = tempfile::tempdir().expect("create readonly lock home");
        let lock_path = ro_home.path().join(LOCK_FILE);
        std::fs::write(&lock_path, b"").expect("create lock");
        let orig = std::fs::metadata(&lock_path)
            .expect("lock metadata")
            .permissions();
        let mut ro = orig.clone();
        ro.set_readonly(true);
        std::fs::set_permissions(&lock_path, ro).expect("mark lock readonly");
        let err = claim_store(ro_home.path(), FILE, Duration::from_millis(20))
            .expect_err("readonly lock must fail");
        std::fs::set_permissions(&lock_path, orig).expect("restore lock permissions");
        assert!(err.contains("cannot open"), "{err}");
    }
}

#[cfg(windows)]
fn create_ntfs_junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("run mklink /J");
    assert!(status.success(), "mklink /J failed: {status}");
}

#[cfg(windows)]
#[test]
fn windows_ntfs_junctions_refused_on_parent_lock_db_and_sidecars() {
    let target = tempfile::tempdir().expect("create target dir");
    let marker = target.path().join("sentinel.txt");
    std::fs::write(&marker, b"keep").expect("write sentinel");

    let parent_holder = tempfile::tempdir().expect("create parent holder");
    let parent_junction = parent_holder.path().join("linked-home");
    create_ntfs_junction(&parent_junction, target.path());
    assert!(Admissions::claim(&parent_junction).is_err());
    assert!(forget(&parent_junction, "s-1").is_err());
    assert!(open_guarded(&parent_junction.join(FILE), BUSY_TIMEOUT).is_err());

    let lock_home = tempfile::tempdir().expect("create lock junction home");
    create_ntfs_junction(&lock_home.path().join(LOCK_FILE), target.path());
    assert!(Admissions::claim(lock_home.path()).is_err());

    let db_home = tempfile::tempdir().expect("create db junction home");
    create_ntfs_junction(&db_home.path().join(FILE), target.path());
    assert!(Admissions::claim(db_home.path()).is_err());
    assert!(forget(db_home.path(), "s-1").is_err());
    assert!(open_guarded(&db_home.path().join(FILE), BUSY_TIMEOUT).is_err());

    for suffix in ["-wal", "-shm", "-journal"] {
        let sidecar_home = tempfile::tempdir().expect("create sidecar junction home");
        create_ntfs_junction(
            &sidecar_home.path().join(format!("{FILE}{suffix}")),
            target.path(),
        );
        assert!(Admissions::claim(sidecar_home.path()).is_err(), "{suffix}");
        assert!(forget(sidecar_home.path(), "s-1").is_err(), "{suffix}");
    }
    assert_eq!(std::fs::read(&marker).expect("read sentinel"), b"keep");
}

#[cfg(unix)]
#[test]
fn unix_symlinks_and_owner_only_modes_enforced() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    let target = tempfile::tempdir().expect("create target dir");
    let secret = target.path().join("outside.db");
    std::fs::write(&secret, b"keep").expect("write outside file");

    let live_home = tempfile::tempdir().expect("create live home");
    let store = Admissions::claim(live_home.path()).expect("claim store");
    for name in [FILE, LOCK_FILE] {
        let mode = std::fs::metadata(live_home.path().join(name))
            .expect("stat store file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
    drop(store);

    let sym_parent_holder = tempfile::tempdir().expect("create sym parent holder");
    let sym_parent = sym_parent_holder.path().join("linked-home");
    symlink(target.path(), &sym_parent).expect("symlink parent");
    assert!(Admissions::claim(&sym_parent).is_err());
    assert!(forget(&sym_parent, "s-1").is_err());

    let dangling_target = target.path().join("must-not-be-created");
    for name in [
        LOCK_FILE,
        FILE,
        "desktop_admissions.db-wal",
        "desktop_admissions.db-shm",
        "desktop_admissions.db-journal",
    ] {
        let sym_home = tempfile::tempdir().expect("create sym home");
        symlink(&dangling_target, sym_home.path().join(name)).expect("symlink entry");
        assert!(Admissions::claim(sym_home.path()).is_err(), "claim {name}");
        if name != LOCK_FILE {
            assert!(forget(sym_home.path(), "s-1").is_err(), "forget {name}");
        }
        assert!(
            !dangling_target.exists(),
            "dangling target created for {name}"
        );
    }
    assert_eq!(std::fs::read(&secret).expect("read outside"), b"keep");
}

#[cfg(unix)]
#[test]
fn unix_live_symlinks_fifos_and_legacy_file_tightening() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    let target = tempfile::tempdir().expect("create target dir");
    let outside = target.path().join("target.db");
    std::fs::write(&outside, b"keep-live").expect("write target db");

    let live_sym_home = tempfile::tempdir().expect("create live sym home");
    symlink(&outside, live_sym_home.path().join(FILE)).expect("live symlink db");
    assert!(Admissions::claim(live_sym_home.path()).is_err());
    assert!(forget(live_sym_home.path(), "s-1").is_err());
    assert_eq!(std::fs::read(&outside).expect("read target"), b"keep-live");

    let fifo_home = tempfile::tempdir().expect("create fifo home");
    let fifo_path = fifo_home.path().join(LOCK_FILE);
    let c_path = CString::new(fifo_path.as_os_str().as_bytes()).expect("cstring fifo path");
    // SAFETY: `c_path` is NUL-terminated and valid for the duration of `mkfifo`.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    assert!(Admissions::claim(fifo_home.path()).is_err());

    let legacy_home = tempfile::tempdir().expect("create legacy home");
    drop(std::fs::File::create(legacy_home.path().join(LOCK_FILE)).expect("create legacy lock"));
    drop(std::fs::File::create(legacy_home.path().join(FILE)).expect("create legacy db"));
    let store = Admissions::claim(legacy_home.path()).expect("legacy owner file tightens");
    for name in [LOCK_FILE, FILE] {
        let mode = std::fs::metadata(legacy_home.path().join(name))
            .expect("stat tightened file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
    drop(store);
}
