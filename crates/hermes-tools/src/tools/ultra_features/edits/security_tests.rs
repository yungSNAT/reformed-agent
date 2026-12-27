// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[tokio::test]
async fn cancelling_a_caller_does_not_release_a_running_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("target.txt");
    let lock = file_edit_lock(&path).await;
    let (started, ready) = tokio::sync::oneshot::channel();
    let (finish, release) = std::sync::mpsc::channel();
    let caller = tokio::spawn(run_file_edit(path, move |_| {
        started.send(()).unwrap();
        release
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        Ok(String::new())
    }));
    ready.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(lock.try_lock().is_err());
    finish.send(()).unwrap();
    drop(lock.lock().await);
}

async fn seed_file_write_txn(
    initial: &str,
    next: &str,
) -> (tempfile::TempDir, UltraFeatureState, PathBuf, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let target = tmp.path().join("target.txt");
    tokio::fs::write(&target, initial).await.expect("seed");
    let created = transaction_preview(
        json!({
            "action": "create",
            "kind": "file_write",
            "payload": {"path": target, "content": next}
        }),
        &state,
    )
    .await
    .expect("create txn");
    let id = serde_json::from_str::<Value>(&created).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();
    (tmp, state, target, id)
}

#[tokio::test]
async fn preview_reserves_space_for_the_final_status_and_timestamp() {
    for action in ["accept", "reject"] {
        let (_tmp, state, target, id) = seed_file_write_txn("old", "new").await;
        let mut txn = read_transaction(&state, &id).unwrap();
        txn.updated_at = "2026-01-01T00:00:00+00:00".into();
        txn.payload["padding"] = json!("");
        let overhead = serde_json::to_vec_pretty(&txn).unwrap().len();
        // One byte for the status and up to ten for fractional seconds.
        let size = 2_097_152 - overhead - 11;
        txn.payload["padding"] = Value::String("x".repeat(size));
        commit_transaction(&state, &txn).unwrap();
        txn.payload["padding"] = Value::String("x".repeat(size + 1));
        assert!(commit_transaction(&state, &txn).is_err());
        transaction_preview(json!({"action": action, "id": id}), &state)
            .await
            .unwrap();
        let saved = read_transaction(&state, &id).unwrap();
        assert_eq!(saved.payload["padding"].as_str().unwrap().len(), size);
        assert_eq!(saved.status, format!("{action}ed"));
        assert_eq!(
            fs::read_to_string(target).unwrap(),
            if action == "accept" { "new" } else { "old" }
        );
    }
}

#[tokio::test]
async fn accepting_an_oversized_legacy_preview_leaves_the_target_untouched() {
    let (_tmp, state, target, id) = seed_file_write_txn("old", "new").await;
    let mut txn = read_transaction(&state, &id).unwrap();
    txn.payload["padding"] = json!("");
    let size = MAX_TRANSACTION_BYTES - serde_json::to_vec(&txn).unwrap().len();
    txn.payload["padding"] = Value::String("x".repeat(size));
    let path = transaction_path(&state, &id);
    fs::write(&path, serde_json::to_vec(&txn).unwrap()).unwrap();
    assert!(
        transaction_preview(json!({"action":"accept","id":id}), &state)
            .await
            .is_err()
    );
    assert_eq!(fs::read_to_string(target).unwrap(), "old");
    assert_eq!(read_transaction(&state, &id).unwrap().status, "pending");
}

#[test]
fn edit_read_limit_includes_the_last_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("target.txt");
    let file = fs::File::create(&path).unwrap();
    file.set_len(16 * 1024 * 1024).unwrap();
    assert_eq!(
        read_edit_text(&path, "read edit").unwrap().len(),
        16 * 1024 * 1024
    );
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    assert!(read_edit_text(&path, "read edit").is_err());
}

#[tokio::test]
async fn transaction_preview_blocks_replay_of_accepted_transaction() {
    let (_tmp, state, target, id) = seed_file_write_txn("initial\n", "first\n").await;
    transaction_preview(json!({"action": "accept", "id": id}), &state)
        .await
        .expect("first accept succeeds");
    assert_eq!(
        tokio::fs::read_to_string(&target).await.expect("read"),
        "first\n"
    );

    tokio::fs::write(&target, "after\n").await.expect("modify");
    for action in ["accept", "reject"] {
        let err = transaction_preview(json!({"action": action, "id": id}), &state)
            .await
            .expect_err("replaying accepted txn must fail");
        assert!(err.to_string().contains("status is 'accepted'"), "{err}");
    }
    assert_eq!(
        tokio::fs::read_to_string(&target).await.expect("untouched"),
        "after\n"
    );
}

