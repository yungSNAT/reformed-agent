// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `hermes backup` and `hermes import` whilst the home's databases are in use.

use super::*;

use rusqlite::Connection;

fn entered(test: &str) -> bool {
    crate::isolated_test_profile::enter(&format!("commands::tests::backup_live_home::{test}"))
}

/// An open database whose rows are still in its write-ahead log.
fn open_live_db(path: &Path, note: &str) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE notes(body);",
    )
    .unwrap();
    db.execute("INSERT INTO notes VALUES (?1)", [note]).unwrap();
    db
}

fn notes(path: &Path) -> Vec<String> {
    let db = Connection::open(path).unwrap();
    let mut query = db.prepare("SELECT body FROM notes").unwrap();
    let rows = query.query_map([], |row| row.get(0)).unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

/// Leaves `path` as a process that died mid-write does: rows only in the log beside it.
fn stopped_mid_write(path: &Path, note: &str) {
    let live = open_live_db(path, note);
    let copies = tempdir().unwrap();
    let files = [path.to_path_buf(), beside(path, "-wal")];
    for (index, file) in files.iter().enumerate() {
        std::fs::copy(file, copies.path().join(index.to_string())).unwrap();
    }
    drop(live);
    for (index, file) in files.iter().enumerate() {
        std::fs::copy(copies.path().join(index.to_string()), file).unwrap();
    }
}

fn archive_path() -> PathBuf {
    std::env::temp_dir().join("backup.tar.gz")
}

async fn back_up() {
    handle_cli_backup(Some(archive_path().to_string_lossy().into_owned()))
        .await
        .expect("backup");
}

async fn import() -> Result<(), AgentError> {
    handle_cli_import(archive_path().to_string_lossy().into_owned(), true).await
}

/// Writes an archive holding `files` as earlier versions did.
fn write_archive(files: &[(&str, &[u8])]) {
    let file = std::fs::File::create(archive_path()).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(encoder);
    for (name, bytes) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o600);
        header.set_cksum();
        tar.append_data(&mut header, name, *bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
}

#[tokio::test]
async fn a_backup_holds_the_rows_open_databases_keep_in_their_logs() {
    if !entered("a_backup_holds_the_rows_open_databases_keep_in_their_logs") {
        return;
    }
    let home = hermes_config::hermes_home();
    let work = home.join("profiles/work");
    std::fs::create_dir_all(&work).unwrap();
    let live = open_live_db(&home.join("sessions.db"), "root");
    let _live_profile = open_live_db(&work.join("state.db"), "profile");
    let run_files = [
        "gateway.pid",
        "gateway.lock",
        "gateway_state.json",
        "cron.pid",
        "interactive.session.lock",
    ];
    for name in run_files {
        std::fs::write(home.join(name), "4242").unwrap();
        std::fs::write(work.join(name), "4242").unwrap();
    }
    // Only the files beside a database belong to it.
    std::fs::write(home.join("minutes-wal"), "kept").unwrap();

    back_up().await;

    let entries = tar_gz_entry_names(&archive_path());
    for kept in [
        "hermes/sessions.db",
        "hermes/profiles/work/state.db",
        "hermes/minutes-wal",
    ] {
        assert!(entries.iter().any(|entry| entry == kept), "{entries:?}");
    }
    let left_out = |entry: &&String| {
        [".db-wal", ".db-shm"]
            .iter()
            .any(|end| entry.ends_with(end))
            || run_files.iter().any(|name| entry.ends_with(name))
    };
    assert_eq!(entries.iter().find(left_out), None);

    let unpacked = std::env::temp_dir().join("unpacked");
    let archive = std::fs::File::open(archive_path()).unwrap();
    tar::Archive::new(flate2::read::GzDecoder::new(archive))
        .unpack(&unpacked)
        .unwrap();
    assert_eq!(notes(&unpacked.join("hermes/sessions.db")), ["root"]);
    assert_eq!(
        notes(&unpacked.join("hermes/profiles/work/state.db")),
        ["profile"]
    );
    live.execute("INSERT INTO notes VALUES ('after')", [])
        .expect("the live database stays usable");
}

#[tokio::test]
async fn backup_keeps_user_files_and_directories_named_like_runtime_markers() {
    if !entered("backup_keeps_user_files_and_directories_named_like_runtime_markers") {
        return;
    }
    let home = hermes_config::hermes_home();
    let files = [
        "workspace/gateway.lock/notes.md",
        "workspace/cron.pid",
        "gateway.pid/keep",
        "profiles/work/docs/gateway.pid",
        "workspace/gateway_state.json",
        "profiles/work/docs/gateway_state.json",
    ];
    for name in files {
        let file = home.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, name).unwrap();
    }
    back_up().await;
    for name in files {
        std::fs::remove_file(home.join(name)).unwrap();
    }
    import().await.unwrap();
    for name in files {
        assert_eq!(std::fs::read_to_string(home.join(name)).unwrap(), name);
    }
}

