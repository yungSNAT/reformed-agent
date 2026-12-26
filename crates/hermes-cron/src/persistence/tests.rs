// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier};

fn tempdir() -> std::io::Result<tempfile::TempDir> {
    tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)
}

use super::*;

#[cfg(unix)]
async fn restrict_fixture_mode(path: &Path) {
    fs::set_permissions(path, owner_only_permissions(OwnerOnlyKind::File))
        .await
        .expect("mode 0600");
}

#[cfg(not(unix))]
async fn restrict_fixture_mode(_path: &Path) {}

fn assert_open_io_err(path: PathBuf) {
    let err = SqliteJobPersistence::with_path(path)
        .open_connection()
        .expect_err("unsafe sqlite path must fail closed");
    assert!(matches!(err, CronPersistenceError::Io(_)), "got {err}");
}

fn assert_sqlite_err_contains<T: std::fmt::Debug>(
    result: Result<T, CronPersistenceError>,
    needle: &str,
) {
    let err = result.expect_err("expected sqlite error");
    assert!(
        matches!(err, CronPersistenceError::Sqlite(ref msg) if msg.contains(needle)),
        "expected sqlite error containing '{needle}', got {err}"
    );
}

async fn assert_crud_and_bulk_lifecycle(store: &dyn JobPersistence) {
    let mut first = CronJob::new("0 9 * * *", "Original prompt");
    store.save_job(&first).await.expect("save initial job");
    let loaded = store.load_jobs().await.expect("load initial job");
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        (&loaded[0].id, loaded[0].prompt.as_str()),
        (&first.id, "Original prompt")
    );

    first.prompt = "Updated prompt".to_string();
    store.save_job(&first).await.expect("upsert job");
    assert_eq!(
        store.load_jobs().await.expect("load updated")[0].prompt,
        "Updated prompt"
    );

    store.delete_job(&first.id).await.expect("delete job");
    assert!(store.load_jobs().await.expect("load empty").is_empty());
    store
        .delete_job("nonexistent-id")
        .await
        .expect("delete missing");

    let job1 = CronJob::new("0 9 * * *", "Bulk 1");
    let job2 = CronJob::new("0 10 * * *", "Bulk 2");
    store
        .save_jobs(&[job1.clone(), job2])
        .await
        .expect("save bulk");
    assert_eq!(store.load_jobs().await.expect("load bulk").len(), 2);

    store
        .save_jobs(std::slice::from_ref(&job1))
        .await
        .expect("replace bulk");
    let replaced = store.load_jobs().await.expect("load replaced");
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].id, job1.id);
}

#[test]
fn persistence_defaults_use_the_same_cron_directory() {
    let files = FileJobPersistence::default();
    let sqlite = SqliteJobPersistence::default();
    assert_eq!(files.data_dir().file_name(), Some(OsStr::new("cron")));
    assert_eq!(sqlite.db_path, files.data_dir().join("cron_jobs.db"));
}

#[tokio::test]
async fn both_backends_report_a_parent_file_without_replacing_it() {
    let dir = tempdir().expect("create tempdir");
    let parent = dir.path().join("cron");
    fs::write(&parent, b"existing file")
        .await
        .expect("write parent");
    let files = FileJobPersistence::with_dir(parent.clone());
    let sqlite = SqliteJobPersistence::with_path(parent.join("cron_jobs.db"));

    assert!(matches!(
        files.load_jobs().await,
        Err(CronPersistenceError::Io(_))
    ));
    assert!(matches!(
        sqlite.load_jobs().await,
        Err(CronPersistenceError::Io(_))
    ));
    assert_eq!(
        fs::read(parent).await.expect("read parent"),
        b"existing file"
    );
}

#[tokio::test]
async fn test_file_persistence_crud_and_bulk_lifecycle() {
    let dir = tempdir().expect("create tempdir");
    let store = FileJobPersistence::with_dir(dir.path().to_path_buf());
    assert_crud_and_bulk_lifecycle(&store).await;
}

