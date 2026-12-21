use super::*;

#[tokio::test]
async fn unversioned_database_reports_the_reason_on_first_search() {
    let root = home(None, 0);
    let own = json!({"results": [{"session_id": "mine"}], "count": 1});
    let result = search(own, root.path(), Some("croft"), 5).await;
    assert_eq!(result["results"][0]["session_id"], "mine");
    assert!(result["attached_home_error"]
        .as_str()
        .unwrap()
        .starts_with("state.db: no Hermes schema"));
}

#[tokio::test]
async fn temporary_journal_failure_allows_a_later_search() {
    let home = home(Some(35), 0);
    let wal = home.path().join("state.db-wal");
    fs::write(&wal, b"pending").unwrap();
    let own = json!({"results":[{"session_id":"mine"}],"count":1});
    let backend = with_attached_sessions(Arc::new(Own(own)), Some(home.path().into()));
    let find = || backend.search(Some("croft"), None, 5, None);
    let first = payload(&find().await.unwrap()).unwrap();
    assert_eq!(first["results"][0]["session_id"], "mine");
    assert!(first["attached_home_error"]
        .as_str()
        .unwrap()
        .contains("state.db-wal"));

    fs::remove_file(&wal).unwrap();
    let (left, right) = tokio::join!(find(), find());
    for text in [left, right] {
        let recovered = payload(&text.unwrap()).unwrap();
        assert_eq!(recovered["count"], 3, "{recovered}");
        assert!(recovered.get("attached_home_error").is_none());
    }
    fs::write(&wal, b"pending").unwrap();
    assert_eq!(payload(&find().await.unwrap()).unwrap()["count"], 3);
}

#[test]
fn windows_forward_slashes_use_the_same_database_path() {
    assert_eq!(
        windows_uri_path("C:/work/home/state.db").unwrap(),
        "/C:/work/home/state.db"
    );
}

#[test]
fn imported_database_disables_schema_trust_and_enables_defensive_mode() {
    use rusqlite::config::DbConfig;

    let dir = home(Some(35), 0);
    let db = dir.path().canonicalize().unwrap().join("state.db");
    let conn = open_state_db(&db).unwrap();
    assert!(conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE).unwrap());
    assert!(!conn
        .db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA)
        .unwrap());
}

#[test]
fn sidecars_are_checked_before_an_immutable_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().canonicalize().unwrap().join("state.db");
    state_db(&db, Some(35), 0);
    let side = |suffix: &str| dir.path().join(format!("state.db{suffix}"));
    fs::write(side("-wal"), b"").unwrap();
    fs::write(side("-shm"), b"").unwrap();
    assert!(open_state_db(&db).is_ok());
    fs::write(side("-wal"), b"pending").unwrap();
    assert!(open_state_db(&db).unwrap_err().contains("state.db-wal"));
    fs::remove_file(side("-wal")).unwrap();
    fs::write(side("-journal"), b"pending").unwrap();
    assert!(open_state_db(&db).unwrap_err().contains("state.db-journal"));
    fs::remove_file(side("-journal")).unwrap();
    fs::remove_file(side("-shm")).unwrap();
    fs::create_dir(side("-shm")).unwrap();
    assert!(open_state_db(&db).unwrap_err().contains("special file"));
    fs::remove_dir(side("-shm")).unwrap();
    fs::write(&db, b"not a database").unwrap();
    let error = open_attached_state_db(&db).unwrap_err();
    assert!(error.starts_with("could not be read"), "{error}");
    let error = open_state_db(&dir.path().join("absent.db")).unwrap_err();
    assert!(error.starts_with("could not be read"), "{error}");

    assert!(state_db_failure(&rusqlite::Error::InvalidQuery).ends_with("database"));
    assert!(state_db_failure(&rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(1),
        None
    ))
    .contains('('));
    #[cfg(unix)]
    let uri = immutable_uri(Path::new("/tmp/my db#1/state.db")).unwrap();
    #[cfg(windows)]
    let uri = immutable_uri(Path::new(r"C:\tmp\my db#1\state.db")).unwrap();
    assert!(uri.contains("%20") && uri.contains("%23"), "{uri}");
    assert!(uri.ends_with("?mode=ro&immutable=1"), "{uri}");
    #[cfg(windows)]
    assert!(immutable_uri(Path::new(r"\\server\share\state.db"))
        .unwrap_err()
        .contains("local drive"));
}