#[tokio::test]
async fn transaction_preview_blocks_replay_of_rejected_transaction() {
    let (_tmp, state, target, id) = seed_file_write_txn("keep\n", "replayed\n").await;
    transaction_preview(json!({"action": "reject", "id": id}), &state)
        .await
        .expect("reject pending succeeds");
    let accept = transaction_preview(json!({"action": "accept", "id": id}), &state)
        .await
        .expect_err("accepting rejected must fail");
    assert!(accept.to_string().contains("status is 'rejected'"));
    assert_eq!(
        tokio::fs::read_to_string(&target).await.expect("untouched"),
        "keep\n"
    );
}

#[test]
fn edit_and_transaction_io_enforce_bounds_and_non_regular_refusal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = UltraFeatureState::new(tmp.path().join("state"));

    let missing_edit = read_edit_text(&tmp.path().join("absent.txt"), "read edit")
        .expect_err("missing edit file must fail");
    assert!(missing_edit.to_string().contains("file not found"));

    let dir_edit = tmp.path().join("dir-edit");
    fs::create_dir(&dir_edit).expect("mkdir");
    assert!(read_edit_text(&dir_edit, "read edit").is_err());
    assert!(write_no_follow(&dir_edit, b"x", "write edit").is_err());

    let missing_txn = read_transaction(&state, "absent").expect_err("missing txn must fail");
    assert!(missing_txn.to_string().contains("file not found"));

    let huge_txn = state.transactions_dir().join("huge.json");
    fs::write(&huge_txn, vec![b' '; MAX_TRANSACTION_BYTES + 1]).expect("write huge txn");
    let huge_err = read_transaction_path(&huge_txn).expect_err("oversized txn must fail");
    assert!(huge_err.to_string().contains("maximum allowed size"));

    let dir_txn = state.transactions_dir().join("dir-txn.json");
    fs::create_dir(&dir_txn).expect("mkdir dir-txn");
    let dummy = PreviewTransaction {
        id: "dir-txn".into(),
        kind: "notes".into(),
        status: "pending".into(),
        created_at: "t0".into(),
        updated_at: "t0".into(),
        workspace: None,
        payload: json!({}),
    };
    assert!(commit_transaction(&state, &dummy).is_err());

    let blocked = UltraFeatureState::new(tmp.path().join("blocked"));
    fs::remove_dir_all(blocked.transactions_dir()).expect("rm dir");
    fs::write(blocked.transactions_dir(), "blocker").expect("write blocker");
    assert!(commit_transaction(&blocked, &dummy).is_err());
}

#[tokio::test]
async fn conflict_backup_obstruction_fails_without_modifying_conflict_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let conflict_file = tmp.path().join("merge.txt");
    let original = "<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\n";
    tokio::fs::write(&conflict_file, original)
        .await
        .expect("write conflict");
    let backup_dir = conflict_file.with_extension("hermes-conflict-backup");
    tokio::fs::create_dir(&backup_dir).await.expect("mkdir");

    let err = resolve_conflict(json!({
        "action": "resolve",
        "path": conflict_file,
        "index": 0,
        "choice": "ours"
    }))
    .await
    .expect_err("non-regular backup obstruction must fail");
    assert!(err.to_string().contains("write conflict backup"));
    assert_eq!(
        tokio::fs::read_to_string(&conflict_file)
            .await
            .expect("unchanged"),
        original
    );
}

#[tokio::test]
async fn resolving_away_a_secret_keeps_the_old_text_in_the_backup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let conflict_file = tmp.path().join("merge.txt");
    let secret = format!("sk-{}", "a".repeat(24));
    let original = format!("<<<<<<< ours\n{secret}\n=======\nright\n>>>>>>> theirs\ntail\n");
    tokio::fs::write(&conflict_file, &original)
        .await
        .expect("write conflict");

    resolve_conflict(json!({
        "action": "resolve",
        "path": conflict_file,
        "index": 0,
        "choice": "theirs"
    }))
    .await
    .expect("resolution that removes a secret succeeds");
    assert_eq!(
        tokio::fs::read_to_string(&conflict_file)
            .await
            .expect("resolved"),
        "right\ntail\n"
    );
    let backup = conflict_file.with_extension("hermes-conflict-backup");
    assert_eq!(
        tokio::fs::read_to_string(&backup).await.expect("backup"),
        original
    );
}