#[tokio::test]
async fn backup_preserves_the_previous_archive_if_a_database_cannot_be_copied() {
    if !entered("backup_preserves_the_previous_archive_if_a_database_cannot_be_copied") {
        return;
    }
    let home = hermes_config::hermes_home();
    std::fs::create_dir_all(&home).unwrap();
    let nested = home.join("nested.tar.gz");
    let result = handle_cli_backup(Some(nested.to_string_lossy().into_owned())).await;
    assert!(result.unwrap_err().to_string().contains("outside"));
    assert!(!nested.exists());

    let config = home.join("config.yaml");
    std::fs::write(&config, "original").unwrap();
    back_up().await;
    let previous = std::fs::read(archive_path()).unwrap();
    let db = home.join("broken.db");
    let mut invalid = [0; 4096];
    invalid[..16].copy_from_slice(b"SQLite format 3\0");
    std::fs::write(&db, invalid).unwrap();
    let result = handle_cli_backup(Some(archive_path().to_string_lossy().into_owned())).await;
    assert!(result.unwrap_err().to_string().contains("broken.db"));
    assert_eq!(std::fs::read(archive_path()).unwrap(), previous);

    std::fs::remove_file(db).unwrap();
    std::fs::write(config, "updated").unwrap();
    back_up().await;
    assert_ne!(std::fs::read(archive_path()).unwrap(), previous);
}

#[tokio::test]
async fn an_orphan_database_log_cannot_overwrite_a_destination_log() {
    if !entered("an_orphan_database_log_cannot_overwrite_a_destination_log") {
        return;
    }
    let home = hermes_config::hermes_home();
    let db = home.join("sessions.db");
    let wal = beside(&db, "-wal");
    stopped_mid_write(&db, "orphan");
    let log = std::fs::read(&wal).unwrap();
    std::fs::remove_file(&db).unwrap();
    let error = handle_cli_backup(Some(archive_path().to_string_lossy().into_owned()))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("no matching database"),
        "{error}"
    );
    assert_eq!(std::fs::read(&wal).unwrap(), log);
    std::fs::remove_file(&wal).unwrap();

    let live = open_live_db(&db, "keep");
    let before = std::fs::read(&wal).unwrap();
    write_archive(&[("hermes/sessions.db-wal", &log)]);
    let error = import().await.unwrap_err();
    assert!(
        error.to_string().contains("without its database"),
        "{error}"
    );
    assert_eq!(std::fs::read(&wal).unwrap(), before);
    let primary = std::fs::read(&db).unwrap();
    write_archive(&[
        ("hermes/sessions.db-wal", &log),
        ("hermes/sessions.db", &primary),
    ]);
    assert!(import()
        .await
        .unwrap_err()
        .to_string()
        .contains("without its database first"));
    assert_eq!(std::fs::read(&wal).unwrap(), before);
    drop(live);
    assert_eq!(notes(&db), ["keep"]);

    std::fs::write(home.join("minutes"), b"plain text").unwrap();
    // Entries without an archive root are ignored in both passes.
    write_archive(&[("sessions.db-wal", &log), ("hermes/minutes-wal", b"notes")]);
    import().await.unwrap();
    assert!(!wal.exists());
    assert_eq!(std::fs::read(home.join("minutes-wal")).unwrap(), b"notes");
}

#[tokio::test]
async fn an_import_replays_no_log_left_beside_the_database_it_replaces() {
    if !entered("an_import_replays_no_log_left_beside_the_database_it_replaces") {
        return;
    }
    let db = hermes_config::hermes_home().join("sessions.db");
    drop(open_live_db(&db, "archived"));
    back_up().await;

    std::fs::remove_file(&db).unwrap();
    stopped_mid_write(&db, "stale");
    import().await.expect("import over an unfinished log");
    assert_eq!(notes(&db), ["archived"]);

    // Without the database the log may be the only remaining recovery copy.
    std::fs::remove_file(&db).unwrap();
    stopped_mid_write(&db, "stale");
    std::fs::remove_file(&db).unwrap();
    let wal = beside(&db, "-wal");
    let original = std::fs::read(&wal).unwrap();
    assert!(import().await.unwrap_err().to_string().contains("missing"));
    assert_eq!(std::fs::read(wal).unwrap(), original);
    assert!(!db.exists());
}