#[test]
fn only_a_pinned_schema_version_opens() {
    let missing = tempfile::tempdir().unwrap();
    assert_eq!(
        open_attached_state_db(&missing.path().join("state.db")).unwrap_err(),
        "not in the attached home"
    );
    let pinned = home(Some(35), 0);
    assert!(open_attached_state_db(&pinned.path().join("state.db")).is_ok());
    let newer = home(Some(36), 0);
    let error = open_attached_state_db(&newer.path().join("state.db")).unwrap_err();
    assert_eq!(
        error,
        "schema version 36 found; this build reads version 35 only"
    );
    let stamped = home(Some(35), 7);
    let error = open_attached_state_db(&stamped.path().join("state.db")).unwrap_err();
    assert!(error.starts_with("its user_version is 7"), "{error}");
    let unversioned = home(None, 0);
    let error = open_attached_state_db(&unversioned.path().join("state.db")).unwrap_err();
    assert!(
        error.starts_with("no Hermes schema version found;"),
        "{error}"
    );
}

#[test]
fn windows_sqlite_paths_require_an_absolute_local_drive() {
    assert_eq!(windows_uri_path(r"c:\").unwrap(), "/c:/");
    assert_eq!(
        windows_uri_path(r"\\?\Z:\home folder\state.db").unwrap(),
        "/Z:/home folder/state.db"
    );
    for path in [
        "",
        "C:",
        "C:state.db",
        r"0:\state.db",
        r"\state.db",
        r"\\server\share\state.db",
    ] {
        assert!(
            windows_uri_path(path).unwrap_err().contains("local drive"),
            "{path}"
        );
    }
}

#[test]
fn an_unreadable_sidecar_is_not_reported_as_absent() {
    // A NUL is invalid on every supported platform. A child of a file
    // reports NotFound on Windows, which is a valid absent sidecar.
    assert!(check_sidecars(Path::new("bad\0name/state.db")).is_err());
}

#[test]
fn session_copy_refuses_a_temporary_folder_inside_the_attachment() {
    let source = home(None, 0);
    let db = source.path().join("state.db");
    let temp = source.path().join("temp");
    fs::create_dir(&temp).unwrap();
    assert!(copy_state_db_in(&db, &temp, None).is_err());
    assert!(copy_state_db_in(&db, source.path(), None).is_err());
    let outside = tempfile::tempdir().unwrap();
    assert!(copy_state_db_in(&db, outside.path(), Some(&temp)).is_err());
    assert!(copy_state_db_in(&db, outside.path(), Some(outside.path())).is_ok());
    #[cfg(unix)]
    {
        let alias = outside.path().join("alias");
        std::os::unix::fs::symlink(&temp, &alias).unwrap();
        assert!(copy_state_db_in(&db, &alias, None).is_err());
        assert!(copy_state_db_in(&db, outside.path(), Some(&alias)).is_err());
    }
}

#[cfg(unix)]
#[test]
fn session_copy_is_private_even_before_schema_validation() {
    use std::os::unix::fs::PermissionsExt;

    let source = home(None, 0);
    let db = source.path().join("state.db");
    let copy = copy_nofollow_state_db(&db).unwrap();
    let copied = copy.path().join("state.db");
    for path in [copy.path(), copied.as_path()] {
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    assert_eq!(fs::read(&copied).unwrap(), fs::read(db).unwrap());
    drop(copy);
    assert!(!copied.exists());
}

#[cfg(unix)]
#[test]
fn session_copy_refuses_a_fifo_without_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    assert!(std::process::Command::new("mkfifo")
        .arg(&db)
        .status()
        .unwrap()
        .success());
    assert!(copy_nofollow_state_db(&db).is_err());
}

#[cfg(unix)]
#[test]
fn symlinked_state_db_is_refused() {
    let outside = home(Some(35), 0);
    let attached = tempfile::tempdir().unwrap();
    let link = attached.path().canonicalize().unwrap().join("state.db");
    std::os::unix::fs::symlink(outside.path().join("state.db"), &link).unwrap();
    assert!(open_state_db(&link).is_err());
    let err = open_attached_state_db(&link).unwrap_err();
    assert_eq!(err, "not in the attached home");
}
