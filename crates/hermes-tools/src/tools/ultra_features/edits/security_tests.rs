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

/// A runtime with one thread for blocking work, so that a test can keep it busy.
fn one_blocking_thread() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

/// Lets every task that can go on do so.
async fn let_tasks_run() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

/// Starts `call`, which edits the file of `lock`, and cancels it once its blocking step waits
/// for the thread of `one_blocking_thread`. Dropping the result frees that thread.
async fn cancel_with_the_edit_queued(
    lock: &Arc<tokio::sync::Mutex<()>>,
    path: &Path,
    call: impl std::future::Future<Output = Result<String, ToolError>> + Send + 'static,
) -> std::sync::mpsc::Sender<()> {
    // The first check in a process reads the profile's settings on the blocking thread.
    hermes_config::tool_guard::check_write(path).await.unwrap();
    let turn = lock.clone().lock_owned().await;
    let holders = Arc::strong_count(lock);
    let caller = tokio::spawn(call);
    while Arc::strong_count(lock) == holders && !caller.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let (free, busy) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || {
        let _ = busy.recv_timeout(std::time::Duration::from_secs(10));
    });
    drop(turn);
    let_tasks_run().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    free
}

#[test]
fn a_cancelled_accept_keeps_its_turn_until_its_status_is_saved() {
    one_blocking_thread().block_on(async {
        let (_tmp, state, target, id) = seed_file_write_txn("old", "new").await;
        let accept = || {
            let (state, params) = (state.clone(), json!({"action": "accept", "id": id}));
            async move { transaction_preview(params, &state).await }
        };
        let lock = file_edit_lock(&target).await;
        let free = cancel_with_the_edit_queued(&lock, &target, accept()).await;
        let second = tokio::spawn(accept());
        let_tasks_run().await;
        drop(free);
        let refused = second.await.unwrap().unwrap_err().to_string();
        assert!(refused.contains("status is 'accepted'"), "{refused}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    });
}

#[test]
fn a_rename_holds_the_file_lock_until_a_cancelled_write_ends() {
    one_blocking_thread().block_on(async {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("lib.rs");
        fs::write(&file, "fn one() {}\n").unwrap();
        let rename =
            json!({"action": "rename_apply", "path": file, "symbol": "one", "replacement": "two"});
        let lock = file_edit_lock(&file).await;
        let free = cancel_with_the_edit_queued(&lock, &file, lsp_inspect(rename)).await;
        assert!(lock.try_lock().is_err());
        drop(free);
        drop(lock.lock().await);
        assert_eq!(fs::read_to_string(&file).unwrap(), "fn two() {}\n");
    });
}

#[tokio::test]
async fn cancelling_an_accept_does_not_split_the_edit_from_its_status() {
    for kind in ["file_write", "content_replace"] {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.txt");
        let status = tmp.path().join("status.txt");
        fs::write(&target, "old").unwrap();
        let txn = PreviewTransaction {
            id: "txn".into(),
            kind: kind.into(),
            status: "accepted".into(),
            created_at: "t0".into(),
            updated_at: "t0".into(),
            payload: json!({
                "path": target, "content": "new", "old_string": "old", "new_string": "new"
            }),
        };
        let lock = file_edit_lock(&target).await;
        let (started, ready) = tokio::sync::oneshot::channel();
        let (finish, release) = std::sync::mpsc::channel();
        let saved = status.clone();
        let caller = tokio::spawn(async move {
            let save = move || {
                started.send(()).unwrap();
                release
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap();
                fs::write(saved, "accepted").map_err(io_err("save"))
            };
            apply_transaction(&txn, save).await
        });
        ready.await.unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(lock.try_lock().is_err());
        finish.send(()).unwrap();
        drop(lock.lock().await);
        assert_eq!(fs::read_to_string(&target).unwrap(), "new", "{kind}");
        assert_eq!(fs::read_to_string(&status).unwrap(), "accepted", "{kind}");
    }
}

/// 2 calls that settle one transaction at the same time: the first wins.
#[tokio::test]
async fn a_transaction_is_settled_once_when_2_calls_overlap() {
    for second in ["accept", "reject"] {
        let tmp = tempfile::tempdir().unwrap();
        let state = UltraFeatureState::new(tmp.path().join("state"));
        let target = tmp.path().join("target.txt");
        fs::write(&target, "a").unwrap();
        let payload = json!({"path": target, "old_string": "a", "new_string": "ab"});
        let create = json!({"action": "create", "kind": "content_replace", "payload": payload});
        let created = transaction_preview(create, &state).await.unwrap();
        let id = serde_json::from_str::<Value>(&created).unwrap()["id"].clone();
        let settle =
            |action: &str| transaction_preview(json!({"action": action, "id": id}), &state);
        let (first, second) = tokio::join!(settle("accept"), settle(second));
        first.unwrap();
        let refused = second.unwrap_err().to_string();
        assert!(refused.contains("status is 'accepted'"), "{refused}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "ab");
    }
}

#[tokio::test]
async fn a_conflict_file_changed_before_its_turn_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("merge.txt");
    fs::write(&path, "<<<<<<< a\nleft\n=======\nright\n>>>>>>> b\n").unwrap();
    let lock = file_edit_lock(&path).await;
    let turn = lock.clone().lock_owned().await;
    let holders = Arc::strong_count(&lock);
    let resolve = json!({"action": "resolve", "path": path, "index": 0, "choice": "ours"});
    let caller = tokio::spawn(resolve_conflict(resolve));
    // The call has read the file once it asks for the lock.
    while Arc::strong_count(&lock) == holders && !caller.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    fs::write(&path, "changed\n").unwrap();
    drop(turn);
    let refused = caller.await.unwrap().unwrap_err().to_string();
    assert!(
        refused.contains("changed while awaiting write guard"),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "changed\n");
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
        save_transaction(&state, &txn).unwrap()().unwrap();
        txn.payload["padding"] = Value::String("x".repeat(size + 1));
        assert!(save_transaction(&state, &txn).is_err());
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
        payload: json!({}),
    };
    assert!(save_transaction(&state, &dummy).is_err());

    let blocked = UltraFeatureState::new(tmp.path().join("blocked"));
    fs::remove_dir_all(blocked.transactions_dir()).expect("rm dir");
    fs::write(blocked.transactions_dir(), "blocker").expect("write blocker");
    assert!(save_transaction(&blocked, &dummy).unwrap()().is_err());
}

#[test]
fn a_conflict_settled_or_moved_since_it_was_found_is_left_alone() {
    let found = "top\n<<<<<<< a\nleft\n=======\nright\n>>>>>>> b\ntail\nmore\nlast\nend\n";
    let conflict = parse_conflicts(Path::new("merge.txt"), found, 0).remove(0);
    let (a, b) = conflict_range(&conflict, found).unwrap();
    assert_eq!(
        (&found[..a], &found[b..]),
        ("top\n", "tail\nmore\nlast\nend\n")
    );
    for now in [
        "top\nleft\ntail\nmore\nlast\nend\n".to_string(),
        format!("new\n{found}"),
        found.replace("left", "changed"),
        found.replace("right", "changed"),
    ] {
        let err = conflict_range(&conflict, &now).unwrap_err().to_string();
        assert!(err.contains("read the conflicts again"), "{now}: {err}");
    }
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
    let guard = HostReadGuard::new();
    let conflicts = find_conflicts(&guard, &link_edit).expect("skip symlink");
    assert!(conflicts.is_empty());
    assert_eq!(guard.skipped.take(), BTreeSet::from([link_edit]));
}

#[tokio::test]
async fn an_unknown_conflict_index_tells_of_the_files_that_could_not_be_read() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let conflict = "<<<<<<< ours\nleft\n=======\nright\n>>>>>>> theirs\n";
    for (file, told) in [
        ("merge.rs", ""),
        ("secret_store.rs", "; files that could not be read: 1"),
    ] {
        fs::write(tmp.path().join(file), conflict).expect("write conflict");
        for action in ["read", "resolve"] {
            let params =
                json!({"action": action, "path": tmp.path(), "index": 1, "choice": "ours"});
            let err = resolve_conflict(params).await.expect_err("no such index");
            let expected = format!("Tool not found: conflict index 1 not found{told}");
            assert_eq!(err.to_string(), expected, "{action}");
        }
    }
    let read = json!({"action": "read", "path": tmp.path(), "index": 0});
    let read = resolve_conflict(read).await.expect("the readable conflict");
    let read: Value = serde_json::from_str(&read).expect("json");
    assert_eq!(read["path"], json!(tmp.path().join("merge.rs")));
    assert_eq!(read["ours"], "left");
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
