use super::*;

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
        payload: json!({}),
    };
    assert!(write_transaction(&state, &dummy).is_err());

    let blocked = UltraFeatureState::new(tmp.path().join("blocked"));
    fs::remove_dir_all(blocked.transactions_dir()).expect("rm dir");
    fs::write(blocked.transactions_dir(), "blocker").expect("write blocker");
    assert!(write_transaction(&blocked, &dummy).is_err());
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
