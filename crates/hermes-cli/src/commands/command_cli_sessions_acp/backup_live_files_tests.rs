// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn a_directory_is_not_a_gateway_pid_file() {
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("gateway.pid")).unwrap();
    assert!(!gateway_owns(home.path()));
    assert!(!is_database_file(home.path()).unwrap());
}

#[cfg(unix)]
#[test]
fn a_gateway_marker_that_cannot_be_inspected_blocks_import() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("file");
    std::fs::write(&home, b"").unwrap();
    assert_eq!(
        std::fs::symlink_metadata(home.join("gateway.pid"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::NotADirectory
    );
    assert!(gateway_owns(&home));
    assert_eq!(
        is_database_file(&home.join("data")).unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
}

#[test]
fn an_inactive_persistent_journal_does_not_block_backup_or_restore() {
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("notes.db");
    let journal = home.path().join("notes.db-journal");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=PERSIST; CREATE TABLE notes(x); INSERT INTO notes VALUES (42);",
    )
    .unwrap();
    drop(conn);
    assert!(journal.metadata().unwrap().len() > 0);
    assert!(is_side_file(&journal).unwrap());
    settle_database(&db).unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    append_home(&mut tar, home.path()).unwrap();
    let data = tar.into_inner().unwrap();
    let mut archive = tar::Archive::new(&data[..]);
    let names: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().into_owned())
        .collect();
    assert!(names.contains(&Path::new("hermes/notes.db").to_owned()));
    assert!(!names.contains(&Path::new("hermes/notes.db-journal").to_owned()));
    std::fs::write(&journal, b"").unwrap();
    settle_database(&db).unwrap();
    std::fs::write(&journal, [1; 28]).unwrap();
    assert!(settle_database(&db).is_err());
}

#[test]
fn backup_includes_a_read_only_database() {
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("notes.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE notes(x); INSERT INTO notes VALUES (42);")
        .unwrap();
    let original = db.metadata().unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(&db, read_only).unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    append_file(&mut tar, Path::new("notes.db"), &db).unwrap();
    std::fs::set_permissions(&db, original).unwrap();
    let data = tar.into_inner().unwrap();
    let copy = home.path().join("copy");
    tar::Archive::new(&data[..]).unpack(&copy).unwrap();
    let conn = Connection::open(copy.join("notes.db")).unwrap();
    assert_eq!(
        conn.query_row("SELECT x FROM notes", [], |row| row.get::<_, i32>(0))
            .unwrap(),
        42
    );
}

#[test]
fn sqlite_recovery_headers_need_their_format_and_size() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("candidate");
    let mut wal = [0x37, 0x7f, 0x06, 0x83, 0, 0, 0, 0];
    wal[4..].copy_from_slice(&3_007_000_u32.to_be_bytes());
    let mut shm = [0; 8];
    shm[..4].copy_from_slice(&3_007_000_u32.to_ne_bytes());
    let journal = [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7];
    for (suffix, mut bytes, size) in [
        ("-wal", wal, 32),
        ("-shm", shm, 32_768),
        ("-journal", journal, 28),
    ] {
        std::fs::write(&file, bytes).unwrap();
        let valid = |len| recovery_header(file.as_os_str(), suffix, len).unwrap();
        assert!(valid(size));
        assert!(!valid(size - 1));
        bytes[0] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        assert!(!valid(size));
    }
}

#[test]
fn ambiguous_database_siblings_stop_backup_and_import_without_changing_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("notes.db");
    Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE n(x)")
        .unwrap();
    for suffix in SIDE_SUFFIXES {
        let sibling = dir.path().join(format!("notes.db{suffix}"));
        std::fs::write(&sibling, b"ordinary notes").unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        assert!(append_home(&mut tar, dir.path()).is_err());
        assert!(settle_database(&db).is_err());
        assert_eq!(std::fs::read(&sibling).unwrap(), b"ordinary notes");
        std::fs::remove_file(sibling).unwrap();
    }
    let wal = dir.path().join("notes.db-wal");
    std::fs::write(&wal, b"").unwrap();
    assert!(check_side_files(&db).unwrap());
    std::fs::remove_file(&wal).unwrap();
    std::fs::create_dir(&wal).unwrap();
    assert!(check_side_files(&db).is_err());
}

#[cfg(unix)]
#[test]
fn side_files_use_native_names_even_when_lossy_names_collide() {
    use std::os::unix::ffi::OsStrExt;
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join(OsStr::from_bytes(b"notes\xff"));
    let side = dir.path().join(OsStr::from_bytes(b"notes\xff-wal"));
    std::fs::write(dir.path().join("notes\u{fffd}"), b"SQLite format 3\0").unwrap();
    std::fs::write(&side, b"notes").unwrap();
    assert!(!is_side_file(&side).unwrap());
    std::fs::write(database, b"SQLite format 3\0").unwrap();
    std::fs::write(&side, b"").unwrap();
    assert!(is_side_file(&side).unwrap());
}