#[tokio::test]
async fn test_save_job_atomic_write_no_temp_files_left() {
    let dir = tempdir().expect("create tempdir");
    let persistence = FileJobPersistence::with_dir(dir.path().to_path_buf());
    let job = CronJob::new("0 9 * * *", "Atomic write");
    persistence.save_job(&job).await.expect("save atomic job");

    let mut entries = fs::read_dir(dir.path()).await.expect("read dir");
    while let Some(entry) = entries.next_entry().await.expect("next entry") {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        assert!(!name.ends_with(".tmp"), "unexpected temp file: {name}");
    }
}

#[cfg(unix)]
enum SymlinkFixture {
    ExistingTarget,
    DanglingTarget,
}

#[cfg(unix)]
async fn assert_file_symlink_save(kind: SymlinkFixture) {
    let dir = tempdir().expect("create tempdir");
    let cron_dir = dir.path().join("cron");
    let real_dir = dir.path().join("dotfiles");
    fs::create_dir_all(&cron_dir).await.expect("create cron");
    let real = real_dir.join("job.json");
    if matches!(kind, SymlinkFixture::ExistingTarget) {
        fs::create_dir_all(&real_dir).await.expect("create real");
        fs::write(&real, "{}").await.expect("write target");
    }
    let persistence = FileJobPersistence::with_dir(cron_dir.clone());
    let job = CronJob::new("0 9 * * *", "Linked job");
    let link = persistence.job_path(&job.id);
    fs::symlink(&real, &link).await.expect("create symlink");
    persistence.save_job(&job).await.expect("save through link");

    let link_meta = fs::symlink_metadata(&link).await.expect("link meta");
    assert!(link_meta.file_type().is_symlink(), "link replaced by file");
    assert!(fs::read_to_string(&real)
        .await
        .expect("read target")
        .contains(&job.id));
    for folder in [&cron_dir, &real_dir] {
        let mut entries = fs::read_dir(folder).await.expect("read folder");
        while let Some(entry) = entries.next_entry().await.expect("next entry") {
            assert!(!entry.file_name().to_string_lossy().ends_with(".tmp"));
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn test_save_job_through_a_symlink_updates_the_target_and_keeps_the_link() {
    assert_file_symlink_save(SymlinkFixture::ExistingTarget).await;
}

#[cfg(unix)]
#[tokio::test]
async fn test_save_job_through_a_dangling_symlink_creates_the_target() {
    assert_file_symlink_save(SymlinkFixture::DanglingTarget).await;
}

#[cfg(unix)]
#[tokio::test]
async fn test_file_persistence_hardens_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("create tempdir");
    let cron_dir = dir.path().join("cron");
    let persistence = FileJobPersistence::with_dir(cron_dir.clone());
    let job = CronJob::new("0 9 * * *", "Private job");
    persistence.save_job(&job).await.expect("save private job");

    let dir_meta = fs::metadata(&cron_dir).await.expect("dir meta");
    let file_meta = fs::metadata(persistence.job_path(&job.id))
        .await
        .expect("file meta");
    assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
    assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
}

#[tokio::test]
async fn test_file_load_jobs_fails_on_corrupt_json() {
    let dir = tempdir().expect("create tempdir");
    let persistence = FileJobPersistence::with_dir(dir.path().to_path_buf());
    fs::write(dir.path().join("corrupt.json"), "{not-valid-json")
        .await
        .expect("write corrupt json");
    let err = persistence
        .load_jobs()
        .await
        .expect_err("must fail on corruption");
    assert!(
        matches!(err, CronPersistenceError::Corrupted(ref msg) if msg.contains("corrupt.json")),
        "unexpected error: {err}"
    );
}

// --- SQLite persistence tests ---

#[tokio::test]
async fn test_sqlite_persistence_crud_and_bulk_lifecycle() {
    let dir = tempdir().expect("create tempdir");
    let store = SqliteJobPersistence::with_path(dir.path().join("test_cron.db"));
    assert_crud_and_bulk_lifecycle(&store).await;
}

#[tokio::test]
async fn sqlite_bulk_replacement_rolls_back_when_job_ids_collide() {
    let dir = tempdir().expect("create tempdir");
    let persistence = SqliteJobPersistence::with_path(dir.path().join("fixture.db"));
    let old = CronJob::new("0 9 * * *", "Review the existing draft");
    persistence.save_job(&old).await.expect("save existing job");
    let first = CronJob::new("0 10 * * *", "Review the new draft");
    let mut duplicate = CronJob::new("0 11 * * *", "Review the duplicate draft");
    duplicate.id = first.id.clone();

    assert_sqlite_err_contains(
        persistence.save_jobs(&[first, duplicate]).await,
        "cron_jobs.id",
    );
    let stored = persistence.load_jobs().await.expect("load existing job");
    assert_eq!(stored.len(), 1);
    assert_eq!((&stored[0].id, &stored[0].prompt), (&old.id, &old.prompt));
}

#[tokio::test]
async fn sqlite_reports_unavailable_database_paths_without_changing_them() {
    let dir = tempdir().expect("create tempdir");
    let database = dir.path().join("fixture.db");
    fs::create_dir(&database)
        .await
        .expect("create blocking db dir");
    let existing = database.join("note.txt");
    fs::write(&existing, "Existing fixture")
        .await
        .expect("write note");
    let persistence = SqliteJobPersistence::with_path(database);

    assert!(matches!(
        persistence.load_jobs().await,
        Err(CronPersistenceError::Io(_))
    ));
    assert_eq!(
        fs::read_to_string(existing).await.expect("read note"),
        "Existing fixture"
    );
}

#[tokio::test]
async fn sqlite_rejects_an_incompatible_schema_and_preserves_existing_jobs() {
    let dir = tempdir().expect("create tempdir");
    let db_path = dir.path().join("jobs.db");
    let conn = rusqlite::Connection::open(&db_path).expect("open fixture db");
    conn.execute_batch(
        "CREATE TABLE cron_jobs (id TEXT PRIMARY KEY);
         INSERT INTO cron_jobs VALUES ('existing-job');",
    )
    .expect("seed incompatible schema");
    restrict_fixture_mode(&db_path).await;
    let persistence = SqliteJobPersistence::with_path(db_path);
    let new_job = CronJob::new("0 9 * * *", "Review the weekly draft");

    assert_sqlite_err_contains(persistence.load_jobs().await, "no such column");
    assert_sqlite_err_contains(persistence.save_job(&new_job).await, "no column named data");
    assert_sqlite_err_contains(
        persistence.save_jobs(&[new_job]).await,
        "no column named data",
    );
    let mut stmt = conn.prepare("SELECT id FROM cron_jobs").expect("prepare");
    let remaining: Vec<String> = stmt
        .query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect");
    assert_eq!(remaining, ["existing-job"]);
}

#[tokio::test]
async fn sqlite_rejects_invalid_json_and_binary_rows_then_loads_a_repaired_job() {
    let dir = tempdir().expect("create tempdir");
    let persistence = SqliteJobPersistence::with_path(dir.path().join("test_cron.db"));
    let job = CronJob::new("0 9 * * *", "Read the local report");

    let conn = persistence.open_connection().expect("open sqlite db");
    conn.execute(
        "INSERT INTO cron_jobs (id, data) VALUES (?1, ?2)",
        rusqlite::params![job.id, "{not-valid-json"],
    )
    .expect("insert corrupt row");
    let err = persistence
        .load_jobs()
        .await
        .expect_err("must fail on corruption");
    assert!(
        matches!(err, CronPersistenceError::Corrupted(ref msg) if msg.contains("sqlite cron job row")),
        "unexpected error: {err}"
    );

    conn.execute(
        "UPDATE cron_jobs SET data = ?1 WHERE id = ?2",
        rusqlite::params![b"{binary}".as_slice(), job.id],
    )
    .expect("write blob row");
    assert_sqlite_err_contains(persistence.load_jobs().await, "Invalid column type Blob");
    persistence.save_job(&job).await.expect("repair row");
    assert_eq!(persistence.load_jobs().await.expect("load repaired"), [job]);
}

#[tokio::test]
async fn sqlite_reports_non_database_file_and_root_path_without_parent() {
    let dir = tempdir().expect("create tempdir");
    let db_path = dir.path().join("cron_jobs.db");
    let contents = b"not a database\n".repeat(300);
    fs::write(&db_path, &contents).await.expect("write non-db");
    restrict_fixture_mode(&db_path).await;
    let persistence = SqliteJobPersistence::with_path(db_path.clone());

    assert_sqlite_err_contains(persistence.load_jobs().await, "not a database");
    assert_eq!(fs::read(&db_path).await.expect("read fixture"), contents);
    assert_open_io_err(PathBuf::from("/"));
}

#[tokio::test]
async fn secure_helpers_ignore_missing_paths() {
    let dir = tempdir().expect("create tempdir");
    let missing = dir.path().join("missing-entry");
    secure_dir(&missing).await.expect("ignore missing dir");
    secure_file(&missing).await.expect("ignore missing file");
}

// --- SQLite hardening, WAL durability, and concurrency tests ---

fn pragma_i64(conn: &rusqlite::Connection, name: &str) -> i64 {
    conn.query_row(&format!("PRAGMA {name};"), [], |row| row.get(0))
        .expect("query integer pragma")
}

#[test]
fn sqlite_enables_wal_busy_timeout_and_security_pragmas() {
    let dir = tempdir().expect("create tempdir");
    let persistence = SqliteJobPersistence::with_path(dir.path().join("nested").join("cron.db"));
    let conn = persistence.open_connection().expect("open hardened db");

    let journal: String = conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .expect("query journal_mode");
    assert!(journal.eq_ignore_ascii_case("wal"), "journal={journal}");
    assert_eq!(pragma_i64(&conn, "busy_timeout"), 5_000);
    assert_eq!(pragma_i64(&conn, "synchronous"), 1);
    assert_eq!(pragma_i64(&conn, "foreign_keys"), 1);
    assert_eq!(pragma_i64(&conn, "secure_delete"), 1);
    assert_eq!(pragma_i64(&conn, "trusted_schema"), 0);

    // Re-opening while live WAL/SHM sidecars exist verifies sidecars and succeeds.
    let second = persistence.open_connection().expect("reopen with live WAL");
    drop(second);
    drop(conn);
}

#[test]
fn sqlite_handles_concurrent_first_open_and_writer_contention() {
    let dir = tempdir().expect("create tempdir");
    let db_path = dir.path().join("concurrent").join("cron_jobs.db");
    let workers = 6usize;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::with_capacity(workers);

    for worker in 0..workers {
        let path = db_path.clone();
        let gate = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let store = SqliteJobPersistence::with_path(path);
            gate.wait();
            let conn = store.open_connection().expect("concurrent first open");
            for idx in 0..4 {
                let job = CronJob::new("0 9 * * *", format!("worker-{worker}-job-{idx}"));
                let data = serde_json::to_string(&job).expect("serialize job");
                conn.execute(
                    "INSERT OR REPLACE INTO cron_jobs (id, data) VALUES (?1, ?2)",
                    rusqlite::params![job.id, data],
                )
                .expect("concurrent sqlite insert");
            }
        }));
    }
    for handle in handles {
        handle.join().expect("worker completed");
    }

    let conn = SqliteJobPersistence::with_path(db_path)
        .open_connection()
        .expect("reopen after concurrent writes");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM cron_jobs", [], |row| row.get(0))
        .expect("count jobs");
    assert_eq!(count, (workers * 4) as i64);
}

