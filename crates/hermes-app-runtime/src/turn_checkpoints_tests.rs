use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hermes_tools::git_checkpoint::{CheckpointLimits, DiffStatus};

use super::{
    RecoveryAction, RevertJournal, RevertJournalState, TurnCheckpointCoordinator,
    TurnCheckpointError,
};

fn init_git_repo(dir: &Path) {
    for args in [
        &["init"][..],
        &["config", "user.email", "test@example.com"],
        &["config", "user.name", "Test User"],
        &["config", "commit.gpgsign", "false"],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git init/config");
        assert!(out.status.success(), "{:?}", out);
    }
    fs::write(dir.join("notes.txt"), "v1\n").expect("write v1");
    for args in [&["add", "."][..], &["commit", "-m", "init"]] {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git add/commit");
        assert!(out.status.success(), "{:?}", out);
    }
}

#[test]
fn capture_diff_and_coordinated_revert_restore_workspace_and_history() {
    let repo = tempfile::tempdir().expect("repo tempdir");
    let journals = tempfile::tempdir().expect("journal tempdir");
    init_git_repo(repo.path());

    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-1",
        CheckpointLimits::default(),
    )
    .expect("coordinator");

    coord
        .capture_turn_checkpoint("turn-1", 2, &[])
        .expect("turn-1");
    fs::write(repo.path().join("notes.txt"), "v2\n").expect("write v2");
    fs::write(repo.path().join("added.txt"), "new\n").expect("write added");
    coord
        .capture_turn_checkpoint("turn-2", 4, &[PathBuf::from("added.txt")])
        .expect("turn-2");
    assert_eq!(coord.entries().len(), 2);
    assert!(coord.list_persisted_refs().expect("refs").len() >= 2);

    let diff = coord.diff_turns("turn-1", "turn-2").expect("diff");
    assert!(diff
        .iter()
        .any(|d| d.path == "notes.txt" && d.status == DiffStatus::Modified));
    assert!(diff
        .iter()
        .any(|d| d.path == "added.txt" && d.status == DiffStatus::Added));

    let mut history_len = 4usize;
    let outcome = coord
        .revert_to_turn("turn-1", 0, None, None, |target_len| {
            history_len = target_len;
            Ok(())
        })
        .expect("revert succeeds");
    assert_eq!(outcome.target_turn_id, "turn-1");
    assert_eq!(outcome.truncated_to_messages, 2);
    assert_eq!(history_len, 2);
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v1\n"
    );
    assert!(!repo.path().join("added.txt").exists());
    assert!(!coord.journal_path().exists());
    assert_eq!(coord.entries().len(), 1);
}

