use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::types::{compute_tree_digest, fingerprints_equal, FileSnapshotEntry, FileSnapshotState};
use super::{
    FileSnapshotRecord, FileSnapshotStore, RestoreOutcome, SnapshotScope,
    FILE_SNAPSHOT_SCHEMA_VERSION,
};
use crate::git_checkpoint::{CheckpointDiffEntry, CheckpointError, CheckpointLimits, DiffStatus};

pub(super) fn make_store(limits: CheckpointLimits) -> (TempDir, TempDir, FileSnapshotStore) {
    let workspace = TempDir::new().expect("workspace tempdir");
    let snapshots = TempDir::new().expect("snapshot tempdir");
    let store = FileSnapshotStore::new(workspace.path(), snapshots.path(), limits);
    (workspace, snapshots, store)
}

pub(super) fn write_ws(root: &Path, rel: &str, body: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(full, body).expect("write workspace file");
}

pub(super) fn read_ws(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).expect("read workspace file")
}

pub(super) fn capture_ws(
    store: &FileSnapshotStore,
    session_id: &str,
    snapshot_id: &str,
) -> FileSnapshotRecord {
    store
        .capture_snapshot(session_id, snapshot_id, SnapshotScope::Workspace, &[])
        .expect("capture workspace snapshot")
}

pub(super) fn confirm_restore(
    store: &FileSnapshotStore,
    session_id: &str,
    target_id: &str,
    restore_paths: Option<&[PathBuf]>,
) -> RestoreOutcome {
    let plan = store
        .plan_restore(session_id, target_id, restore_paths)
        .expect("plan restore");
    store
        .restore_snapshot(
            session_id,
            target_id,
            restore_paths,
            &plan.confirmation_fingerprint,
        )
        .expect("apply confirmed restore")
}

#[test]
fn captures_plain_folder_and_diffs_added_modified_and_deleted_files() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    assert_eq!(store.workspace_root(), workspace.path());
    assert_eq!(store.snapshot_root(), snapshots.path());
    write_ws(workspace.path(), "notes.txt", "version-1\n");
    write_ws(workspace.path(), "nested/data.txt", "orig-data\n");

    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock")
        .as_millis();
    let snap1 = capture_ws(&store, "sess-1", "turn-01");
    assert!(u128::from(snap1.created_at_ms) >= started);
    assert_eq!(snap1.schema_version, FILE_SNAPSHOT_SCHEMA_VERSION);
    assert_eq!(snap1.ref_name(), "file-snapshot/sess-1/turn-01");
    assert!(snap1.complete && snap1.complete_workspace);
    assert_eq!(snap1.sequence, 1);
    assert_eq!(snap1.total_bytes, 20);

    write_ws(workspace.path(), "notes.txt", "version-2\n");
    fs::remove_file(workspace.path().join("nested/data.txt")).expect("delete nested");
    write_ws(workspace.path(), "created.txt", "post-turn\n");

    let snap2 = capture_ws(&store, "sess-1", "turn-02");
    assert_eq!(snap2.sequence, 2);
    let diff = store
        .diff_snapshots("sess-1", "turn-01", "turn-02")
        .expect("diff snapshots");
    assert_eq!(
        diff,
        vec![
            CheckpointDiffEntry {
                path: "created.txt".into(),
                status: DiffStatus::Added,
            },
            CheckpointDiffEntry {
                path: "nested/data.txt".into(),
                status: DiffStatus::Deleted,
            },
            CheckpointDiffEntry {
                path: "notes.txt".into(),
                status: DiffStatus::Modified,
            },
        ]
    );
}

#[test]
fn capture_diff_and_restore_accept_exact_file_and_byte_limits() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits {
        max_files: 1,
        max_file_bytes: 3,
        max_total_bytes: 3,
        ..CheckpointLimits::default()
    });
    write_ws(workspace.path(), "a", "old");
    capture_ws(&store, "limits", "before");
    write_ws(workspace.path(), "a", "new");
    capture_ws(&store, "limits", "after");
    let diff = store
        .diff_snapshots("limits", "before", "after")
        .expect("diff");
    assert_eq!(diff.len(), 1);
    let result = confirm_restore(&store, "limits", "before", None);
    assert_eq!(read_ws(workspace.path(), "a"), "old");
    assert!(result.undo_snapshot_id.starts_with("undo-000003-"));
}