#[test]
fn sqlite_refuses_directory_sidecar_before_open() {
    let dir = tempdir().expect("create tempdir");
    let db_path = dir.path().join("sidecar_dir.db");
    std::fs::create_dir(format!("{}-shm", db_path.display())).expect("create sidecar dir");
    assert_open_io_err(db_path.clone());
    assert!(!db_path.exists(), "db file must not be created on refusal");
}

#[tokio::test]
async fn sqlite_refuses_hard_linked_databases_and_sidecars_before_open() {
    let dir = tempdir().unwrap();
    let original = dir.path().join("unrelated");
    std::fs::write(&original, b"keep me").unwrap();
    restrict_fixture_mode(&original).await;
    let db = dir.path().join("cron.db");
    for path in sqlite_hardening::sqlite_sidecar_paths(&db)
        .into_iter()
        .chain([db.clone()])
    {
        std::fs::hard_link(&original, &path).unwrap();
        let err = sqlite_hardening::prepare_sqlite_path(&db).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&original).unwrap(), b"keep me");
        std::fs::remove_file(path).unwrap();
        assert!(!db.exists());
    }
}

#[cfg(unix)]
#[test]
fn sqlite_creates_owner_only_parent_db_and_sidecar_modes() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().expect("create tempdir");
    let parent = dir.path().join("private_cron");
    let db_path = parent.join("cron_jobs.db");
    let conn = SqliteJobPersistence::with_path(db_path.clone())
        .open_connection()
        .expect("open private db");

    let parent_meta = std::fs::metadata(&parent).expect("parent meta");
    let db_meta = std::fs::metadata(&db_path).expect("db meta");
    assert_eq!(parent_meta.permissions().mode() & 0o777, 0o700);
    assert_eq!(db_meta.permissions().mode() & 0o777, 0o600);
    for sidecar in sqlite_hardening::sqlite_sidecar_paths(&db_path) {
        if let Ok(meta) = std::fs::symlink_metadata(&sidecar) {
            assert_eq!(meta.permissions().mode() & 0o077, 0);
        }
    }
    drop(conn);
}