#[test]
fn enforces_guards_locks_ownership_and_crash_recovery() {
    let repo = tempfile::tempdir().expect("repo tempdir");
    let journals = tempfile::tempdir().expect("journal tempdir");
    init_git_repo(repo.path());

    assert!(matches!(
        TurnCheckpointCoordinator::new(
            repo.path(),
            journals.path(),
            "../bad",
            CheckpointLimits::default()
        ),
        Err(TurnCheckpointError::InvalidIdentifier(_))
    ));

    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-2",
        CheckpointLimits::default(),
    )
    .expect("coordinator");
    assert!(coord
        .recover_interrupted_revert(0, |_| Ok(()))
        .expect("no journal")
        .is_none());
    assert!(matches!(
        coord.recover_interrupted_revert(1, |_| Ok(())),
        Err(TurnCheckpointError::ActiveToolCalls(1))
    ));

    assert!(matches!(
        coord.capture_turn_checkpoint("../bad", 1, &[]),
        Err(TurnCheckpointError::InvalidIdentifier(_))
    ));
    assert!(matches!(
        coord.capture_turn_checkpoint("sys-backup-1", 1, &[]),
        Err(TurnCheckpointError::InvalidIdentifier(_))
    ));
    coord
        .capture_turn_checkpoint("turn-1", 4, &[])
        .expect("turn-1");
    assert!(matches!(
        coord.capture_turn_checkpoint("turn-1", 6, &[]),
        Err(TurnCheckpointError::DuplicateTurn(_))
    ));
    assert!(matches!(
        coord.capture_turn_checkpoint("turn-2", 2, &[]),
        Err(TurnCheckpointError::NonMonotonicHistory { .. })
    ));
    assert!(matches!(
        coord.diff_turns("missing", "turn-1"),
        Err(TurnCheckpointError::UnknownTurn(_))
    ));
    assert!(matches!(
        coord.diff_turns("turn-1", "missing"),
        Err(TurnCheckpointError::UnknownTurn(_))
    ));
    assert!(matches!(
        coord.revert_to_turn("turn-1", 1, None, None, |_| Ok(())),
        Err(TurnCheckpointError::ActiveToolCalls(1))
    ));
    assert!(matches!(
        coord.revert_to_turn("missing", 0, None, None, |_| Ok(())),
        Err(TurnCheckpointError::UnknownTurn(_))
    ));

    // OS-backed exclusive lock prevents concurrent revert/recovery whilst auto-releasing on drop/crash.
    let held_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(coord.lock_path())
        .expect("open lock");
    held_lock.try_lock().expect("acquire external OS lock");
    assert!(matches!(
        coord.revert_to_turn("turn-1", 0, None, None, |_| Ok(())),
        Err(TurnCheckpointError::OperationInProgress(_))
    ));
    drop(held_lock);

    // Failed history truncation leaves WorkspaceRestored journal; recovery truncates BOTH history and entries.
    fs::write(repo.path().join("notes.txt"), "v2\n").expect("write v2");
    coord
        .capture_turn_checkpoint("turn-2", 6, &[])
        .expect("turn-2");
    let turn1_rec = coord.entries()[0].record.clone();
    let turn2_rec = coord.entries()[1].record.clone();
    let err = coord
        .revert_to_turn("turn-1", 0, None, None, |_| Err("db locked".into()))
        .expect_err("truncation failure returns error");
    assert!(matches!(
        err,
        TurnCheckpointError::HistoryTruncationFailed(_)
    ));
    assert!(coord.journal_path().exists());
    assert!(matches!(
        coord.revert_to_turn("turn-1", 0, None, None, |_| Ok(())),
        Err(TurnCheckpointError::UnresolvedJournal(_))
    ));
    assert!(matches!(
        coord.capture_turn_checkpoint("turn-3", 8, &[]),
        Err(TurnCheckpointError::UnresolvedJournal(_))
    ));

    let mut recovered_len = 6usize;
    let action = coord
        .recover_interrupted_revert(0, |n| {
            recovered_len = n;
            Ok(())
        })
        .expect("recovery succeeds");
    assert_eq!(
        action,
        Some(RecoveryAction::CompletedHistoryTruncation { message_count: 4 })
    );
    assert_eq!(recovered_len, 4);
    assert_eq!(coord.entries().len(), 1);
    assert!(coord.diff_turns("turn-1", "turn-2").is_err());

    // Explicit-path Pending journal recovers ONLY its recorded effective_paths (unrelated file untouched).
    fs::write(repo.path().join("unrelated.txt"), "keep\n").expect("write unrelated");
    let pending_journal = RevertJournal {
        session_id: "sess-2".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 4,
        effective_paths: vec![PathBuf::from("notes.txt")],
        target_record: turn1_rec.clone(),
        pre_revert_backup: turn2_rec.clone(),
        state: RevertJournalState::Pending,
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&pending_journal).expect("json"),
    )
    .expect("write pending");
    assert!(matches!(
        coord
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("pending recovery"),
        Some(RecoveryAction::RolledBackPending { .. })
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v2\n"
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("unrelated.txt")).expect("read"),
        "keep\n"
    );

    // Ownership mismatch rejected without deleting journal.
    let mut foreign = pending_journal.clone();
    foreign.session_id = "other-session".into();
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&foreign).expect("json"),
    )
    .expect("write");
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));
    assert!(coord.journal_path().exists());

    let mut diff_wt = pending_journal.clone();
    diff_wt.target_record.worktree_root = PathBuf::from("/other/worktree");
    diff_wt.pre_revert_backup.worktree_root = PathBuf::from("/other/worktree");
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&diff_wt).expect("json"),
    )
    .expect("write");
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));

    let mut wrong_turn_id = pending_journal.clone();
    wrong_turn_id.target_turn_id = "turn-other".into();
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&wrong_turn_id).expect("json"),
    )
    .expect("write");
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));

    let mut wrong_msg_count = pending_journal.clone();
    wrong_msg_count.target_message_count = 99;
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&wrong_msg_count).expect("json"),
    )
    .expect("write");
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));

    // Stale Completed/Aborted journals are cleaned up.
    for state in [RevertJournalState::Completed, RevertJournalState::Aborted] {
        let mut stale = pending_journal.clone();
        stale.state = state;
        fs::write(
            coord.journal_path(),
            serde_json::to_vec(&stale).expect("json"),
        )
        .expect("write");
        assert_eq!(
            coord
                .recover_interrupted_revert(0, |_| Ok(()))
                .expect("clean"),
            Some(RecoveryAction::CleanedStaleJournal)
        );
    }

    // Pre-mutation drift rejection (expected tree differs from workspace) aborts and cleans
    // the journal without requiring subsequent rollback.
    assert!(matches!(
        coord.revert_to_turn(
            "turn-1",
            0,
            Some(&pending_journal.target_record.tree_oid),
            Some(&[PathBuf::from("notes.txt")]),
            |_| Ok(())
        ),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert!(!coord.journal_path().exists());
    assert_eq!(
        coord
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("no recovery after pre-mutation drift"),
        None
    );

    // Malformed journal JSON & Display formatting coverage.
    fs::write(coord.journal_path(), b"{not-json").expect("write corrupt journal");
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalIo(_))
    ));
    let _ = fs::remove_file(coord.journal_path());

    for e in [
        TurnCheckpointError::InvalidIdentifier("x".into()),
        TurnCheckpointError::DuplicateTurn("t".into()),
        TurnCheckpointError::NonMonotonicHistory {
            last: 2,
            attempted: 1,
        },
        TurnCheckpointError::UnknownTurn("u".into()),
        TurnCheckpointError::ActiveToolCalls(2),
        TurnCheckpointError::OperationInProgress(coord.lock_path()),
        TurnCheckpointError::UnresolvedJournal(coord.journal_path()),
        TurnCheckpointError::JournalOwnershipMismatch("m".into()),
        TurnCheckpointError::from(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "d",
        )),
        TurnCheckpointError::Checkpoint("cp".into()),
        TurnCheckpointError::HistoryTruncationFailed("tr".into()),
    ] {
        assert!(!e.to_string().is_empty());
    }
}

