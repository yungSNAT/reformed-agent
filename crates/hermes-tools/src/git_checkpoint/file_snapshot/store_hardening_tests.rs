use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::core_tests::{capture_ws, make_store, write_ws};
use super::store_io::{manifest_location, verify_existing_store_subdir, MAX_MANIFEST_BYTES};
use super::types::compute_tree_digest;
use super::walk::normalize_path_with_ancestor;
use super::{FileSnapshotStore, SnapshotScope};
use crate::git_checkpoint::{CheckpointError, CheckpointLimits};

fn create_dir_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("unix dir symlink");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .expect("mklink /J");
        assert!(status.success(), "mklink /J must succeed");
    }
}

#[test]
fn rejects_symlink_escape_for_store_blobs_and_sessions_dirs() {
    let outside = TempDir::new().expect("outside");
    write_ws(outside.path(), "outside.txt", "do-not-delete\n");

    // 1. Symlinked snapshot_root/blobs rejected on capture and GC.
    let (ws1, snaps1, store1) = make_store(CheckpointLimits::default());
    write_ws(ws1.path(), "doc.txt", "hello\n");
    create_dir_link(&snaps1.path().join("blobs"), outside.path());
    assert!(matches!(
        store1.capture_snapshot("sess-1", "t1", SnapshotScope::Workspace, &[]),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    assert!(matches!(
        store1.gc_unreferenced_blobs(),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));

    // 2. Symlinked snapshot_root/sessions rejected on load, list and GC.
    let (_ws2, snaps2, store2) = make_store(CheckpointLimits::default());
    create_dir_link(&snaps2.path().join("sessions"), outside.path());
    assert!(matches!(
        store2.load_snapshot("sess-2", "t1"),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    assert!(matches!(
        store2.list_snapshots("sess-2"),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    assert!(matches!(
        store2.gc_unreferenced_blobs(),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));

    // 3. Symlinked child inside blobs/ rejected during GC.
    let (ws3, snaps3, store3) = make_store(CheckpointLimits::default());
    write_ws(ws3.path(), "a.txt", "data\n");
    capture_ws(&store3, "sess-3", "t1");
    create_dir_link(&snaps3.path().join("blobs").join("ff"), outside.path());
    assert!(matches!(
        store3.gc_unreferenced_blobs(),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    assert!(outside.path().join("outside.txt").exists());
}

#[test]
fn caps_manifest_reads_and_rejects_unsafe_manifest_entry_paths() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "ok.txt", "hello\n");
    let snap = capture_ws(&store, "sess-cap", "t1");
    let (_, mpath) = manifest_location(snapshots.path(), "sess-cap", "t1").expect("mloc");

    // Non-existent session directory cleanly returns ProvenanceMismatch.
    assert!(matches!(
        store.load_snapshot("absent-session", "t1"),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));

    // Tampered manifest with unsafe entry path (even with recomputed tree_digest) is rejected.
    for bad_path in ["/abs/path.txt", "../escape.txt"] {
        let mut tampered = snap.clone();
        tampered.entries[0].path = bad_path.to_owned();
        tampered.tree_digest = compute_tree_digest(
            &tampered.entries,
            tampered.complete_workspace,
            &tampered.excluded_dirs,
        );
        fs::write(&mpath, serde_json::to_vec(&tampered).expect("json")).expect("write tampered");
        assert!(matches!(
            store.load_snapshot("sess-cap", "t1"),
            Err(CheckpointError::ProvenanceMismatch(_))
        ));
    }

    // Padding a valid manifest up to the limit is allowed.
    assert_eq!(MAX_MANIFEST_BYTES, 4_194_304);
    let mut padded = serde_json::to_vec(&snap).expect("json");
    padded.resize(MAX_MANIFEST_BYTES as usize, b' ');
    fs::write(&mpath, padded).expect("manifest at limit");
    assert_eq!(store.load_snapshot("sess-cap", "t1").expect("at cap"), snap);

    // Oversized manifest (> MAX_MANIFEST_BYTES) is rejected on both load and GC.
    let oversize = vec![b' '; (MAX_MANIFEST_BYTES + 1) as usize];
    fs::write(&mpath, &oversize).expect("write oversized manifest");
    assert!(matches!(
        store.load_snapshot("sess-cap", "t1"),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    assert!(matches!(
        store.gc_unreferenced_blobs(),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
}

#[test]
fn manifest_paths_reject_unsafe_names_before_workspace_access() {
    for path in ["", "/child", "dir/", "a\nb", "a\\b"] {
        assert!(matches!(
            super::walk::validate_manifest_entry_path(path),
            Err(CheckpointError::ProvenanceMismatch(message)) if message.starts_with("unsafe path in snapshot manifest:")
        ));
    }
    for path in [".GiT/config", "a:b", "tail.", "tail ", "a//b", "a/./b"] {
        assert!(matches!(
            super::walk::validate_manifest_entry_path(path),
            Err(CheckpointError::ProvenanceMismatch(_))
        ));
    }
}

#[cfg(unix)]
#[test]
fn walk_rejects_a_socket_before_opening_it() {
    let workspace = TempDir::new().expect("workspace");
    let _socket =
        std::os::unix::net::UnixListener::bind(workspace.path().join("sock")).expect("socket");
    let deadline = std::time::Instant::now() + CheckpointLimits::default().command_timeout;
    assert!(matches!(
        super::walk::collect_workspace_files(workspace.path(), &[], 1, deadline),
        Err(CheckpointError::SymlinkOrSpecialFile(path)) if path == "sock"
    ));
}

#[test]
fn creation_errors_other_than_collisions_do_not_reopen_an_entry() {
    let denied = std::io::ErrorKind::PermissionDenied;
    let result = super::store_io::on_collision(denied.into(), |_| Ok(()));
    assert!(matches!(result, Err(CheckpointError::Io(error)) if error.kind() == denied));
}

#[test]
fn a_relative_store_stops_at_the_current_directory() {
    let dir = PathBuf::from(format!(".snapshot-test-{}", uuid::Uuid::new_v4()));
    super::store_io::ensure_private_dir(&dir).expect("relative store");
    fs::remove_dir(dir).expect("empty store");
}

#[test]
fn normalizes_nonexistent_excluded_dirs_before_first_creation() {
    let workspace = TempDir::new().expect("ws");
    let uncreated_store = workspace.path().join(".snapshots_new");
    let uncreated_extra = workspace.path().join(".meta_new/nested");
    assert!(!uncreated_store.exists() && !uncreated_extra.exists());

    let store = FileSnapshotStore::new(
        workspace.path(),
        &uncreated_store,
        CheckpointLimits::default(),
    )
    .with_excluded_dir(&uncreated_extra);
    assert!(store
        .list_snapshots("sess-norm")
        .expect("uncreated snapshot_root list")
        .is_empty());

    // Explicit paths under uncreated snapshot_root or excluded dir must fail BEFORE creation.
    let err_store = store
        .capture_snapshot(
            "sess-norm",
            "t1",
            SnapshotScope::ExplicitPaths,
            &[PathBuf::from(".snapshots_new/file.txt")],
        )
        .expect_err("uncreated snapshot_root must be excluded");
    assert!(matches!(err_store, CheckpointError::InvalidPath(_)));

    let err_extra = store
        .capture_snapshot(
            "sess-norm",
            "t2",
            SnapshotScope::ExplicitPaths,
            &[PathBuf::from(".meta_new/nested/state.json")],
        )
        .expect_err("uncreated excluded dir must be excluded");
    assert!(matches!(err_extra, CheckpointError::InvalidPath(_)));

    // Fallback branch for relative non-existent path with no canonicalizable ancestor.
    let rel_only = Path::new("nonexistent_relative_only_path");
    assert_eq!(normalize_path_with_ancestor(rel_only), rel_only);

    // Non-NotFound metadata error (NUL byte) propagates as Io error cleanly.
    assert!(matches!(
        verify_existing_store_subdir(Path::new("bad\0store"), &[]),
        Err(CheckpointError::Io(_))
    ));
}
