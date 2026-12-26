// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::*;

#[test]
fn mover_validates_destinations_roots_traversal_and_symlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let root_a = tmp.path().join("root_a");
    let root_b = tmp.path().join("root_b");
    let outside = tmp.path().join("outside");
    let dest_a = root_a.join("proj1");
    let file_in_a = root_a.join("not_a_dir.txt");
    fs::create_dir_all(&dest_a).unwrap();
    fs::create_dir_all(&root_b).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(&file_in_a, "plain").unwrap();

    // Mover::new rejects file roots, missing roots, and filesystem roots.
    assert_eq!(
        SessionWorkspaceMover::new(vec![file_in_a.clone()], false).unwrap_err(),
        WorkspaceMoveError::NotADirectory
    );
    assert!(matches!(
        SessionWorkspaceMover::new(vec![tmp.path().join("missing_root")], false).unwrap_err(),
        WorkspaceMoveError::Io(_)
    ));
    let fs_root = root_a.ancestors().last().unwrap().to_path_buf();
    assert_eq!(
        SessionWorkspaceMover::new(vec![fs_root.clone()], false).unwrap_err(),
        WorkspaceMoveError::FilesystemRoot
    );

    let mover = SessionWorkspaceMover::new(vec![root_a.clone(), root_b.clone()], false).unwrap();
    assert_eq!(
        mover.validate_destination(Path::new("")).unwrap_err(),
        WorkspaceMoveError::EmptyDestination
    );
    assert_eq!(
        mover
            .validate_destination(&dest_a.join("..").join("proj1"))
            .unwrap_err(),
        WorkspaceMoveError::PathTraversal
    );
    assert_eq!(
        mover.validate_destination(&file_in_a).unwrap_err(),
        WorkspaceMoveError::NotADirectory
    );
    assert_eq!(
        mover
            .validate_destination(&tmp.path().join("no_such_dir"))
            .unwrap_err(),
        WorkspaceMoveError::NotADirectory
    );
    assert_eq!(
        mover.validate_destination(&fs_root).unwrap_err(),
        WorkspaceMoveError::FilesystemRoot
    );
    assert_eq!(
        mover.validate_destination(&outside).unwrap_err(),
        WorkspaceMoveError::OutsideAllowedRoots
    );
    assert_eq!(
        mover.validate_destination(&dest_a).unwrap(),
        fs::canonicalize(&dest_a).unwrap()
    );

    #[cfg(unix)]
    {
        let escape_link = root_a.join("escape_link");
        std::os::unix::fs::symlink(&outside, &escape_link).unwrap();
        assert_eq!(
            mover.validate_destination(&escape_link).unwrap_err(),
            WorkspaceMoveError::SymlinkEscape
        );

        let inside_link = root_a.join("inside_link");
        std::os::unix::fs::symlink(&dest_a, &inside_link).unwrap();
        assert_eq!(
            mover.validate_destination(&inside_link).unwrap(),
            fs::canonicalize(&dest_a).unwrap()
        );
    }

    // Error Display messages are non-empty and descriptive.
    for err in [
        WorkspaceMoveError::InvalidSessionId,
        WorkspaceMoveError::EmptyDestination,
        WorkspaceMoveError::PathTraversal,
        WorkspaceMoveError::FilesystemRoot,
        WorkspaceMoveError::NotADirectory,
        WorkspaceMoveError::SymlinkEscape,
        WorkspaceMoveError::OutsideAllowedRoots,
        WorkspaceMoveError::CrossRootMove,
        WorkspaceMoveError::Io("disk".into()),
    ] {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn mover_persists_atomically_enforces_cross_root_and_rejects_bad_ids_and_oversized_meta() {
    let tmp = tempfile::tempdir().unwrap();
    let meta_dir = tmp.path().join("meta");
    let root_a = tmp.path().join("root_a");
    let root_b = tmp.path().join("root_b");
    let a1 = root_a.join("a1");
    let a2 = root_a.join("a2");
    let b1 = root_b.join("b1");
    fs::create_dir_all(&a1).unwrap();
    fs::create_dir_all(&a2).unwrap();
    fs::create_dir_all(&b1).unwrap();

    let strict = SessionWorkspaceMover::new(vec![root_a.clone(), root_b.clone()], false).unwrap();
    let sid = "sess_01-a";

    // Session ID boundary validation.
    for bad in ["", "bad/id", "bad id", &"x".repeat(MAX_SESSION_ID_LEN + 1)] {
        assert_eq!(
            strict
                .move_session_workspace(&meta_dir, bad, &a1)
                .unwrap_err(),
            WorkspaceMoveError::InvalidSessionId
        );
    }
    let exact_sid = "s".repeat(MAX_SESSION_ID_LEN);
    assert!(SessionWorkspaceMover::load_record(&meta_dir, &exact_sid)
        .unwrap()
        .is_none());

    // Initial move sets epoch=1 and previous_workspace=None.
    let rec1 = strict.move_session_workspace(&meta_dir, sid, &a1).unwrap();
    assert_eq!(rec1.session_id, sid);
    assert_eq!(rec1.move_epoch, 1);
    assert_eq!(rec1.previous_workspace, None);
    assert_eq!(rec1.workspace, fs::canonicalize(&a1).unwrap());
    assert_eq!(
        SessionWorkspaceMover::load_record(&meta_dir, sid).unwrap(),
        Some(rec1.clone())
    );

    // Same-root move increments epoch and records previous_workspace.
    let rec2 = strict.move_session_workspace(&meta_dir, sid, &a2).unwrap();
    assert_eq!(rec2.move_epoch, 2);
    assert_eq!(rec2.previous_workspace, Some(rec1.workspace.clone()));
    assert_eq!(rec2.workspace, fs::canonicalize(&a2).unwrap());

    // Cross-root move is refused when allow_cross_root == false.
    assert_eq!(
        strict
            .move_session_workspace(&meta_dir, sid, &b1)
            .unwrap_err(),
        WorkspaceMoveError::CrossRootMove
    );

    // Cross-root move succeeds when allow_cross_root == true.
    let permissive =
        SessionWorkspaceMover::new(vec![root_a.clone(), root_b.clone()], true).unwrap();
    let rec3 = permissive
        .move_session_workspace(&meta_dir, sid, &b1)
        .unwrap();
    assert_eq!(rec3.move_epoch, 3);
    assert_eq!(rec3.previous_workspace, Some(rec2.workspace));
    assert_eq!(rec3.workspace, fs::canonicalize(&b1).unwrap());

    // Unscoped mover accepts any valid non-root directory.
    let unscoped = SessionWorkspaceMover::new(Vec::new(), false).unwrap();
    let rec4 = unscoped
        .move_session_workspace(&meta_dir, sid, &a1)
        .unwrap();
    assert_eq!(rec4.move_epoch, 4);

    // Exact MAX_WORKSPACE_META_BYTES metadata file loads cleanly; +1 byte fails.
    let mut exact_payload = serde_json::to_vec(&rec4).unwrap();
    exact_payload.resize(MAX_WORKSPACE_META_BYTES as usize, b' ');
    let exact_path = meta_dir.join("exact_max.workspace.json");
    fs::write(&exact_path, &exact_payload).unwrap();
    assert_eq!(
        SessionWorkspaceMover::load_record(&meta_dir, "exact_max").unwrap(),
        Some(rec4.clone())
    );

    // Oversized or corrupt metadata files fail cleanly.
    let oversized_path = meta_dir.join("oversized.workspace.json");
    fs::write(
        &oversized_path,
        vec![b' '; (MAX_WORKSPACE_META_BYTES as usize) + 1],
    )
    .unwrap();
    assert!(matches!(
        SessionWorkspaceMover::load_record(&meta_dir, "oversized").unwrap_err(),
        WorkspaceMoveError::Io(_)
    ));
    let corrupt_path = meta_dir.join("corrupt.workspace.json");
    fs::write(&corrupt_path, b"{not json").unwrap();
    assert!(matches!(
        SessionWorkspaceMover::load_record(&meta_dir, "corrupt").unwrap_err(),
        WorkspaceMoveError::Io(_)
    ));

    // Direct write_record_atomic failure when target path is a directory triggers temp-file cleanup and Io error.
    let dir_target = meta_dir.join("dir_target.workspace.json");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(matches!(
        write_record_atomic(&meta_dir, "dir_target", &rec4).unwrap_err(),
        WorkspaceMoveError::Io(_)
    ));
    let leftover_tmp = fs::read_dir(&meta_dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
    assert!(
        !leftover_tmp,
        "failed write_record_atomic must remove temp file"
    );

    // Write failure when meta_dir is a regular file returns Io error.
    let file_as_dir = tmp.path().join("meta_file");
    fs::write(&file_as_dir, "blocked").unwrap();
    assert!(matches!(
        strict
            .move_session_workspace(&file_as_dir, "fresh", &a1)
            .unwrap_err(),
        WorkspaceMoveError::Io(_)
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let unreadable = meta_dir.join("unreadable.workspace.json");
        fs::write(&unreadable, b"{}").unwrap();
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
        let res = SessionWorkspaceMover::load_record(&meta_dir, "unreadable");
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(res.unwrap_err(), WorkspaceMoveError::Io(_)));
    }
}

#[tokio::test]
async fn delegation_pause_controller_tracks_epoch_reason_and_bounded_wait() {
    let ctrl = Arc::new(DelegationPauseController::new());
    let sid = "session_pause_1";

    // Invalid session ID is rejected across all state operations.
    assert_eq!(
        ctrl.pause("bad/id", None).unwrap_err(),
        WorkspaceMoveError::InvalidSessionId
    );
    assert_eq!(
        ctrl.resume("bad/id").unwrap_err(),
        WorkspaceMoveError::InvalidSessionId
    );
    assert_eq!(
        ctrl.status("bad/id").unwrap_err(),
        WorkspaceMoveError::InvalidSessionId
    );

    // Default status is unpaused at epoch 0, and wait_until_resumed returns immediately.
    let initial = ctrl.status(sid).unwrap();
    assert!(!initial.paused);
    assert_eq!(initial.epoch, 0);
    assert_eq!(initial.reason, None);
    assert!(!ctrl.is_paused(sid));
    assert!(
        ctrl.wait_until_resumed(sid, Duration::from_millis(50))
            .await
    );

    // Pause with whitespace-only reason normalizes to None; epoch increments to 1.
    let p1 = ctrl.pause(sid, Some("   ")).unwrap();
    assert!(p1.paused);
    assert_eq!(p1.epoch, 1);
    assert_eq!(p1.reason, None);
    assert!(ctrl.is_paused(sid));

    // Pause with multi-byte UTF-8 reason > MAX_PAUSE_REASON_LEN truncates on a char boundary.
    let long_reason = format!("{}é", "a".repeat(MAX_PAUSE_REASON_LEN - 1));
    let p2 = ctrl.pause(sid, Some(&long_reason)).unwrap();
    assert!(p2.paused);
    assert_eq!(p2.epoch, 2);
    assert_eq!(
        p2.reason.as_deref(),
        Some("a".repeat(MAX_PAUSE_REASON_LEN - 1).as_str())
    );

    // Exact MAX_PAUSE_REASON_LEN reason is preserved verbatim.
    let exact_reason = "r".repeat(MAX_PAUSE_REASON_LEN);
    let p3 = ctrl.pause(sid, Some(&exact_reason)).unwrap();
    assert_eq!(p3.epoch, 3);
    assert_eq!(p3.reason.as_deref(), Some(exact_reason.as_str()));
    assert_eq!(ctrl.status(sid).unwrap(), p3);

    // Bounded wait returns false on zero timeout and on short timeout while paused.
    assert!(!ctrl.wait_until_resumed(sid, Duration::ZERO).await);
    assert!(
        !ctrl
            .wait_until_resumed(sid, Duration::from_millis(15))
            .await
    );

    // Concurrent resume wakes bounded waiter and increments epoch to 4.
    let w_ctrl = Arc::clone(&ctrl);
    let waiter =
        tokio::spawn(async move { w_ctrl.wait_until_resumed(sid, Duration::from_secs(2)).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let resumed = ctrl.resume(sid).unwrap();
    assert!(!resumed.paused);
    assert_eq!(resumed.epoch, 4);
    assert_eq!(resumed.reason, None);
    assert!(waiter.await.unwrap());
    assert!(!ctrl.is_paused(sid));
}

#[test]
fn an_empty_meta_dir_is_read_from_the_current_directory() {
    let mut record = tempfile::Builder::new()
        .prefix("sid")
        .suffix(".workspace.json")
        .tempfile_in(".")
        .expect("create a record in the current directory");
    std::io::Write::write_all(&mut record, b"{}").expect("write the record");
    let name = record.path().file_name().expect("file name");
    let session_id = name.to_string_lossy().replace(".workspace.json", "");
    let error = SessionWorkspaceMover::load_record(Path::new(""), &session_id)
        .expect_err("the incomplete record must be found and refused");
    assert!(error.to_string().contains("missing field"), "{error}");
}

#[test]
fn load_record_rejects_non_dir_meta_root_and_non_regular_entries() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let meta_dir = tmp.path().join("meta");
    fs::create_dir_all(&meta_dir).expect("create meta_dir");

    // Existing meta_dir with missing session record returns Ok(None).
    assert_eq!(
        SessionWorkspaceMover::load_record(&meta_dir, "missing_sid").expect("missing returns None"),
        None
    );

    // A regular file standing in for meta_dir is rejected.
    let file_root = tmp.path().join("not_a_dir");
    fs::write(&file_root, b"plain").expect("write file_root");
    assert!(matches!(
        SessionWorkspaceMover::load_record(&file_root, "sid").expect_err("file root rejected"),
        WorkspaceMoveError::Io(_)
    ));

    // A directory standing in for the record file is rejected.
    fs::create_dir_all(meta_dir.join("dir_entry.workspace.json")).expect("create dir entry");
    assert!(matches!(
        SessionWorkspaceMover::load_record(&meta_dir, "dir_entry").expect_err("dir entry rejected"),
        WorkspaceMoveError::Io(_)
    ));
}

#[cfg(unix)]
#[test]
fn load_record_refuses_symlinks_trailing_slashes_and_dangling_links() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let meta_dir = tmp.path().join("meta");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&meta_dir).expect("create meta_dir");
    fs::create_dir_all(&outside).expect("create outside");

    let real_record = outside.join("secret.workspace.json");
    let rec = SessionWorkspaceRecord {
        session_id: "secret".into(),
        workspace: outside.clone(),
        move_epoch: 1,
        previous_workspace: None,
    };
    fs::write(&real_record, serde_json::to_vec(&rec).expect("encode rec")).expect("write rec");

    // Leaf symlink and dangling leaf symlink are refused (never mapped to Ok(None)).
    std::os::unix::fs::symlink(&real_record, meta_dir.join("linked.workspace.json"))
        .expect("leaf symlink");
    std::os::unix::fs::symlink(
        outside.join("gone.json"),
        meta_dir.join("dangling.workspace.json"),
    )
    .expect("dangling leaf symlink");
    for sid in ["linked", "dangling"] {
        assert!(matches!(
            SessionWorkspaceMover::load_record(&meta_dir, sid).expect_err("symlink entry refused"),
            WorkspaceMoveError::Io(_)
        ));
    }

    // Symlinked meta_dir (bare, trailing `/` and trailing `/.`) and dangling meta_dir are refused.
    let linked_meta = tmp.path().join("meta_link");
    std::os::unix::fs::symlink(&outside, &linked_meta).expect("meta_dir symlink");
    let trailing_slash = PathBuf::from(format!("{}/", linked_meta.display()));
    let trailing_dot = linked_meta.join(".");
    let dangling_meta = tmp.path().join("dangling_meta");
    std::os::unix::fs::symlink(tmp.path().join("absent"), &dangling_meta).expect("dangling meta");
    for root in [&linked_meta, &trailing_slash, &trailing_dot, &dangling_meta] {
        assert!(matches!(
            SessionWorkspaceMover::load_record(root, "secret").expect_err("symlink root refused"),
            WorkspaceMoveError::Io(_)
        ));
    }
}

#[cfg(unix)]
#[test]
fn load_record_refuses_fifo_and_allows_symlinked_ancestor_dir() {
    use std::process::Command;

    let tmp = tempfile::tempdir().expect("tempdir");
    let real_parent = tmp.path().join("real_parent");
    let meta_dir = real_parent.join("meta");
    fs::create_dir_all(&meta_dir).expect("create meta_dir");

    // FIFO metadata entry fails immediately via O_NONBLOCK without blocking.
    let fifo_path = meta_dir.join("pipe_sid.workspace.json");
    let mkfifo_ok = Command::new("mkfifo")
        .arg(&fifo_path)
        .status()
        .expect("spawn mkfifo")
        .success();
    assert!(mkfifo_ok, "mkfifo failed for {}", fifo_path.display());
    assert!(matches!(
        SessionWorkspaceMover::load_record(&meta_dir, "pipe_sid").expect_err("fifo refused"),
        WorkspaceMoveError::Io(_)
    ));

    // Symlinked ancestor directory (such as macOS /var -> /private/var) remains permitted.
    let rec = SessionWorkspaceRecord {
        session_id: "anc".into(),
        workspace: real_parent.clone(),
        move_epoch: 1,
        previous_workspace: None,
    };
    fs::write(
        meta_dir.join("anc.workspace.json"),
        serde_json::to_vec(&rec).expect("encode rec"),
    )
    .expect("write anc record");
    let ancestor_link = tmp.path().join("ancestor_link");
    std::os::unix::fs::symlink(&real_parent, &ancestor_link).expect("ancestor symlink");
    assert_eq!(
        SessionWorkspaceMover::load_record(&ancestor_link.join("meta"), "anc")
            .expect("symlinked ancestor loads"),
        Some(rec)
    );
}

#[cfg(windows)]
#[test]
fn load_record_refuses_windows_junctions_and_file_symlinks() {
    use std::process::Command;

    let tmp = tempfile::tempdir().expect("tempdir");
    let meta_dir = tmp.path().join("meta");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&meta_dir).expect("create meta_dir");
    fs::create_dir_all(&outside).expect("create outside");

    let rec = SessionWorkspaceRecord {
        session_id: "sid".into(),
        workspace: outside.clone(),
        move_epoch: 1,
        previous_workspace: None,
    };
    let outside_rec = outside.join("sid.workspace.json");
    fs::write(&outside_rec, serde_json::to_vec(&rec).expect("encode rec")).expect("write rec");

    // Junction meta_dir (bare and with trailing `/.`) is refused even when target holds a record.
    let junction_root = tmp.path().join("meta_junction");
    let status = Command::new("cmd")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction_root)
        .arg(&outside)
        .status()
        .expect("spawn mklink /J");
    assert!(status.success(), "mklink /J failed");
    for root in [&junction_root, &junction_root.join(".")] {
        assert!(matches!(
            SessionWorkspaceMover::load_record(root, "sid").expect_err("junction root refused"),
            WorkspaceMoveError::Io(_)
        ));
    }

    // Opportunistically verify file symlinks when Windows developer mode / privilege allows it.
    let link_entry = meta_dir.join("linked.workspace.json");
    match std::os::windows::fs::symlink_file(&outside_rec, &link_entry) {
        Ok(()) => {
            assert!(matches!(
                SessionWorkspaceMover::load_record(&meta_dir, "linked")
                    .expect_err("file symlink refused"),
                WorkspaceMoveError::Io(_)
            ));
        }
        Err(err) if err.raw_os_error() == Some(1314) => {}
        Err(err) => panic!("unexpected symlink_file error: {err}"),
    }
}