#[cfg(unix)]
#[test]
fn sqlite_refuses_symlink_parent_db_and_sidecars() {
    let dir = tempdir().expect("create tempdir");
    let real_dir = dir.path().join("real");
    std::fs::create_dir(&real_dir).expect("create real dir");
    let link_parent = dir.path().join("link_parent");
    std::os::unix::fs::symlink(&real_dir, &link_parent).expect("symlink parent");
    assert_open_io_err(link_parent.join("cron.db"));
    assert_open_io_err(link_parent.join("nested").join("cron.db"));
    std::fs::create_dir(real_dir.join("nested")).expect("create nested directory");
    assert_open_io_err(link_parent.join("nested").join("cron.db"));
    assert!(!real_dir.join("nested/cron.db").exists());

    let link_db = real_dir.join("linked.db");
    std::os::unix::fs::symlink(real_dir.join("target.db"), &link_db).expect("symlink db");
    assert_open_io_err(link_db);

    for suffix in ["-wal", "-shm", "-journal"] {
        let db = real_dir.join(format!("sidecar_{suffix}.db"));
        let sidecar = PathBuf::from(format!("{}{suffix}", db.display()));
        std::os::unix::fs::symlink(real_dir.join("escaped"), &sidecar).expect("symlink sidecar");
        assert_open_io_err(db);
    }
}