#[test]
fn a_header_read_error_does_not_turn_a_database_into_a_plain_file() {
    let home = tempfile::tempdir().unwrap();
    let write_only = File::create(home.path().join("unreadable")).unwrap();
    assert!(is_database(write_only).is_err());
}

#[test]
fn backup_keeps_every_byte_after_checking_the_header() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("notes");
    for bytes in [b"".as_slice(), b"short", b"SQLite format 3!\0more"] {
        std::fs::write(&path, bytes).unwrap();
        let mut tar = tar::Builder::new(Vec::new());
        append_file(&mut tar, Path::new("notes"), &path).unwrap();
        let data = tar.into_inner().unwrap();
        let mut archive = tar::Archive::new(&data[..]);
        let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
        let mut saved = Vec::new();
        entry.read_to_end(&mut saved).unwrap();
        assert_eq!(saved, bytes);
    }
}

#[test]
fn a_shrinking_file_cannot_be_saved_with_invented_bytes() {
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    let error = append_exact(&mut tar, Path::new("entry"), header, &b"abc"[..]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn import_refuses_an_unreadable_profiles_directory() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("profiles"), "not a directory").unwrap();
    assert!(refuse_running_gateway(home.path()).is_err());
}

#[test]
fn an_idle_profile_allows_restore_and_non_profiles_are_ignored() {
    let home = tempfile::tempdir().unwrap();
    let profiles = home.path().join("profiles");
    std::fs::create_dir_all(profiles.join("idle")).unwrap();
    std::fs::write(profiles.join("notes"), "not a profile").unwrap();
    refuse_running_gateway(home.path()).unwrap();
}

#[test]
fn an_external_directory_entry_does_not_copy_its_contents() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("outside"), "excluded").unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    append_file(&mut tar, Path::new("folder"), dir.path()).unwrap();
    let bytes = tar.into_inner().unwrap();
    let mut archive = tar::Archive::new(&bytes[..]);
    let mut entries = archive.entries().unwrap();
    let folder = entries.next().unwrap().unwrap();
    assert!(folder.header().entry_type().is_dir());
    assert!(entries.next().is_none());
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_a_collected_file_is_not_followed() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    std::fs::write(&file, "private").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    assert!(append_file(&mut tar, Path::new("link"), &link).is_err());
    assert!(tar.get_ref().is_empty());
}

#[cfg(unix)]
#[test]
fn backup_does_not_descend_into_a_directory_link() {
    let home = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(home.path(), home.path().join("loop")).unwrap();
    std::fs::write(home.path().join("keep"), "saved").unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(home.path().join("gateway.sock")).unwrap();
    let mut tar = tar::Builder::new(Vec::new());
    append_home(&mut tar, home.path()).unwrap();
    let bytes = tar.into_inner().unwrap();
    let mut archive = tar::Archive::new(&bytes[..]);
    let names: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().into_owned())
        .collect();
    assert_eq!(names, [Path::new("hermes"), Path::new("hermes/keep")]);
}

#[cfg(windows)]
#[test]
fn backup_skips_a_junction_to_another_directory() {
    use hermes_core::subprocess::CommandNoWindowExt;

    let home = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let link = home.path().join("junction");
    let status = std::process::Command::new("cmd")
        .suppress_windows_console()
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(outside.path())
        .status()
        .unwrap();
    assert!(status.success());
    let check = || {
        let mut tar = tar::Builder::new(Vec::new());
        append_home(&mut tar, home.path()).unwrap();
        let bytes = tar.into_inner().unwrap();
        assert_eq!(tar::Archive::new(&bytes[..]).entries().unwrap().count(), 1);
    };
    check();
    outside.close().unwrap();
    check();
}

#[test]
fn backup_leaves_out_the_copies_an_import_made_in_a_profile() {
    let home = tempfile::tempdir().unwrap();
    let snapshots = home.path().join("profiles/work/state-snapshots");
    std::fs::create_dir_all(&snapshots).unwrap();
    std::fs::write(snapshots.join("before-import-1.tar.gz"), "copy").unwrap();
    std::fs::write(snapshots.join("kept"), "saved").expect("write a saved snapshot");
    let unrelated = [
        "profiles/work/export/before-import-1.tar.gz",
        "other/work/state-snapshots/before-import-1.tar.gz",
    ];
    for name in unrelated {
        let path = home.path().join(name);
        std::fs::create_dir_all(path.parent().expect("test subdirectory")).expect("create folder");
        std::fs::write(path, "saved").expect("write an unrelated file");
    }
    let mut tar = tar::Builder::new(Vec::new());
    append_home(&mut tar, home.path()).unwrap();
    let bytes = tar.into_inner().unwrap();
    let names: Vec<_> = tar::Archive::new(&bytes[..])
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap().path().unwrap().into_owned())
        .collect();
    let folder = Path::new("hermes/profiles/work/state-snapshots");
    assert!(names.contains(&folder.join("kept")), "{names:?}");
    assert!(!names.contains(&folder.join("before-import-1.tar.gz")));
    for name in unrelated {
        assert!(names.contains(&Path::new("hermes").join(name)), "{names:?}");
    }
}
