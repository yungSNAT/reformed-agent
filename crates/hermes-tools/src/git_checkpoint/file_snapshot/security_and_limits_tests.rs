use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::core_tests::{capture_ws, make_store, write_ws};
use super::store_io::{
    blob_location, create_single_private_dir, ensure_private_dir, manifest_location,
    validate_sha256_hex, write_blob_dedup,
};
use super::walk::validate_snapshot_rel_path;
use super::{FileSnapshotRecord, FileSnapshotState, FileSnapshotStore, SnapshotScope};
use crate::git_checkpoint::{CheckpointError, CheckpointLimits};

fn assert_manifest_rejected(mpath: &Path, payload: &[u8], store: &FileSnapshotStore) {
    fs::write(mpath, payload).expect("write tampered manifest");
    assert!(matches!(
        store.load_snapshot("sess-m", "t1"),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
}

#[test]
fn rejects_traversal_absolute_control_chars_and_git_internals() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), ".git/config", "internal\n");
    write_ws(workspace.path(), ".hermes-cp-restore-stale.tmp", "tmp\n");
    write_ws(workspace.path(), "ok.txt", "safe\n");

    let snap = capture_ws(&store, "sess-sec", "t1");
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].path, "ok.txt");

    let bad_paths = [
        PathBuf::from("../escape.txt"),
        PathBuf::from("sub/../../escape.txt"),
        workspace.path().join("ok.txt"),
        PathBuf::from(".git/config"),
        PathBuf::from("bad\x00name.txt"),
        PathBuf::from("bad\nname.txt"),
        PathBuf::from("bad\x1fname.txt"),
        PathBuf::from("CON.txt"),
    ];
    for bad in bad_paths {
        let err = store
            .capture_snapshot(
                "sess-sec",
                "t-bad",
                SnapshotScope::ExplicitPaths,
                std::slice::from_ref(&bad),
            )
            .expect_err("unsafe path must be rejected");
        assert!(matches!(err, CheckpointError::InvalidPath(_)));
    }
}

#[test]
fn rejects_non_utf8_and_platform_specific_unsafe_paths() {
    let workspace = TempDir::new().expect("ws");
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        let bad_utf8 = PathBuf::from(OsString::from_wide(&[0x0061, 0xd800]));
        assert!(matches!(
            validate_snapshot_rel_path(workspace.path(), &bad_utf8, &[]),
            Err(CheckpointError::InvalidPath(_))
        ));
    }
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let bad_utf8 = Path::new(OsStr::from_bytes(&[0x61, 0xff]));
        assert!(matches!(
            validate_snapshot_rel_path(workspace.path(), bad_utf8, &[]),
            Err(CheckpointError::InvalidPath(_))
        ));
        assert!(matches!(
            validate_snapshot_rel_path(workspace.path(), Path::new("dir\\file.txt"), &[]),
            Err(CheckpointError::InvalidPath(_))
        ));
    }
}

#[test]
fn excludes_embedded_snapshot_root_and_extra_excluded_dirs() {
    let workspace = TempDir::new().expect("ws");
    let embedded_store = workspace.path().join(".snapshots");
    let embedded_meta = workspace.path().join(".meta");
    write_ws(workspace.path(), ".meta/state.json", "{}\n");
    write_ws(workspace.path(), "doc.txt", "hello\n");

    let store = FileSnapshotStore::new(
        workspace.path(),
        &embedded_store,
        CheckpointLimits::default(),
    )
    .with_excluded_dir(&embedded_meta);
    let snap = capture_ws(&store, "sess-emb", "t1");
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].path, "doc.txt");

    let meta_err = store
        .capture_snapshot(
            "sess-emb",
            "t2",
            SnapshotScope::ExplicitPaths,
            &[PathBuf::from(".meta/state.json")],
        )
        .expect_err("excluded dir explicit path must fail");
    assert!(matches!(meta_err, CheckpointError::InvalidPath(_)));
}

