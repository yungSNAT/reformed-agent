// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use rusqlite::Connection;
use tempfile::tempdir;

use super::super::snapshot;
use super::super::tests::{created_id, fake_snapshot, read_row, sqlite_with_row, write};
use super::*;

struct FaultGuard;

impl FaultGuard {
    fn set(faults: &[(&'static str, &str)]) -> Self {
        let items = faults.iter().map(|(s, r)| (*s, r.to_string())).collect();
        FAULTS.set(items);
        Self
    }
}

impl Drop for FaultGuard {
    fn drop(&mut self) {
        FAULTS.set(Vec::new());
    }
}

fn read_config(home: &Path) -> String {
    fs::read_to_string(home.join("config.yaml")).unwrap()
}

fn setup_diverged_home() -> (tempfile::TempDir, PathBuf, String, PathBuf) {
    let tmp = tempdir().unwrap();
    let home = fs::canonicalize(tmp.path()).unwrap();
    write(&home.join("config.yaml"), "snap");
    drop(sqlite_with_row(&home.join("memory_store.db"), "snap"));
    let id = created_id(&snapshot(&home, &["create"]));
    write(&home.join("config.yaml"), "live");
    let live = Connection::open(home.join("memory_store.db")).unwrap();
    live.execute("UPDATE t SET v = 'live'", []).unwrap();
    drop(live);
    let staging = home.join(SNAPSHOTS).join(RESTORE_STAGING);
    (tmp, home, id, staging)
}

#[test]
fn a_file_whose_earlier_copy_is_already_kept_is_not_moved_aside() {
    let tmp = tempdir().unwrap();
    let (dst, staging) = (tmp.path().join("home/cron/a.json"), tmp.path().join("s"));
    // As after a first key moved `cron/A.json` aside on a disk that ignores case.
    for (path, text) in [
        (&dst, "restored A"),
        (&staging.join("old/cron/a.json"), "original"),
        (&staging.join("new/cron/a.json"), "restored a"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let item = RestoreItem {
        rel: "cron/a.json".to_string(),
        shown: "cron/a.json".to_string(),
        src: PathBuf::new(),
        dst: dst.clone(),
        is_db: false,
        expected_size: 0,
        expected_hash: None,
    };
    let (e, undo) = move_one(&item, &staging).unwrap_err();
    assert_eq!(e.to_string(), "another manifest path names the same file");
    assert!(undo.is_none());
    let kept = fs::read_to_string(staging.join("old/cron/a.json")).unwrap();
    assert_eq!(kept, "original");
    assert_eq!(fs::read_to_string(&dst).unwrap(), "restored A");
}

#[test]
fn remove_staging_deletes_non_marker_entries_before_moving_marker() {
    let tmp = tempdir().unwrap();
    let staging = tmp.path().join(RESTORE_STAGING);

    // Missing staging folder is a no-op; non-NotFound metadata errors propagate.
    remove_staging(&staging).unwrap();
    assert_eq!(
        remove_staging(Path::new("bad\0path")).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );

    // A stray plain file at the staging path is removed cleanly.
    write(&staging, "stray");
    remove_staging(&staging).unwrap();
    assert!(!staging.exists());

    // Populate non-marker entries alongside the MOVING marker.
    write(&staging.join("old/sessions.db"), "old-db");
    write(&staging.join("new/config.yaml"), "new-cfg");
    write(&staging.join("extra.txt"), "extra");
    write(&staging.join(MOVING), "");

    // Failing to remove a non-marker entry must leave MOVING intact.
    let guard = FaultGuard::set(&[("cleanup", "old")]);
    assert!(remove_staging(&staging).is_err());
    assert!(staging.join(MOVING).exists());
    drop(guard);

    // Failing when removing MOVING proves every non-marker entry was removed first.
    let guard = FaultGuard::set(&[("cleanup", MOVING)]);
    assert!(remove_staging(&staging).is_err());
    assert!(!staging.join("old").exists());
    assert!(!staging.join("new").exists());
    assert!(!staging.join("extra.txt").exists());
    assert!(staging.join(MOVING).exists());
    drop(guard);

    // Once faults clear, MOVING and the staging folder itself are removed.
    remove_staging(&staging).unwrap();
    assert!(!staging.exists());
}

#[test]
fn failed_pre_staging_cleanup_refuses_restore_before_undo_can_read_stale_old_db() {
    let tmp = tempdir().unwrap();
    let home = fs::canonicalize(tmp.path()).unwrap();
    write(&home.join("config.yaml"), "snap");
    drop(sqlite_with_row(&home.join("memory_store.db"), "snap"));
    let id = created_id(&snapshot(&home, &["create"]));

    // Live home changed and no longer has the database; stale staging holds an old db
    // without MOVING.
    write(&home.join("config.yaml"), "live");
    fs::remove_file(home.join("memory_store.db")).unwrap();
    let staging = home.join(SNAPSHOTS).join(RESTORE_STAGING);
    drop(sqlite_with_row(
        &staging.join("old/memory_store.db"),
        "stale",
    ));

    let guard = FaultGuard::set(&[("cleanup", "old")]);
    let err = restore(&home, &id).unwrap_err();
    assert!(err.contains("an earlier staging folder"), "{err}");
    assert!(
        err.contains("could not be removed (injected fault)"),
        "{err}"
    );
    assert!(err.contains("nothing in the home was changed"), "{err}");
    assert_eq!(read_config(&home), "live");
    assert!(!home.join("memory_store.db").exists());
    assert!(staging.join("old/memory_store.db").exists());
    drop(guard);

    // Once cleanup can succeed, the stale folder is removed and restore finishes cleanly.
    assert!(restore(&home, &id).is_ok());
    assert_eq!(read_config(&home), "snap");
    assert_eq!(read_row(&home.join("memory_store.db")), "snap");
    assert!(!staging.exists());
}

#[test]
fn failed_cleanup_after_stage_or_rollback_reports_cleanup_error_truthfully() {
    let (_tmp, home, id, staging) = setup_diverged_home();

    // Stage fails and staging cleanup also fails.
    let guard = FaultGuard::set(&[("stage", "memory_store.db"), ("cleanup", "new")]);
    let err = restore(&home, &id).unwrap_err();
    assert!(
        err.contains("could not be staged (injected fault)"),
        "{err}"
    );
    assert!(
        err.contains("nothing in the home was changed, but staging folder"),
        "{err}"
    );
    assert!(
        err.contains("could not be removed (injected fault)"),
        "{err}"
    );
    assert!(staging.exists());
    assert_eq!(read_config(&home), "live");
    drop(guard);
    remove_staging(&staging).unwrap();

    // Move fails after plain file moved, rollback succeeds, and cleanup fails on `old`.
    let guard = FaultGuard::set(&[("move", "memory_store.db"), ("cleanup", "old")]);
    let err = restore(&home, &id).unwrap_err();
    assert!(
        err.contains("were put back, so nothing in the home was changed, but staging folder"),
        "{err}"
    );
    assert!(
        err.contains("could not be removed (injected fault)"),
        "{err}"
    );
    assert_eq!(read_config(&home), "live");
    assert_eq!(read_row(&home.join("memory_store.db")), "live");
    assert!(staging.join(MOVING).exists());
    assert!(staging.join("old").exists());
    drop(guard);
}

#[test]
fn failed_cleanup_after_completed_restore_warns_without_claiming_failure() {
    let (_tmp, home, id, staging) = setup_diverged_home();

    let guard = FaultGuard::set(&[("cleanup", "old")]);
    let out = snapshot(&home, &["restore", &id]);
    assert!(
        out.starts_with(&format!("Restored 2 files from snapshot {id}.")),
        "{out}"
    );
    assert!(!out.starts_with("Snapshot not restored:"), "{out}");
    assert!(out.contains("Warning: staging folder"), "{out}");
    assert!(
        out.contains("could not be removed (injected fault)"),
        "{out}"
    );
    assert!(out.ends_with(RESTART), "{out}");
    assert_eq!(read_config(&home), "snap");
    assert_eq!(read_row(&home.join("memory_store.db")), "snap");
    assert!(staging.join(MOVING).exists());
    assert!(staging.join("old").exists());
    drop(guard);

    // Whilst `MOVING` and `old` remain, later restores refuse until the folder is deleted.
    let refused = restore(&home, &id).unwrap_err();
    assert!(
        refused.contains("an earlier restore did not finish"),
        "{refused}"
    );
    remove_staging(&staging).unwrap();
    let clean = restore(&home, &id).unwrap();
    assert!(!clean.contains("Warning:"), "{clean}");
}

#[test]
fn restore_lock_unlock_releases_lock_before_shared_handle_closes() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    let lock = RestoreLock::acquire(root).unwrap();
    // Keep a duplicated handle open so closing `lock`'s handle alone does not drop the OS lock.
    let shared = lock.0.try_clone().unwrap();
    let probe = fs::OpenOptions::new()
        .write(true)
        .open(root.join(RESTORE_LOCK))
        .unwrap();

    assert!(probe.try_lock().is_err());
    drop(lock);
    // Explicit `unlock()` in `Drop` released the lock even whilst `shared` stays open.
    probe.try_lock().unwrap();
    assert_eq!(
        RestoreLock::acquire(root).err().expect("lock held"),
        "another restore of this home is running; nothing was changed"
    );

    // Explicit `unlock()` on `probe` releases the lock before `probe` is dropped.
    probe.unlock().unwrap();
    let again = RestoreLock::acquire(root).unwrap();
    drop((again, probe, shared));

    // A directory at the lock path surfaces the lock-open error cleanly.
    let blocked = root.join("blocked");
    fs::create_dir_all(blocked.join(RESTORE_LOCK)).unwrap();
    let err = RestoreLock::acquire(&blocked)
        .err()
        .expect("dir lock fails");
    assert!(
        err.starts_with("the restore lock could not be opened ("),
        "{err}"
    );
}

#[test]
fn restore_releases_lock_after_both_error_and_success() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    write(&home.join("config.yaml"), "live");
    fake_snapshot(home, "empty", &[], "");
    fake_snapshot(home, "good", &["config.yaml"], "restored");
    let lock_path = home.join(SNAPSHOTS).join(RESTORE_LOCK);

    assert!(restore(home, "empty").is_err());
    let probe = fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
    probe.try_lock().unwrap();
    probe.unlock().unwrap();
    drop(probe);

    assert!(restore(home, "good").is_ok());
    let probe = fs::OpenOptions::new().write(true).open(&lock_path).unwrap();
    probe.try_lock().unwrap();
    probe.unlock().unwrap();
    drop(probe);
}

#[cfg(windows)]
#[test]
fn real_unremovable_staging_file_aborts_restore_on_windows() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = tempdir().unwrap();
    let home = fs::canonicalize(tmp.path()).unwrap();
    write(&home.join("config.yaml"), "snap");
    let id = created_id(&snapshot(&home, &["create"]));
    write(&home.join("config.yaml"), "live");
    let staging = home.join(SNAPSHOTS).join(RESTORE_STAGING);
    let stale = staging.join("old/memory_store.db");
    write(&stale, "stale");
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&stale)
        .unwrap();
    let err = restore(&home, &id).unwrap_err();
    drop(held);
    assert!(err.contains("an earlier staging folder"), "{err}");
    assert!(err.contains("could not be removed"), "{err}");
    assert!(err.contains("nothing in the home was changed"), "{err}");
    assert_eq!(read_config(&home), "live");
    assert!(stale.exists());
}
