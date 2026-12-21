//! Cross-platform security and regression tests for `admissions::sqlite_guard`.

use std::path::Path;
use std::time::Duration;

use rusqlite::Connection;

#[cfg(unix)]
use super::sqlite_guard::effective_uid;
use super::sqlite_guard::{
    claim_store, classify_unix_file_mode, ensure_owner_only_file, open_guarded,
    open_or_create_lock, prepare_forget, sidecar_paths, validate_unix_owner,
    validate_unix_parent_mode, verify_sidecars, UnixFileMode, LOCK_FILE,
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
fn sidecar_paths_append_sqlite_suffixes() {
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

#[test]
fn claim_and_forget_refuse_invalid_parents_locks_and_dbs() {
    let base = tempfile::tempdir().expect("create tempdir");
    let missing_home = base.path().join("does-not-exist");
    assert!(Admissions::claim(&missing_home).is_err());
    assert_eq!(forget(&missing_home, "s-1"), Ok(()));

    let file_parent = base.path().join("not-a-dir");
    std::fs::write(&file_parent, b"x").expect("write file parent");
    let err = Admissions::claim(&file_parent)
        .err()
        .expect("file parent must fail claim");
    assert!(
        err.contains("refusing non-directory or symlinked parent"),
        "{err}"
    );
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
    // A gateway refused the lock creates nothing: the store is made only under the lock.
    std::fs::remove_file(&first.0).expect("remove store");
    let third = claim_store(home.path(), FILE, Duration::from_millis(20))
        .expect_err("contended lock must time out");
    assert!(third.contains("cannot lock"), "{third}");
    assert!(!first.0.exists(), "store created without the lock");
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
fn windows_ntfs_junctions_resolved_at_home_and_refused_at_lock_db_and_sidecars() {
    let target = tempfile::tempdir().expect("create target dir");
    let marker = target.path().join("sentinel.txt");
    std::fs::write(&marker, b"keep").expect("write sentinel");

    let parent_holder = tempfile::tempdir().expect("create parent holder");
    let parent_junction = parent_holder.path().join("linked-home");
    create_ntfs_junction(&parent_junction, target.path());
    // A junctioned home is judged by the folder it names; only an unresolved path is refused.
    assert_eq!(forget(&parent_junction, "s-1"), Ok(()), "no store yet");
    let store = Admissions::claim(&parent_junction).expect("claim through a junctioned home");
    store
        .with(|_| Ok(()))
        .expect("open through a junctioned home");
    drop(store);
    assert!(target.path().join(FILE).is_file());
    assert_eq!(forget(&parent_junction, "s-1"), Ok(()));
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
    // A linked home (a dotfiles or synced folder) is judged by the folder it names.
    assert_eq!(forget(&sym_parent, "s-1"), Ok(()), "no store yet");
    let store = Admissions::claim(&sym_parent).expect("claim through a linked home");
    store.with(|_| Ok(())).expect("open through a linked home");
    drop(store);
    assert!(target.path().join(FILE).is_file());
    assert_eq!(forget(&sym_parent, "s-1"), Ok(()));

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

    let ro_home = tempfile::tempdir().expect("create read-only home");
    let ro_db = ro_home.path().join(FILE);
    std::fs::write(&ro_db, b"").expect("create read-only store");
    std::fs::set_permissions(&ro_db, std::fs::Permissions::from_mode(0o444)).expect("chmod 0444");
    ensure_owner_only_file(&ro_db).expect("legacy read-only store tightens");
    let mode = std::fs::metadata(&ro_db)
        .expect("stat store")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o400);

    let ww_home = tempfile::tempdir().expect("create world-writable store home");
    let ww_db = ww_home.path().join(FILE);
    std::fs::write(&ww_db, b"").expect("create world-writable store");
    std::fs::set_permissions(&ww_db, std::fs::Permissions::from_mode(0o666)).expect("chmod 0666");
    let err = open_guarded(&ww_db, BUSY_TIMEOUT).expect_err("world-writable store must not open");
    assert!(
        err.to_string().contains("insecure file permissions"),
        "{err}"
    );
}

/// `hermes sessions delete` runs in a home the gateway would refuse when it holds no store, and
/// still opens no store there.
#[cfg(unix)]
#[test]
fn unix_forget_judges_the_home_only_when_a_store_exists() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir().expect("create shared home");
    std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o770))
        .expect("chmod home 0770");
    assert_eq!(forget(home.path(), "s-1"), Ok(()), "no store to open");
    assert!(
        Admissions::claim(home.path()).is_err(),
        "no store kept here"
    );
    assert!(!home.path().join(FILE).exists());
    std::fs::write(home.path().join(FILE), b"").expect("plant store");
    let err = forget(home.path(), "s-1").expect_err("store in a shared home is not opened");
    assert!(err.contains("writable parent directory"), "{err}");
}

#[cfg(unix)]
#[test]
fn unix_entries_of_another_owner_are_refused() {
    if effective_uid() == 0 {
        return; // root owns the system folder used here
    }
    // Some distributions ship `/usr/bin/env` as a link, so use the file it names.
    let root_file = std::fs::canonicalize("/usr/bin/env").expect("resolve /usr/bin/env");
    let err = ensure_owner_only_file(&root_file).expect_err("root-owned file");
    assert!(err.to_string().contains("owned by uid 0"), "{err}");
    let err = open_guarded(&root_file, BUSY_TIMEOUT).expect_err("root-owned parent");
    let parent = root_file.parent().expect("parent").display().to_string();
    assert!(
        err.to_string()
            .contains(&format!("{parent}: refusing entry owned by uid 0")),
        "{err}"
    );
}

/// The pre-open checks judge a path by its last part; SQLite itself refuses a link above it.
#[cfg(unix)]
#[test]
fn unix_open_guarded_refuses_a_path_through_a_link() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};

    let real = tempfile::tempdir().expect("create real folder");
    let home = real.path().join("home");
    std::fs::create_dir(&home).expect("create home");
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).expect("chmod home");
    ensure_owner_only_file(&home.join(FILE)).expect("create store");
    let holder = tempfile::tempdir().expect("create link holder");
    let link = holder.path().join("linked");
    symlink(real.path(), &link).expect("link folder");

    let err = open_guarded(&link.join("home").join(FILE), BUSY_TIMEOUT)
        .expect_err("a path through a link must be refused");
    assert!(
        matches!(&err, rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ErrorCode::CannotOpen),
        "{err}"
    );
    let resolved = std::fs::canonicalize(&home)
        .expect("resolve home")
        .join(FILE);
    open_guarded(&resolved, BUSY_TIMEOUT).expect("the resolved path opens");
}