#[test]
fn rejects_symlinks_and_reparse_points_during_walk_and_capture() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let outside = TempDir::new().expect("outside");
    write_ws(outside.path(), "outside.txt", "outside-data\n");

    #[cfg(unix)]
    {
        let link = workspace.path().join("escape_link");
        std::os::unix::fs::symlink(outside.path().join("outside.txt"), &link).expect("symlink");
        let err = store
            .capture_snapshot("sess-sym", "t1", SnapshotScope::Workspace, &[])
            .expect_err("symlink in walk must fail");
        assert!(matches!(err, CheckpointError::SymlinkOrSpecialFile(_)));
    }
    #[cfg(windows)]
    {
        let link_dir = workspace.path().join("escape_junc");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link_dir)
            .arg(outside.path())
            .status()
            .expect("mklink junction");
        assert!(status.success(), "mklink /J must succeed");
        let err = store
            .capture_snapshot("sess-sym", "t1", SnapshotScope::Workspace, &[])
            .expect_err("junction in walk must fail");
        assert!(matches!(err, CheckpointError::SymlinkOrSpecialFile(_)));
    }
}

#[test]
fn enforces_capture_size_and_total_byte_limits() {
    let limits = CheckpointLimits {
        max_files: 2,
        max_file_bytes: 8,
        max_total_bytes: 12,
        ..CheckpointLimits::default()
    };
    let (workspace, _snapshots, store) = make_store(limits);

    write_ws(workspace.path(), "big.txt", "123456789");
    let big_err = store
        .capture_snapshot("sess-lim", "t1", SnapshotScope::Workspace, &[])
        .expect_err("oversize file must fail");
    assert!(matches!(big_err, CheckpointError::FileTooLarge { .. }));
    fs::remove_file(workspace.path().join("big.txt")).expect("rm big");

    write_ws(workspace.path(), "a.txt", "1234567");
    write_ws(workspace.path(), "b.txt", "1234567");
    assert!(matches!(
        store.capture_snapshot("sess-lim", "t2", SnapshotScope::Workspace, &[]),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
}

#[test]
fn enforces_capture_file_count_and_timeout_limits() {
    let limits = CheckpointLimits {
        max_files: 2,
        ..CheckpointLimits::default()
    };
    let (workspace, snapshots, store) = make_store(limits);
    write_ws(workspace.path(), "a.txt", "12");
    write_ws(workspace.path(), "b.txt", "12");
    write_ws(workspace.path(), "c.txt", "12");
    assert!(matches!(
        store.capture_snapshot("sess-cnt", "t1", SnapshotScope::Workspace, &[]),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    let three = [
        PathBuf::from("a.txt"),
        PathBuf::from("b.txt"),
        PathBuf::from("c.txt"),
    ];
    assert!(matches!(
        store.capture_snapshot("sess-cnt", "t2", SnapshotScope::ExplicitPaths, &three),
        Err(CheckpointError::BudgetExceeded { .. })
    ));

    let timed = FileSnapshotStore::new(
        workspace.path(),
        snapshots.path(),
        CheckpointLimits {
            command_timeout: Duration::ZERO,
            ..CheckpointLimits::default()
        },
    );
    assert!(matches!(
        timed.capture_snapshot("sess-cnt", "t3", SnapshotScope::Workspace, &[]),
        Err(CheckpointError::TimedOut)
    ));
}

#[test]
fn enforces_diff_and_restore_budgets() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "a.txt", "12345678");
    write_ws(workspace.path(), "b.txt", "12345678");
    capture_ws(&store, "sess-b", "t1");
    write_ws(workspace.path(), "a.txt", "changed-a");
    write_ws(workspace.path(), "b.txt", "changed-b");
    capture_ws(&store, "sess-b", "t2");

    let with_limits = |limits| FileSnapshotStore::new(workspace.path(), snapshots.path(), limits);
    let tight_files = with_limits(CheckpointLimits {
        max_files: 1,
        ..CheckpointLimits::default()
    });
    assert!(matches!(
        tight_files.diff_snapshots("sess-b", "t1", "t2"),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    assert!(matches!(
        tight_files.plan_restore("sess-b", "t1", None),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    let both = [PathBuf::from("a.txt"), PathBuf::from("b.txt")];
    assert!(matches!(
        tight_files.plan_restore("sess-b", "t1", Some(&both)),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
    write_ws(workspace.path(), "a.txt", "x");
    let tight_file = with_limits(CheckpointLimits {
        max_file_bytes: 4,
        ..CheckpointLimits::default()
    });
    assert!(matches!(
        tight_file.plan_restore("sess-b", "t1", Some(&[PathBuf::from("a.txt")])),
        Err(CheckpointError::FileTooLarge { .. })
    ));
    let tight_total = with_limits(CheckpointLimits {
        max_total_bytes: 10,
        ..CheckpointLimits::default()
    });
    assert!(matches!(
        tight_total.plan_restore("sess-b", "t1", None),
        Err(CheckpointError::BudgetExceeded { .. })
    ));
}

#[test]
fn detects_corrupted_and_missing_blobs() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "a.txt", "12345678");
    let snap = capture_ws(&store, "sess-blob", "t1");
    write_ws(workspace.path(), "a.txt", "modified");

    let sha = match &snap.entries[0].state {
        FileSnapshotState::Present { sha256, .. } => sha256.clone(),
        FileSnapshotState::Absent => panic!("expected present entry"),
    };
    let (blob_dir, blob_file) = blob_location(snapshots.path(), &sha).expect("blob loc");
    fs::write(&blob_file, b"tampered").expect("corrupt blob");
    assert!(matches!(
        store.plan_restore("sess-blob", "t1", None),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
    assert!(matches!(
        write_blob_dedup(snapshots.path(), b"12345678", 1024),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));

    fs::remove_file(&blob_file).expect("delete blob");
    assert!(matches!(
        store.plan_restore("sess-blob", "t1", None),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
    fs::remove_dir_all(&blob_dir).expect("delete blob prefix dir");
    assert!(matches!(
        store.plan_restore("sess-blob", "t1", None),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
}

#[test]
fn rejects_manifest_tampering_and_invalid_digests() {
    let (workspace, snapshots, store) = make_store(CheckpointLimits::default());
    write_ws(workspace.path(), "a.txt", "alpha");
    write_ws(workspace.path(), "b.txt", "beta");
    let snap: FileSnapshotRecord = capture_ws(&store, "sess-m", "t1");

    assert!(matches!(
        store.load_snapshot("sess-m", "missing"),
        Err(CheckpointError::ProvenanceMismatch(_))
    ));
    for invalid in ["NOT-HEX", "abcd", &"A".repeat(64)] {
        assert!(matches!(
            validate_sha256_hex(invalid),
            Err(CheckpointError::ProvenanceMismatch(_))
        ));
    }

    let (_, mpath) = manifest_location(snapshots.path(), "sess-m", "t1").expect("mloc");
    assert_manifest_rejected(&mpath, b"{bad", &store);

    let mut unsorted = snap.clone();
    unsorted.entries.reverse();
    assert_manifest_rejected(
        &mpath,
        &serde_json::to_vec(&unsorted).expect("json"),
        &store,
    );

    let mut bad_tree = snap.clone();
    bad_tree.tree_digest = "0".repeat(64);
    assert_manifest_rejected(
        &mpath,
        &serde_json::to_vec(&bad_tree).expect("json"),
        &store,
    );

    let other_ws = TempDir::new().expect("other ws");
    let mut foreign = snap;
    foreign.workspace_root = other_ws.path().to_path_buf();
    assert_manifest_rejected(&mpath, &serde_json::to_vec(&foreign).expect("json"), &store);
}

#[test]
fn handles_store_directory_errors_and_rejects_filesystem_root() {
    let (_ws, snapshots, _store) = make_store(CheckpointLimits::default());
    let blocker = snapshots.path().join("blocker.file");
    fs::write(&blocker, "x").expect("write blocker");

    assert!(matches!(
        ensure_private_dir(&blocker),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    create_single_private_dir(snapshots.path()).expect("already exists ok");
    assert!(matches!(
        create_single_private_dir(&blocker.join("child")),
        Err(CheckpointError::Io(_))
    ));

    let root_store = FileSnapshotStore::new(
        Path::new(std::path::MAIN_SEPARATOR_STR),
        snapshots.path(),
        CheckpointLimits::default(),
    );
    assert!(matches!(
        root_store.list_snapshots("sess-root"),
        Err(CheckpointError::InvalidPath(_))
    ));
}
