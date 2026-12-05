//! Tests for what a snapshot holds and for the failure paths of `create` and `restore`.

use super::tests::{created_id, fake_snapshot, write, MARKER};
use super::*;
use tempfile::tempdir;

#[test]
fn a_write_that_fails_after_the_checks_names_its_file() {
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    // A file where the kanban folder should be: the checks pass, making the folder fails.
    write(&home.join("alpha"), "a file");
    fake_snapshot(
        home,
        "s",
        &["alpha/kanban/boards.json", "config.yaml"],
        "restored",
    );
    let out = restore(home, "s").unwrap_err();
    assert!(
        out.starts_with("'alpha/kanban/boards.json' could not be restored (")
            && out.ends_with("0 of 2 files were restored before it"),
        "{out}"
    );
    assert!(!home.join("config.yaml").exists());
}

#[test]
fn a_failed_publish_leaves_no_staging_folder() {
    let tmp = tempdir().unwrap();
    let (staging, taken) = (tmp.path().join(".s.partial"), tmp.path().join("s"));
    write(&staging.join(".env"), MARKER);
    write(&taken.join("other.txt"), "x");
    assert!(publish(&staging, &taken, &Manifest::default()).is_err());
    assert!(!staging.exists());
    assert_eq!(fs::read_dir(&taken).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn list_prune_and_restore_do_not_follow_a_linked_snapshot_folder() {
    let tmp = tempdir().unwrap();
    let (home, outside) = (tmp.path().join("home"), tmp.path().join("outside"));
    fake_snapshot(&outside, "20000101-000000", &["config.yaml"], "x");
    fs::create_dir_all(&home).unwrap();
    std::os::unix::fs::symlink(outside.join(SNAPSHOTS), home.join(SNAPSHOTS)).unwrap();
    for args in [&["list"][..], &["prune", "0"], &["restore", "1"]] {
        assert_eq!(snapshot(&home, args), LINKED_ROOT, "{args:?}");
    }
    assert!(outside.join(SNAPSHOTS).join("20000101-000000").is_dir());
}

#[cfg(unix)]
#[test]
fn a_state_file_that_cannot_be_read_is_named_and_keeps_older_snapshots() {
    if unsafe { libc::geteuid() } == 0 {
        return; // root reads any file
    }
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    for n in 0..DEFAULT_KEEP {
        fake_snapshot(
            home,
            &format!("20000101-0000{n:02}"),
            &["config.yaml"],
            "old",
        );
    }
    write(&home.join("config.yaml"), "model: x\n");
    write(&home.join(".env"), MARKER);
    fs::set_permissions(home.join(".env"), fs::Permissions::from_mode(0o000)).unwrap();
    let out = snapshot(home, &["create"]);
    assert!(out.contains("Could not copy these files: .env"), "{out}");
    assert!(!out.contains(MARKER));
    assert_eq!(snapshot_ids(&home.join(SNAPSHOTS)).len(), DEFAULT_KEEP + 1);
}

#[tokio::test]
async fn sessions_and_cron_jobs_round_trip_in_the_default_layout() {
    use hermes_cron::JobPersistence;
    let tmp = tempdir().unwrap();
    let home = tmp.path();
    let sessions = hermes_agent::session_persistence::SessionPersistence::new(home);
    sessions.set_meta("probe", "before").unwrap();
    let cron = hermes_cron::FileJobPersistence::with_dir(home.join("cron"));
    let job = hermes_cron::CronJob::new("0 * * * *", "probe");
    cron.save_job(&job).await.unwrap();

    let id = created_id(&snapshot(home, &["create"]));
    sessions.set_meta("probe", "after").unwrap();
    cron.delete_job(&job.id).await.unwrap();
    assert!(snapshot(home, &["restore", &id]).starts_with("Restored"));

    assert_eq!(
        sessions.get_meta("probe").unwrap().as_deref(),
        Some("before")
    );
    let jobs = cron.load_jobs().await.unwrap();
    assert_eq!(jobs.iter().map(|j| &j.id).collect::<Vec<_>>(), [&job.id]);
}

#[test]
fn the_state_list_names_this_trees_stores() {
    assert_eq!(
        state_entries(),
        [
            "config.yaml",
            ".env",
            "auth.json",
            "cron",
            "channel_directory.json",
            "pairing.json",
            "sessions.db",
            "alpha/kanban/boards.json",
            "gateway_state.json",
            "desktop_admissions.db",
            "memory_store.db",
            "retaindb_queue.db",
            "auth/tokens.json",
            "todos.json",
            "webhooks.json",
            "webhook_subscriptions.json",
        ]
    );
}