#[test]
fn cold_start_recovery_validates_persisted_boundary_and_drift_preserves_external_edit() {
    let repo = tempfile::tempdir().expect("repo tempdir");
    init_git_repo(repo.path());
    let nested_journal_dir = repo.path().join(".nested/a/b/c");
    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        &nested_journal_dir,
        "sess-cold",
        CheckpointLimits::default(),
    )
    .expect("coordinator");

    let turn1 = coord
        .capture_turn_checkpoint("turn-1", 4, &[PathBuf::from("notes.txt")])
        .expect("turn-1")
        .clone();
    fs::write(repo.path().join("notes.txt"), "v2\n").expect("write v2");
    let turn2 = coord
        .capture_turn_checkpoint("turn-2", 9, &[PathBuf::from("notes.txt")])
        .expect("turn-2")
        .clone();
    assert!(nested_journal_dir.exists());

    // Single-component relative parent resolves to "." rather than empty path.
    assert_eq!(
        super::journal::parent_dir_for_sync(Path::new("rel-dir")),
        Path::new(".")
    );
    assert_eq!(
        super::journal::parent_dir_for_sync(Path::new("a/b")),
        Path::new("a")
    );

    // Cold-start coordinator rejects tampered target_message_count in WorkspaceRestored
    // without invoking truncate_history.
    let mut tampered = RevertJournal {
        session_id: "sess-cold".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 99,
        effective_paths: vec![PathBuf::from("notes.txt")],
        target_record: turn1.record.clone(),
        pre_revert_backup: turn2.record.clone(),
        state: RevertJournalState::WorkspaceRestored,
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&tampered).expect("json"),
    )
    .expect("write tampered");

    let mut fresh = TurnCheckpointCoordinator::new(
        repo.path(),
        &nested_journal_dir,
        "sess-cold",
        CheckpointLimits::default(),
    )
    .expect("fresh");
    let mut truncate_called = false;
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| {
            truncate_called = true;
            Ok(())
        }),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));
    assert!(!truncate_called, "tampered cold-start must not truncate");

    // Valid cold-start WorkspaceRestored succeeds, syncs in-memory entries, and preserves
    // turn-1 when capturing a subsequent turn-3 (no manifest truncation loss).
    tampered.target_message_count = 4;
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&tampered).expect("json"),
    )
    .expect("write valid");
    let mut truncated_to = None;
    assert_eq!(
        fresh
            .recover_interrupted_revert(0, |n| {
                truncated_to = Some(n);
                Ok(())
            })
            .expect("valid cold-start recovery"),
        Some(RecoveryAction::CompletedHistoryTruncation { message_count: 4 })
    );
    assert_eq!(truncated_to, Some(4));
    assert_eq!(fresh.entries().len(), 1);
    assert_eq!(fresh.entries()[0].turn_id, "turn-1");
    assert!(matches!(
        fresh.capture_turn_checkpoint("turn-1", 5, &[PathBuf::from("notes.txt")]),
        Err(TurnCheckpointError::DuplicateTurn(_))
    ));
    assert!(matches!(
        fresh.capture_turn_checkpoint("turn-bad-order", 2, &[PathBuf::from("notes.txt")]),
        Err(TurnCheckpointError::NonMonotonicHistory { .. })
    ));
    fresh
        .capture_turn_checkpoint("turn-3", 6, &[PathBuf::from("notes.txt")])
        .expect("capture turn-3 after cold-start recovery");
    assert_eq!(fresh.entries().len(), 2);
    assert_eq!(fresh.entries()[0].turn_id, "turn-1");
    assert_eq!(fresh.entries()[1].turn_id, "turn-3");
    let persisted_raw = fs::read_to_string(fresh.manifest_path()).expect("read persisted manifest");
    assert!(persisted_raw.contains("\"turn-1\"") && persisted_raw.contains("\"turn-3\""));
    assert!(!persisted_raw.contains("\"turn-2\""));

    // External modification between backup capture and restore validation triggers drift
    // protection; journal is cleaned so subsequent recovery preserves the external edit.
    let notes_path = repo.path().join("notes.txt");
    let err = fresh
        .revert_to_turn_with_pre_restore_hook(
            "turn-1",
            0,
            Some(&turn2.record.tree_oid),
            Some(&[PathBuf::from("notes.txt")]),
            |_| Ok(()),
            || {
                fs::write(&notes_path, "external-editor-change\n").expect("external edit");
            },
        )
        .expect_err("drift protection must reject");
    assert!(matches!(err, TurnCheckpointError::Checkpoint(_)));
    assert!(!fresh.journal_path().exists());
    assert_eq!(
        fresh
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("recovery after drift"),
        None
    );
    assert_eq!(
        fs::read_to_string(&notes_path).expect("read"),
        "external-editor-change\n"
    );

    // Crash window / failed abort persistence: if a Pending journal survives on disk whilst
    // an external edit is present (matching neither backup nor target), Pending recovery MUST
    // fail closed and preserve the external edit.
    let pending_after_crash = RevertJournal {
        session_id: "sess-cold".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 4,
        effective_paths: vec![PathBuf::from("notes.txt")],
        target_record: turn1.record.clone(),
        pre_revert_backup: turn2.record.clone(),
        state: RevertJournalState::Pending,
    };
    fs::write(
        fresh.journal_path(),
        serde_json::to_vec(&pending_after_crash).expect("json"),
    )
    .expect("write pending");
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(&notes_path).expect("read"),
        "external-editor-change\n"
    );

    // Genuine partial mid-write (file already overwritten to turn-1 target content "v1\n")
    // still rolls back cleanly to pre_revert_backup ("v2\n").
    fs::write(&notes_path, "v1\n").expect("simulate partial write");
    assert!(matches!(
        fresh
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("rollback partial write"),
        Some(RecoveryAction::RolledBackPending { .. })
    ));
    assert_eq!(fs::read_to_string(&notes_path).expect("read"), "v2\n");

    // Missing persisted manifest fails closed on cold-start recovery.
    fs::remove_file(fresh.manifest_path()).expect("remove manifest");
    fs::write(
        fresh.journal_path(),
        serde_json::to_vec(&tampered).expect("json"),
    )
    .expect("write journal");
    let mut fresh_no_manifest = TurnCheckpointCoordinator::new(
        repo.path(),
        &nested_journal_dir,
        "sess-cold",
        CheckpointLimits::default(),
    )
    .expect("fresh2");
    assert!(matches!(
        fresh_no_manifest.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));
}