#[cfg(unix)]
#[test]
fn sqlite_refuses_shared_writes_and_preserves_legacy_data() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().expect("create tempdir");
    let db = dir.path().join("legacy.db");
    let chmod = |path: &Path, mode| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    chmod(dir.path(), 0o770);
    assert_open_io_err(db.clone());
    assert!(!db.exists());
    chmod(dir.path(), 0o700);
    std::fs::write(&db, b"legacy").expect("fixture");
    chmod(&db, 0o644);
    let err = SqliteJobPersistence::with_path(db.clone())
        .open_connection()
        .unwrap_err();
    assert!(err.to_string().contains("0600"));
    assert_eq!(std::fs::read(db).unwrap(), b"legacy");
}

#[cfg(windows)]
fn make_windows_junction(link: &Path, target: &Path) {
    let status = std::process::Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .status()
        .expect("spawn cmd mklink /J");
    assert!(status.success(), "mklink /J failed for {}", link.display());
}

#[cfg(windows)]
#[test]
fn sqlite_refuses_reparse_point_parent_db_and_sidecars() {
    let dir = tempdir().expect("create tempdir");
    let real_dir = dir.path().join("real");
    std::fs::create_dir(&real_dir).expect("create real dir");
    let junction_parent = dir.path().join("junction_parent");
    make_windows_junction(&junction_parent, &real_dir);
    assert_open_io_err(junction_parent.join("cron.db"));
    assert_open_io_err(junction_parent.join("nested").join("cron.db"));

    let junction_db = real_dir.join("junction.db");
    make_windows_junction(&junction_db, &real_dir);
    assert_open_io_err(junction_db.clone());

    let sidecar_db = real_dir.join("sidecar.db");
    let wal_junction = PathBuf::from(format!("{}-wal", sidecar_db.display()));
    make_windows_junction(&wal_junction, &real_dir);
    assert_open_io_err(sidecar_db);

    let _ = std::fs::remove_dir(&wal_junction);
    let _ = std::fs::remove_dir(&junction_db);
    let _ = std::fs::remove_dir(&junction_parent);
}
