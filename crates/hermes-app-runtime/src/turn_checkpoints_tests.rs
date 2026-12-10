use std::fs;
use std::path::Path;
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
    coord
        .capture_turn_checkpoint("turn-2", 4, &[])
        .expect("turn-2");
    assert_eq!(coord.entries().len(), 2);
    assert!(coord.list_persisted_refs().expect("refs").len() >= 2);

    let diff = coord.diff_turns("turn-1", "turn-2").expect("diff");
    assert_eq!(diff.len(), 1);
    assert_eq!(diff[0].path, "notes.txt");
    assert_eq!(diff[0].status, DiffStatus::Modified);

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
    assert!(!coord.journal_path().exists());
    assert_eq!(coord.entries().len(), 1);
}

#[test]
fn rejects_invalid_inputs_active_tools_and_recovers_interrupted_journals() {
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
        .recover_interrupted_revert(|_| Ok(()))
        .expect("no journal")
        .is_none());

    assert!(matches!(
        coord.capture_turn_checkpoint("../bad", 1, &[]),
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

    // Simulate failed history truncation leaving a WorkspaceRestored journal.
    fs::write(repo.path().join("notes.txt"), "v2\n").expect("write v2");
    coord
        .capture_turn_checkpoint("turn-2", 6, &[])
        .expect("turn-2");
    let err = coord
        .revert_to_turn("turn-1", 0, None, None, |_| Err("db locked".into()))
        .expect_err("truncation failure returns error");
    assert!(matches!(
        err,
        TurnCheckpointError::HistoryTruncationFailed(_)
    ));
    assert!(coord.journal_path().exists());

    // Subsequent revert refuses while journal is unresolved.
    assert!(matches!(
        coord.revert_to_turn("turn-1", 0, None, None, |_| Ok(())),
        Err(TurnCheckpointError::UnresolvedJournal(_))
    ));

    // Crash recovery completes the remaining history truncation cleanly.
    let mut recovered_len = 6usize;
    let action = coord
        .recover_interrupted_revert(|n| {
            recovered_len = n;
            Ok(())
        })
        .expect("recovery succeeds");
    assert_eq!(
        action,
        Some(RecoveryAction::CompletedHistoryTruncation { message_count: 4 })
    );
    assert_eq!(recovered_len, 4);
    assert!(!coord.journal_path().exists());

    // Simulate a Pending crash journal and verify rollback to pre-revert backup.
    let target_rec = coord.entries()[0].record.clone();
    let backup_rec = coord.entries()[1].record.clone();
    let pending_journal = RevertJournal {
        session_id: "sess-2".into(),
        target_turn_id: "turn-1".into(),
        target_message_count: 4,
        target_record: target_rec.clone(),
        pre_revert_backup: backup_rec.clone(),
        state: RevertJournalState::Pending,
    };
    fs::write(
        coord.journal_path(),
        serde_json::to_vec(&pending_journal).expect("json"),
    )
    .expect("write pending");
    let pending_action = coord
        .recover_interrupted_revert(|_| Ok(()))
        .expect("pending recovery");
    assert!(matches!(
        pending_action,
        Some(RecoveryAction::RolledBackPending { .. })
    ));
    assert_eq!(
        fs::read_to_string(repo.path().join("notes.txt")).expect("read"),
        "v2\n"
    );

    // Stale Completed/Aborted journals are cleaned up.
    for state in [RevertJournalState::Completed, RevertJournalState::Aborted] {
        let stale = RevertJournal {
            session_id: "sess-2".into(),
            target_turn_id: "turn-1".into(),
            target_message_count: 4,
            target_record: target_rec.clone(),
            pre_revert_backup: backup_rec.clone(),
            state,
        };
        fs::write(
            coord.journal_path(),
            serde_json::to_vec(&stale).expect("json"),
        )
        .expect("write stale");
        assert_eq!(
            coord.recover_interrupted_revert(|_| Ok(())).expect("clean"),
            Some(RecoveryAction::CleanedStaleJournal)
        );
    }

    // Bad drift OID aborts revert and removes journal cleanly.
    assert!(matches!(
        coord.revert_to_turn(
            "turn-1",
            0,
            Some("0000000000000000000000000000000000000000"),
            None,
            |_| Ok(())
        ),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert!(!coord.journal_path().exists());

    // Malformed journal JSON fails closed with JournalIo; unreadable journal path maps std::io::Error.
    fs::write(coord.journal_path(), b"{not-json").expect("write corrupt journal");
    assert!(matches!(
        coord.recover_interrupted_revert(|_| Ok(())),
        Err(TurnCheckpointError::JournalIo(_))
    ));
    let _ = fs::remove_file(coord.journal_path());
    assert!(matches!(
        TurnCheckpointError::from(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied"
        )),
        TurnCheckpointError::JournalIo(_)
    ));

    // Cover Display formatting across all error variants.
    for e in [
        TurnCheckpointError::InvalidIdentifier("x".into()),
        TurnCheckpointError::DuplicateTurn("t".into()),
        TurnCheckpointError::NonMonotonicHistory {
            last: 2,
            attempted: 1,
        },
        TurnCheckpointError::UnknownTurn("u".into()),
        TurnCheckpointError::ActiveToolCalls(2),
        TurnCheckpointError::UnresolvedJournal(coord.journal_path()),
        TurnCheckpointError::JournalIo("io".into()),
        TurnCheckpointError::Checkpoint("cp".into()),
        TurnCheckpointError::HistoryTruncationFailed("tr".into()),
    ] {
        assert!(!e.to_string().is_empty());
    }
}