#[test]
fn confirmed_restore_reverts_files_deletes_created_and_supports_undo() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "notes.txt", "version-1\n");
    write_ws(workspace.path(), "nested/data.txt", "orig-data\n");
    capture_ws(&store, "sess-r", "turn-01");

    write_ws(workspace.path(), "notes.txt", "version-2\n");
    fs::remove_file(workspace.path().join("nested/data.txt")).expect("delete nested");
    write_ws(workspace.path(), "created.txt", "post-turn\n");

    let plan_a = store
        .plan_restore("sess-r", "turn-01", None)
        .expect("plan a");
    let plan_b = store
        .plan_restore("sess-r", "turn-01", None)
        .expect("plan b");
    assert_eq!(
        plan_a, plan_b,
        "confirmation fingerprint must be deterministic"
    );
    assert_eq!(plan_a.changes.len(), 3);
    assert_eq!(plan_a.total_restore_bytes, 20);

    let outcome = store
        .restore_snapshot("sess-r", "turn-01", None, &plan_a.confirmation_fingerprint)
        .expect("confirmed restore");
    assert_eq!(outcome.target_snapshot_id, "turn-01");
    assert_eq!(outcome.deleted_paths, vec!["created.txt".to_owned()]);
    assert_eq!(
        outcome.restored_paths,
        vec!["nested/data.txt".to_owned(), "notes.txt".to_owned()]
    );
    assert_eq!(read_ws(workspace.path(), "notes.txt"), "version-1\n");
    assert_eq!(read_ws(workspace.path(), "nested/data.txt"), "orig-data\n");
    assert!(!workspace.path().join("created.txt").exists());

    // Pre-rollback undo snapshot restores the exact pre-rollback state including created.txt.
    confirm_restore(&store, "sess-r", &outcome.undo_snapshot_id, None);
    assert_eq!(read_ws(workspace.path(), "notes.txt"), "version-2\n");
    assert!(!workspace.path().join("nested/data.txt").exists());
    assert_eq!(read_ws(workspace.path(), "created.txt"), "post-turn\n");
}

#[test]
fn rejects_wrong_and_stale_confirmation_fingerprints_without_mutation() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "app.txt", "before\n");
    capture_ws(&store, "sess-fp", "t1");
    write_ws(workspace.path(), "app.txt", "after-1\n");

    let plan = store.plan_restore("sess-fp", "t1", None).expect("plan");
    let wrong_err = store
        .restore_snapshot("sess-fp", "t1", None, "0000")
        .expect_err("short wrong fingerprint must fail");
    assert!(matches!(wrong_err, CheckpointError::WorkspaceDiverged));

    let same_len_wrong = "0".repeat(plan.confirmation_fingerprint.len());
    assert!(!fingerprints_equal(
        &plan.confirmation_fingerprint,
        &same_len_wrong
    ));
    let mismatch_err = store
        .restore_snapshot("sess-fp", "t1", None, &same_len_wrong)
        .expect_err("mismatched 64-hex fingerprint must fail");
    assert!(matches!(mismatch_err, CheckpointError::WorkspaceDiverged));

    write_ws(workspace.path(), "app.txt", "external-edit\n");
    let stale_err = store
        .restore_snapshot("sess-fp", "t1", None, &plan.confirmation_fingerprint)
        .expect_err("stale fingerprint after edit must fail");
    assert!(matches!(stale_err, CheckpointError::WorkspaceDiverged));
    assert_eq!(read_ws(workspace.path(), "app.txt"), "external-edit\n");
    assert_eq!(store.list_snapshots("sess-fp").expect("list").len(), 1);
}

#[test]
fn changing_capture_exclusions_refuses_workspace_restore() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "private/key", "untouched");
    let limited = store
        .clone()
        .with_excluded_dir(workspace.path().join("private"));
    capture_ws(&limited, "session", "t1");
    assert!(matches!(
        store.plan_restore("session", "t1", None),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
    assert_eq!(read_ws(workspace.path(), "private/key"), "untouched");
}

#[test]
fn store_lock_excludes_other_publishers_and_collectors() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    let peer = FileSnapshotStore::new(
        workspace.path(),
        snapshots.path(),
        CheckpointLimits::default(),
    );
    let lock = store.lock_store().expect("lock");
    #[cfg(unix)]
    let _inherited = lock.0.try_clone().expect("inherited descriptor");
    assert!(peer.gc_unreferenced_blobs().is_err());
    assert!(peer.prune_session("peer", &[]).is_err());
    assert!(peer
        .capture_snapshot("peer", "t1", SnapshotScope::Workspace, &[])
        .is_err());
    drop(lock);
    capture_ws(&peer, "peer", "t1");
}