#[test]
fn pending_rollback_deduplicates_paths_and_enforces_budgets_and_submodules() {
    let repo = tempfile::tempdir().expect("repo tempdir");
    let journals = tempfile::tempdir().expect("journal tempdir");
    init_git_repo(repo.path());

    let mut coord = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-rb",
        CheckpointLimits::default(),
    )
    .expect("coordinator");
    let turn1 = coord
        .capture_turn_checkpoint("turn-1", 2, &[PathBuf::from("notes.txt")])
        .expect("turn-1")
        .clone();
    fs::write(repo.path().join("notes.txt"), "v2-payload\n").expect("write v2");
    let turn2 = coord
        .capture_turn_checkpoint("turn-2", 4, &[PathBuf::from("notes.txt")])
        .expect("turn-2")
        .clone();

    // Custom duplicate restore_paths deduplicates cleanly on normal revert.
    let dup_outcome = coord
        .revert_to_turn(
            "turn-1",
            0,
            None,
            Some(&[PathBuf::from("notes.txt"), PathBuf::from("notes.txt")]),
            |_| Ok(()),
        )
        .expect("duplicate restore_paths succeeds");
    assert_eq!(dup_outcome.restored_paths, vec!["notes.txt".to_string()]);
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v1\n"
    );

    // Pending journal with duplicate paths rolls back cleanly without self-induced WorkspaceDiverged.
    let dup_pending = RevertJournal {
        session_id: "sess-rb".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 2,
        effective_paths: vec![PathBuf::from("notes.txt"), PathBuf::from("notes.txt")],
        target_record: turn1.record.clone(),
        pre_revert_backup: turn2.record.clone(),
        state: RevertJournalState::Pending,
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&dup_pending).expect("json"),
    )
    .expect("write dup pending");
    assert_eq!(
        coord
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("dedup rollback succeeds"),
        Some(RecoveryAction::RolledBackPending {
            restored_paths: vec!["notes.txt".into()],
        })
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v2-payload\n"
    );

    // Enforces max_files and max_total_bytes before mutating workspace.
    fs::write(repo.path().join("notes.txt"), "v1\n").expect("simulate partial");
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&dup_pending).expect("json"),
    )
    .expect("write pending");
    let mut tight_files = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-rb",
        CheckpointLimits {
            max_files: 1,
            ..CheckpointLimits::default()
        },
    )
    .expect("tight files");
    assert!(matches!(
        tight_files.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );

    let single_pending = RevertJournal {
        effective_paths: vec![PathBuf::from("notes.txt")],
        ..dup_pending.clone()
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&single_pending).expect("json"),
    )
    .expect("write single pending");
    let mut tight_bytes = TurnCheckpointCoordinator::new(
        repo.path(),
        journals.path(),
        "sess-rb",
        CheckpointLimits {
            max_total_bytes: 3,
            ..CheckpointLimits::default()
        },
    )
    .expect("tight bytes");
    assert!(matches!(
        tight_bytes.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );

    // Enforces submodule boundary across index/HEAD before mutation.
    let sub_out = Command::new("git")
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,1111111111111111111111111111111111111111,submod",
        ])
        .current_dir(repo.path())
        .output()
        .expect("git update-index submodule");
    assert!(sub_out.status.success(), "{:?}", sub_out);
    let sub_pending = RevertJournal {
        effective_paths: vec![
            PathBuf::from("notes.txt"),
            PathBuf::from("submod/child.txt"),
        ],
        ..single_pending
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&sub_pending).expect("json"),
    )
    .expect("write sub pending");
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );
}