#[tokio::test]
async fn an_import_changes_nothing_whilst_a_database_it_replaces_is_open() {
    if !entered("an_import_changes_nothing_whilst_a_database_it_replaces_is_open") {
        return;
    }
    let home = hermes_config::hermes_home();
    let db = home.join("sessions.db");
    std::fs::write(home.join("config.yaml"), "model: archived\n").unwrap();
    drop(open_live_db(&db, "archived"));
    back_up().await;

    std::fs::write(home.join("config.yaml"), "model: live\n").unwrap();
    std::fs::remove_file(&db).unwrap();
    let live = open_live_db(&db, "live");
    let refused = import()
        .await
        .expect_err("the database is open")
        .to_string();
    assert!(refused.contains("sessions.db is open"), "{refused}");
    assert_eq!(
        std::fs::read_to_string(home.join("config.yaml")).unwrap(),
        "model: live\n"
    );
    let count: i64 = live
        .query_row("SELECT count(*) FROM notes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);

    drop(live);
    import().await.expect("import once it is closed");
    assert_eq!(notes(&db), ["archived"]);
    assert_eq!(
        std::fs::read_to_string(home.join("config.yaml")).unwrap(),
        "model: archived\n"
    );
}

#[tokio::test]
async fn an_import_cannot_replace_a_live_database_with_a_plain_file() {
    if !entered("an_import_cannot_replace_a_live_database_with_a_plain_file") {
        return;
    }
    let home = hermes_config::hermes_home();
    let db = home.join("sessions.db");
    let live = open_live_db(&db, "keep");
    let wal = beside(&db, "-wal");
    let before = std::fs::read(&wal).unwrap();
    write_archive(&[
        ("hermes/before.txt", b"earlier member"),
        ("hermes/sessions.db", b"plain archive file"),
    ]);
    let refused = import().await.unwrap_err().to_string();
    assert!(refused.contains("sessions.db is open"), "{refused}");
    assert!(!home.join("before.txt").exists());
    assert_eq!(std::fs::read(&wal).unwrap(), before);
    drop(live);
    assert_eq!(notes(&db), ["keep"]);
}

#[tokio::test]
async fn an_import_is_refused_whilst_a_gateway_owns_the_home_or_a_profile() {
    if !entered("an_import_is_refused_whilst_a_gateway_owns_the_home_or_a_profile") {
        return;
    }
    let home = hermes_config::hermes_home();
    std::fs::create_dir_all(home.join("profiles/work")).unwrap();
    write_archive(&[("hermes/config.yaml", b"model: archived\n")]);
    std::fs::write(home.join("config.yaml"), "model: live\n").unwrap();
    for owner in ["gateway.pid", "profiles/work/gateway.pid"] {
        std::fs::write(home.join(owner), "4242\n").unwrap();
        let refused = import().await.expect_err(owner).to_string();
        assert!(refused.contains("a gateway owns this home"), "{refused}");
        assert!(!home.join("state-snapshots").exists());
        std::fs::remove_file(home.join(owner)).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.join("config.yaml")).unwrap(),
            "model: live\n"
        );
    }
    import().await.expect("import once no gateway runs");
    assert_eq!(
        std::fs::read_to_string(home.join("config.yaml")).unwrap(),
        "model: archived\n"
    );
}

#[tokio::test]
async fn an_import_of_an_earlier_archive_keeps_its_log_and_leaves_out_run_files() {
    if !entered("an_import_of_an_earlier_archive_keeps_its_log_and_leaves_out_run_files") {
        return;
    }
    let home = hermes_config::hermes_home();
    let earlier = tempdir().unwrap();
    let db = earlier.path().join("sessions.db");
    stopped_mid_write(&db, "logged");
    let (database, log) = (
        std::fs::read(&db).unwrap(),
        std::fs::read(beside(&db, "-wal")).unwrap(),
    );
    write_archive(&[
        ("hermes/gateway.pid", b"4242\n"),
        ("hermes/gateway_state.json", b"stale"),
        ("hermes/profiles/work/gateway_state.json", b"stale"),
        ("hermes/profiles/work/interactive.session.lock", b"4242\n"),
        ("hermes/sessions.db", &database),
        ("hermes/sessions.db-wal", &log),
    ]);

    import().await.expect("import an earlier archive");

    assert_eq!(notes(&home.join("sessions.db")), ["logged"]);
    assert!(!home.join("gateway.pid").exists());
    assert!(!home.join("gateway_state.json").exists());
    assert!(!home.join("profiles/work/gateway_state.json").exists());
    assert!(!home.join("profiles/work/interactive.session.lock").exists());
}

#[tokio::test]
async fn an_import_that_stops_part_way_says_what_it_already_restored() {
    if !entered("an_import_that_stops_part_way_says_what_it_already_restored") {
        return;
    }
    let home = hermes_config::hermes_home();
    std::fs::create_dir_all(home.join("notes.md/folder")).unwrap();
    write_archive(&[
        ("hermes/config.yaml", b"model: archived\n"),
        ("hermes/notes.md", b"blocked by a folder\n"),
    ]);

    let stopped = import()
        .await
        .expect_err("a folder is in the way")
        .to_string();

    assert!(stopped.contains("Nothing was restored"), "{stopped}");
    assert!(!home.join("config.yaml").exists());

    // Nothing is in the way until the import itself writes the first of these.
    write_archive(&[
        ("hermes/plan", b"a file\n"),
        ("hermes/plan/step", b"in a folder of the same name\n"),
    ]);

    let stopped = import()
        .await
        .expect_err("a file is in the way")
        .to_string();

    assert!(
        stopped.contains("1 file(s) were already restored"),
        "{stopped}"
    );
}
