use std::fs;
use std::path::Path;

use tempfile::TempDir;

use super::core_tests::{capture_ws, make_store, write_ws};
use super::store_io::{blob_location, session_dir};
use super::{FileSnapshotRetention, FileSnapshotState, FileSnapshotStore, SnapshotScope};
use crate::git_checkpoint::{CheckpointError, CheckpointLimits};

fn count_blob_files(snapshot_root: &Path) -> usize {
    let blobs_root = snapshot_root.join("blobs");
    let Ok(prefixes) = fs::read_dir(&blobs_root) else {
        return 0;
    };
    let mut count = 0usize;
    for prefix in prefixes.flatten() {
        if let Ok(entries) = fs::read_dir(prefix.path()) {
            count += entries.flatten().filter(|e| e.path().is_file()).count();
        }
    }
    count
}

#[test]
fn corrupt_scope_or_entries_cannot_expand_restore_or_sweep_blobs() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "a", "original");
    let mut record = capture_ws(&store, "session", "t1");
    let (_, manifest) =
        super::store_io::manifest_location(snapshots.path(), "session", "t1").expect("manifest");
    record.complete_workspace = false;
    fs::write(&manifest, serde_json::to_vec(&record).expect("json")).expect("write");
    assert!(store.plan_restore("session", "t1", None).is_err());
    record.complete_workspace = true;
    record.entries.clear();
    fs::write(&manifest, serde_json::to_vec(&record).expect("json")).expect("write");
    assert!(store.gc_unreferenced_blobs().is_err());
    assert_eq!(count_blob_files(snapshots.path()), 1);
}

fn first_present_sha(record: &super::FileSnapshotRecord) -> &str {
    match &record.entries[0].state {
        FileSnapshotState::Present { sha256, .. } => sha256.as_str(),
        FileSnapshotState::Absent => panic!("expected present entry"),
    }
}

#[test]
fn deduplicates_identical_blobs_across_turns_and_sessions() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "shared.txt", "identical-payload\n");
    let s1 = capture_ws(&store, "sess-a", "t1");
    let s2 = capture_ws(&store, "sess-a", "t2");
    let s3 = capture_ws(&store, "sess-b", "t1");

    assert_eq!(s1.tree_digest, s2.tree_digest);
    assert_eq!(s1.tree_digest, s3.tree_digest);
    assert_eq!(
        count_blob_files(snapshots.path()),
        1,
        "identical content across turns and sessions must store exactly one blob"
    );
}

#[test]
fn zero_limits_disable_both_retention_budgets() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let store = store.with_retention(FileSnapshotRetention {
        max_snapshots: 0,
        max_retained_bytes: 0,
    });
    for id in ["one", "two"] {
        write_ws(workspace.path(), "note", id);
        capture_ws(&store, "session", id);
    }
    assert_eq!(store.list_snapshots("session").expect("retained").len(), 2);
}

#[test]
fn prunes_by_max_snapshot_count_and_collects_unreferenced_blobs() {
    let limits = CheckpointLimits {
        max_retained_turns: 2,
        ..CheckpointLimits::default()
    };
    let (workspace, snapshots, store) = make_store(limits);

    write_ws(workspace.path(), "doc.txt", "payload-1\n");
    let s1 = capture_ws(&store, "sess-cnt", "t1");
    write_ws(workspace.path(), "doc.txt", "payload-2\n");
    capture_ws(&store, "sess-cnt", "t2");
    write_ws(workspace.path(), "doc.txt", "payload-3\n");
    capture_ws(&store, "sess-cnt", "t3");

    let listed: Vec<String> = store
        .list_snapshots("sess-cnt")
        .expect("list")
        .into_iter()
        .map(|r| r.snapshot_id)
        .collect();
    assert_eq!(listed, vec!["t2".to_owned(), "t3".to_owned()]);
    assert_eq!(count_blob_files(snapshots.path()), 2);

    let (_, old_blob) = blob_location(snapshots.path(), first_present_sha(&s1)).expect("blob loc");
    assert!(!old_blob.exists(), "evicted blob must be GC'd");
}

