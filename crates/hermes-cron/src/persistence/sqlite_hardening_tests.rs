// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
    let ok = retry_sqlite_busy_with_step(
        SQLITE_INIT_MAX_RETRIES,
        SQLITE_INIT_BACKOFF_STEP_MS,
        SQLITE_INIT_MAX_WAIT,
        |remaining| {
            assert!(!remaining.is_zero());
            tries += 1;
            if tries == 1 {
                Err(mk(rusqlite::ffi::SQLITE_BUSY))
            } else {
                Ok(7usize)
            }
        },
    )
    .expect("transient busy recovers");
    assert_eq!((ok, tries), (7, 2));

    let mut locked = 0u32;
    let out = retry_sqlite_busy_with_step::<(), _>(3, 0, Duration::from_secs(1), |_| {
        locked += 1;
        assert!(locked <= 4, "retry budget exceeded");
        Err(mk(rusqlite::ffi::SQLITE_LOCKED))
    })
    .expect_err("exhausted retries fail");
    assert!(matches!(out, CronPersistenceError::Sqlite(_)) && locked == 4);

    let mut deadline_runs = 0u32;
    let deadline_err = retry_sqlite_busy_with_step::<(), _>(15, 5, Duration::ZERO, |rem| {
        assert_eq!(rem, Duration::ZERO);
        deadline_runs += 1;
        Err(mk(rusqlite::ffi::SQLITE_BUSY))
    })
    .expect_err("expired deadline stops retries");
    assert!(matches!(deadline_err, CronPersistenceError::Sqlite(_)) && deadline_runs == 1);

    let mut post_sleep_runs = 0u32;
    let post_sleep_err =
        retry_sqlite_busy_with_step::<(), _>(15, 30, Duration::from_millis(20), |_| {
            post_sleep_runs += 1;
            Err(mk(rusqlite::ffi::SQLITE_BUSY))
        })
        .expect_err("sleeping past the budget must not launch another attempt");
    assert!(matches!(post_sleep_err, CronPersistenceError::Sqlite(_)) && post_sleep_runs == 1);

    let mut fatal_runs = 0u32;
    let fatal = retry_sqlite_busy_with_step::<(), _>(3, 0, Duration::from_secs(1), |_| {
        fatal_runs += 1;
        assert_eq!(fatal_runs, 1, "corrupt databases must not be retried");
        Err(mk(rusqlite::ffi::SQLITE_CORRUPT))
    })
    .expect_err("non-retryable fails immediately");
    assert!(matches!(fatal, CronPersistenceError::Sqlite(_)) && fatal_runs == 1);
}

#[test]
fn locked_database_init_respects_budget_and_restores_busy_timeout() {
    assert_eq!(attempt_busy_timeout_ms(Duration::ZERO), 0);
    assert_eq!(attempt_busy_timeout_ms(Duration::from_millis(250)), 250);
    assert_eq!(
        attempt_busy_timeout_ms(Duration::from_secs(10)),
        SQLITE_BUSY_TIMEOUT_MS
    );

    let dir = tempdir().expect("create tempdir");
    let db = dir.path().join("locked.db");
    let locker = Connection::open(&db).expect("open locker");
    locker
        .execute_batch("CREATE TABLE IF NOT EXISTS hold (id INTEGER); BEGIN EXCLUSIVE;")
        .expect("acquire exclusive lock");

    let mut contender = Connection::open(&db).expect("open contender");
    let started = Instant::now();
    let err = configure_connection_with_wait(&mut contender, Duration::from_millis(120))
        .expect_err("exclusive lock must time out within init budget");
    let elapsed = started.elapsed();
    assert!(matches!(err, CronPersistenceError::Sqlite(_)));
    assert!(
        elapsed < Duration::from_millis(2_000),
        "init waited {elapsed:?}, exceeding bounded busy timeout"
    );

    locker.execute_batch("COMMIT;").expect("release lock");
    drop(locker);

    configure_connection(&mut contender).expect("configure after lock release");
    let timeout_ms: i64 = contender
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .expect("read busy_timeout");
    assert_eq!(timeout_ms, SQLITE_BUSY_TIMEOUT_MS);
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
    check_link_count(&vanished, None, true, path_is_missing).expect("disappeared sidecar allowed");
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