#[cfg(unix)]
#[tokio::test]
async fn conflict_backup_and_hash_edit_refuse_symlinks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside = tmp.path().join("outside.txt");
    tokio::fs::write(&outside, "keep").await.expect("seed");

    let conflict_file = tmp.path().join("conflict.txt");
    let original = "<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\n";
    tokio::fs::write(&conflict_file, original)
        .await
        .expect("write conflict");
    let backup_link = conflict_file.with_extension("hermes-conflict-backup");
    tokio::fs::symlink(&outside, &backup_link)
        .await
        .expect("symlink backup");

    let err = resolve_conflict(json!({
        "action": "resolve",
        "path": conflict_file,
        "index": 0,
        "choice": "ours"
    }))
    .await
    .expect_err("symlinked conflict backup must fail");
    assert!(err.to_string().contains("write conflict backup"), "{err}");
    assert_eq!(
        tokio::fs::read_to_string(&outside).await.expect("outside"),
        "keep"
    );
    assert_eq!(
        tokio::fs::read_to_string(&conflict_file)
            .await
            .expect("conflict"),
        original
    );

    let link_edit = tmp.path().join("linked-edit.txt");
    tokio::fs::symlink(&outside, &link_edit)
        .await
        .expect("symlink edit");
    assert!(hash_edit(json!({
        "path": link_edit,
        "old_string": "keep",
        "new_string": "pwnd"
    }))
    .await
    .is_err());
    assert!(find_conflicts(&link_edit).expect("skip symlink").is_empty());
}

#[test]
fn conflict_resources_come_from_the_worktree() {
    let tree = tempfile::tempdir().expect("tempdir");
    let text = "<<<<<<< ours\ntree side\n=======\nother side\n>>>>>>> theirs\n";
    fs::write(tree.path().join("notes.txt"), text).expect("write conflict");
    let found = hermes_core::traits::with_tool_worktree(tree.path().to_path_buf(), || {
        read_conflict_resource("0")
    });
    let found = found.expect("the tree's conflict");
    assert!(found.contains("tree side"), "{found}");
}

#[tokio::test]
async fn a_transaction_applies_only_in_the_workspace_it_was_previewed_in() {
    use hermes_core::traits::with_tool_worktree_async;
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let trees = ["one", "two"].map(|name| tmp.path().join(name));
    for tree in &trees {
        fs::create_dir(tree).expect("create tree");
    }
    let created = with_tool_worktree_async(
        trees[0].clone(),
        transaction_preview(
            json!({"action": "create", "kind": "file_write", "payload": {"path": "a.txt", "content": "new"}}),
            &state,
        ),
    )
    .await
    .expect("create txn");
    let id = serde_json::from_str::<Value>(&created).expect("json")["id"].clone();
    let accept = |tree: &PathBuf| {
        let params = json!({"action": "accept", "id": id});
        with_tool_worktree_async(tree.clone(), transaction_preview(params, &state))
    };
    let refused = accept(&trees[1]).await.expect_err("another workspace");
    assert!(refused.to_string().contains("previewed in"), "{refused}");
    assert!(!trees[1].join("a.txt").exists());
    accept(&trees[0]).await.expect("same workspace");
    assert_eq!(fs::read_to_string(trees[0].join("a.txt")).unwrap(), "new");
}

#[cfg(unix)]
#[tokio::test]
async fn transactions_write_owner_only_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = UltraFeatureState::new(tmp.path().join("state"));
    let created = transaction_preview(
        json!({"action": "create", "kind": "notes", "payload": {}}),
        &state,
    )
    .await
    .expect("create txn");
    let id = serde_json::from_str::<Value>(&created).expect("json")["id"]
        .as_str()
        .expect("id")
        .to_string();
    let mode = tokio::fs::metadata(transaction_path(&state, &id))
        .await
        .expect("stat txn")
        .permissions()
        .mode();
    assert_eq!(mode & 0o700, 0o600);
    assert_eq!(mode & 0o077, 0);
}