#[test]
fn prunes_by_total_byte_budget_while_respecting_preserve_ids() {
    let (workspace, snapshots, base_store) = make_store(CheckpointLimits::default());
    let store = base_store.with_retention(FileSnapshotRetention {
        max_snapshots: 10,
        max_retained_bytes: 20,
    });

    write_ws(workspace.path(), "f.txt", "aaaaaaaaaa");
    capture_ws(&store, "sess-bytes", "t1");
    write_ws(workspace.path(), "f.txt", "bbbbbbbbbb");
    capture_ws(&store, "sess-bytes", "t2");
    write_ws(workspace.path(), "f.txt", "cccccccccc");
    store
        .capture_snapshot_preserving("sess-bytes", "t3", SnapshotScope::Workspace, &[], &["t1"])
        .expect("t3 preserving t1");

    let ids: Vec<String> = store
        .list_snapshots("sess-bytes")
        .expect("list")
        .into_iter()
        .map(|r| r.snapshot_id)
        .collect();
    assert_eq!(ids, vec!["t1".to_owned(), "t3".to_owned()]);
    assert_eq!(count_blob_files(snapshots.path()), 2);

    let tight = store.with_retention(FileSnapshotRetention {
        max_snapshots: 1,
        max_retained_bytes: 5,
    });
    let outcome = tight
        .prune_session("sess-bytes", &["t1", "t3"])
        .expect("prune preserved");
    assert!(outcome.evicted_snapshot_ids.is_empty());
    assert_eq!(
        tight.list_snapshots("sess-bytes").expect("still 2").len(),
        2
    );
}

#[test]
fn gc_preserves_cross_session_shared_blobs_and_reclaims_orphans() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    assert_eq!(store.gc_unreferenced_blobs().expect("empty gc"), (0, 0));

    write_ws(workspace.path(), "keep.txt", "shared-blob");
    let shared = capture_ws(&store, "sess-1", "t1");
    capture_ws(&store, "sess-2", "t1");

    write_ws(workspace.path(), "keep.txt", "updated-blob");
    let capped = store.clone().with_retention(FileSnapshotRetention {
        max_snapshots: 1,
        max_retained_bytes: 0,
    });
    capture_ws(&capped, "sess-1", "t2");

    let (_, shared_blob) =
        blob_location(snapshots.path(), first_present_sha(&shared)).expect("shared loc");
    assert!(
        shared_blob.exists(),
        "shared blob must survive sess-1 eviction"
    );

    let orphan_hex = "f".repeat(64);
    let (orphan_dir, orphan_path) = blob_location(snapshots.path(), &orphan_hex).expect("orphan");
    fs::create_dir_all(&orphan_dir).expect("mkdir orphan");
    fs::write(&orphan_path, b"orphan-data").expect("write orphan");
    fs::write(snapshots.path().join("sessions/ignored.txt"), b"x").expect("stray file");
    let s1_dir = session_dir(snapshots.path(), "sess-1").expect("s1 dir");
    fs::write(s1_dir.join("note.txt"), b"ignore").expect("non-json");
    assert_eq!(store.list_snapshots("sess-1").expect("list").len(), 1);

    let (removed, reclaimed) = store.gc_unreferenced_blobs().expect("gc orphan");
    assert_eq!(removed, 1);
    assert_eq!(reclaimed, 11);
    assert!(!orphan_path.exists());
    assert!(!orphan_dir.exists(), "empty prefix dir must be removed");
}

#[test]
fn gc_fails_closed_on_corrupt_manifest() {
    let workspace = TempDir::new().expect("ws");
    let snapshots = TempDir::new().expect("snaps");
    let store = FileSnapshotStore::new(
        workspace.path(),
        snapshots.path(),
        CheckpointLimits::default(),
    );
    let sdir = session_dir(snapshots.path(), "sess-corrupt").expect("sdir");
    fs::create_dir_all(&sdir).expect("mkdir sdir");
    fs::write(sdir.join("broken.json"), b"{corrupt").expect("write corrupt");

    let err = store
        .gc_unreferenced_blobs()
        .expect_err("corrupt manifest must abort GC");
    assert!(matches!(err, CheckpointError::ProvenanceMismatch(_)));
}
