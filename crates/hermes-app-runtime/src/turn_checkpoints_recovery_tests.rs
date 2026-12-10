use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hermes_tools::git_checkpoint::CheckpointLimits;

use super::tests::{bind_pending_journal_for_test, init_git_repo};
use super::{
    RecoveryAction, RevertJournal, RevertJournalState, TurnCheckpointCoordinator,
    TurnCheckpointError,
};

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
    bind_pending_journal_for_test(&fresh, &pending_after_crash);
    // Substituted same-session backup not matching persisted active_revert fails closed.
    let mut sub_backup = pending_after_crash.clone();
    sub_backup.pre_revert_backup = turn1.record.clone();
    fs::write(
        fresh.journal_path(),
        serde_json::to_vec(&sub_backup).expect("json"),
    )
    .expect("write sub backup");
    assert!(matches!(
        fresh.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));

    // Bound Pending journal with external edit still fails closed with WorkspaceDiverged.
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
    bind_pending_journal_for_test(&coord, &dup_pending);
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
    bind_pending_journal_for_test(&coord, &dup_pending);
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
    bind_pending_journal_for_test(&coord, &single_pending);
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
    bind_pending_journal_for_test(&coord, &sub_pending);
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("unchanged"),
        "v1\n"
    );
}