#[test]
fn failed_second_write_recovers_the_first_file() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let paths = [PathBuf::from("a"), PathBuf::from("b")];
    for name in ["a", "b"] {
        write_ws(workspace.path(), name, "before");
    }
    store
        .capture_snapshot("session", "t1", SnapshotScope::ExplicitPaths, &paths)
        .expect("capture");
    for name in ["a", "b"] {
        write_ws(workspace.path(), name, "live");
    }
    let blocked = crate::git_checkpoint::fs_ops::staged_temp_path(workspace.path(), "b");
    fs::create_dir(blocked).expect("block staging");
    let plan = store.plan_restore("session", "t1", None).expect("plan");
    assert!(matches!(
        store.restore_snapshot("session", "t1", None, &plan.confirmation_fingerprint),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    for name in ["a", "b"] {
        assert_eq!(read_ws(workspace.path(), name), "live");
    }
}

#[test]
fn explicit_path_scope_tracks_absent_files_and_preserves_unrelated_files() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "tracked.txt", "v1\n");
    write_ws(workspace.path(), "unrelated.txt", "keep-me\n");

    let explicit = [PathBuf::from("tracked.txt"), PathBuf::from("future.txt")];
    let snap = store
        .capture_snapshot("sess-exp", "t1", SnapshotScope::ExplicitPaths, &explicit)
        .expect("capture explicit");
    assert!(!snap.complete_workspace);
    assert!(matches!(
        snap.entry_map().get("future.txt"),
        Some(FileSnapshotState::Absent)
    ));
    assert!(store
        .diff_snapshots("sess-exp", "t1", "t1")
        .expect("diff absent==absent")
        .is_empty());

    write_ws(workspace.path(), "tracked.txt", "v2\n");
    write_ws(workspace.path(), "future.txt", "created\n");
    write_ws(workspace.path(), "unrelated.txt", "user-edit\n");

    let outside = [PathBuf::from("unrelated.txt")];
    assert!(matches!(
        store.plan_restore("sess-exp", "t1", Some(&outside)),
        Err(CheckpointError::InvalidPath(_))
    ));
    let outcome = confirm_restore(&store, "sess-exp", "t1", None);
    let undo = store
        .load_snapshot("sess-exp", &outcome.undo_snapshot_id)
        .expect("undo");
    assert!(!undo.complete_workspace);
    assert!(!undo.entry_map().contains_key("unrelated.txt"));
    assert_eq!(outcome.restored_paths, vec!["tracked.txt".to_owned()]);
    assert_eq!(outcome.deleted_paths, vec!["future.txt".to_owned()]);
    assert_eq!(read_ws(workspace.path(), "tracked.txt"), "v1\n");
    assert!(!workspace.path().join("future.txt").exists());
    assert_eq!(read_ws(workspace.path(), "unrelated.txt"), "user-edit\n");
}

#[test]
fn subset_restore_paths_and_noop_restore_preserve_untouched_files() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "a.txt", "a1\n");
    write_ws(workspace.path(), "b.txt", "b1\n");
    let s1 = capture_ws(&store, "sess-sub", "t1");
    assert_eq!(store.load_snapshot("sess-sub", "t1").expect("load t1"), s1);

    write_ws(workspace.path(), "a.txt", "a2\n");
    write_ws(workspace.path(), "b.txt", "b2\n");
    assert!(store
        .diff_snapshots("sess-sub", "t1", "t1")
        .expect("self diff")
        .is_empty());

    let subset = [PathBuf::from("a.txt")];
    let result = confirm_restore(&store, "sess-sub", "t1", Some(&subset));
    let undo = store
        .load_snapshot("sess-sub", &result.undo_snapshot_id)
        .expect("undo");
    assert!(!undo.complete_workspace);
    assert_eq!(undo.entries.len(), 1);
    assert_eq!(read_ws(workspace.path(), "a.txt"), "a1\n");
    assert_eq!(read_ws(workspace.path(), "b.txt"), "b2\n");

    let noop = confirm_restore(&store, "sess-sub", "t1", Some(&subset));
    assert!(noop.restored_paths.is_empty() && noop.deleted_paths.is_empty());
}

#[test]
fn tree_digest_distinguishes_executable_flag_and_lists_empty_session() {
    let (_ws, _snapshots, store) = make_store(CheckpointLimits::default());
    assert!(store
        .list_snapshots("missing-sess")
        .expect("empty")
        .is_empty());

    let digest_hex = "a".repeat(64);
    let make_entry = |executable: bool| {
        vec![FileSnapshotEntry {
            path: "run.sh".into(),
            state: FileSnapshotState::Present {
                sha256: digest_hex.clone(),
                byte_len: 10,
                executable,
            },
        }]
    };
    assert_ne!(
        compute_tree_digest(&make_entry(false), true, &[]),
        compute_tree_digest(&make_entry(true), true, &[])
    );
}

#[cfg(unix)]
#[test]
fn unix_permissions_are_owner_only_and_preserve_executable_flag() {
    use std::os::unix::fs::PermissionsExt;

    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    let script = workspace.path().join("tool.sh");
    fs::write(&script, "#!/bin/sh\necho hi\n").expect("write script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod +x");

    let snap = capture_ws(&store, "sess-unix", "t1");
    let sess_dir = snapshots.path().join("sessions/sess-unix");
    let dir_mode = fs::metadata(&sess_dir).expect("meta").permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let manifest_mode = fs::metadata(sess_dir.join("t1.json"))
        .expect("manifest meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(manifest_mode, 0o600);
    assert!(matches!(
        snap.entry_map().get("tool.sh"),
        Some(FileSnapshotState::Present {
            executable: true,
            ..
        })
    ));

    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).expect("chmod -x");
    confirm_restore(&store, "sess-unix", "t1", None);
    let restored_mode = fs::metadata(&script)
        .expect("restored")
        .permissions()
        .mode()
        & 0o111;
    assert_ne!(restored_mode, 0);
}
