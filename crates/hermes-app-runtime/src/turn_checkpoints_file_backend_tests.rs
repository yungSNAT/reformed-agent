use std::fs;
use std::path::{Path, PathBuf};

use hermes_tools::git_checkpoint::{CheckpointLimits, DiffStatus};
use tempfile::TempDir;

use super::tests::{bind_pending_journal_for_test, init_git_repo};
use super::{
    CheckpointBackendKind, RecoveryAction, RevertJournal, RevertJournalState,
    TurnCheckpointCoordinator, TurnCheckpointEntry, TurnCheckpointError,
};

fn make_plain_coord(
    session_id: &str,
    limits: CheckpointLimits,
) -> (TempDir, TempDir, TurnCheckpointCoordinator) {
    let workspace = TempDir::new().expect("plain workspace tempdir");
    let journals = TempDir::new().expect("journals tempdir");
    let coord =
        TurnCheckpointCoordinator::new(workspace.path(), journals.path(), session_id, limits)
            .expect("coordinator");
    (workspace, journals, coord)
}

fn write_text(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(full, content).expect("write file");
}

fn read_text(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).expect("read file")
}

fn setup_two_turns_with_limits(
    session_id: &str,
    limits: CheckpointLimits,
) -> (
    TempDir,
    TempDir,
    TurnCheckpointCoordinator,
    TurnCheckpointEntry,
    TurnCheckpointEntry,
) {
    let (workspace, journals, mut coord) = make_plain_coord(session_id, limits);
    write_text(workspace.path(), "notes.txt", "v1\n");
    let t1 = coord
        .capture_turn_checkpoint("t1", 2, &[])
        .expect("t1")
        .clone();
    write_text(workspace.path(), "notes.txt", "v2\n");
    let t2 = coord
        .capture_turn_checkpoint("t2", 4, &[])
        .expect("t2")
        .clone();
    (workspace, journals, coord, t1, t2)
}

fn setup_two_turns(
    session_id: &str,
) -> (
    TempDir,
    TempDir,
    TurnCheckpointCoordinator,
    TurnCheckpointEntry,
    TurnCheckpointEntry,
) {
    setup_two_turns_with_limits(session_id, CheckpointLimits::default())
}

fn pending_notes_journal(
    session_id: &str,
    t1: &TurnCheckpointEntry,
    t2: &TurnCheckpointEntry,
) -> RevertJournal {
    RevertJournal {
        session_id: session_id.into(),
        target_turn_id: "t1".into(),
        target_message_count: 2,
        effective_paths: vec![PathBuf::from("notes.txt"), PathBuf::from("notes.txt")],
        target_record: t1.record.clone(),
        pre_revert_backup: t2.record.clone(),
        state: RevertJournalState::Pending,
    }
}

#[test]
fn non_git_workspace_automatically_captures_diffs_and_reverts_turns() {
    let (workspace, _journals, mut coord) =
        make_plain_coord("sess-ng-1", CheckpointLimits::default());
    assert_eq!(coord.active_backend(), CheckpointBackendKind::FileSnapshot);
    assert!(coord.list_persisted_refs().expect("empty refs").is_empty());

    write_text(workspace.path(), "notes.txt", "v1\n");
    coord
        .capture_turn_checkpoint("turn-1", 2, &[])
        .expect("turn-1");
    write_text(workspace.path(), "notes.txt", "v2\n");
    write_text(workspace.path(), "added.txt", "created\n");
    coord
        .capture_turn_checkpoint("turn-2", 4, &[PathBuf::from("added.txt")])
        .expect("turn-2");

    assert_eq!(
        coord.list_persisted_refs().expect("list refs"),
        vec![
            "file-snapshot/sess-ng-1/turn-1".to_owned(),
            "file-snapshot/sess-ng-1/turn-2".to_owned(),
        ]
    );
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
        .expect("revert turn-1");
    assert_eq!(outcome.target_turn_id, "turn-1");
    assert_eq!(outcome.truncated_to_messages, 2);
    assert_eq!(history_len, 2);
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v1\n");
    assert!(!workspace.path().join("added.txt").exists());
    assert_eq!(coord.entries().len(), 1);
}

#[test]
fn confirmed_revert_enforces_fingerprint_and_rejects_stale_plans() {
    let (workspace, _journals, mut coord, _t1, _t2) = setup_two_turns("sess-fp");
    write_text(workspace.path(), "extra.txt", "new\n");

    assert!(matches!(
        coord.plan_file_snapshot_revert("missing", None),
        Err(TurnCheckpointError::UnknownTurn(_))
    ));
    let plan = coord.plan_file_snapshot_revert("t1", None).expect("plan");
    assert_eq!(plan.changes.len(), 2);

    let refs_before = coord.list_persisted_refs().expect("refs before reject");
    let bad_err = coord
        .revert_to_turn_confirmed("t1", 0, "0000", None, |_| Ok(()))
        .expect_err("wrong fingerprint must fail");
    assert!(matches!(bad_err, TurnCheckpointError::Checkpoint(_)));
    assert!(!coord.journal_path().exists());
    assert_eq!(
        coord.list_persisted_refs().expect("no orphan backup"),
        refs_before
    );

    write_text(workspace.path(), "notes.txt", "external\n");
    let stale_err = coord
        .revert_to_turn_confirmed("t1", 0, &plan.confirmation_fingerprint, None, |_| Ok(()))
        .expect_err("stale fingerprint must fail");
    assert!(matches!(stale_err, TurnCheckpointError::Checkpoint(_)));
    assert_eq!(read_text(workspace.path(), "notes.txt"), "external\n");
    assert_eq!(
        coord.list_persisted_refs().expect("no orphan on stale"),
        refs_before
    );

    let fresh = coord.plan_file_snapshot_revert("t1", None).expect("fresh");
    let outcome = coord
        .revert_to_turn_confirmed("t1", 0, &fresh.confirmation_fingerprint, None, |n| {
            assert_eq!(n, 2);
            Ok(())
        })
        .expect("confirmed revert succeeds");
    assert_eq!(outcome.target_turn_id, "t1");
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v1\n");
    assert!(!workspace.path().join("extra.txt").exists());
}

#[test]
fn non_git_drift_protection_matches_expected_tree_and_preserves_external_edits() {
    let (workspace, _journals, mut coord, t1, t2) = setup_two_turns("sess-drift");
    assert_ne!(t1.record.tree_oid, t2.record.tree_oid);

    let unknown_err = coord
        .revert_to_turn("t1", 0, Some(&"0".repeat(64)), None, |_| Ok(()))
        .expect_err("unknown tree oid must fail");
    assert!(matches!(unknown_err, TurnCheckpointError::Checkpoint(_)));
    assert!(!coord.journal_path().exists());

    let notes_path = workspace.path().join("notes.txt");
    let hook_err = coord
        .revert_to_turn_with_pre_restore_hook(
            "t1",
            0,
            Some(&t2.record.tree_oid),
            Some(&[PathBuf::from("notes.txt")]),
            |_| Ok(()),
            || {
                fs::write(&notes_path, "external-edit\n").expect("external edit");
            },
        )
        .expect_err("drift protection must reject external edit");
    assert!(matches!(hook_err, TurnCheckpointError::Checkpoint(_)));
    assert!(!coord.journal_path().exists());
    assert_eq!(read_text(workspace.path(), "notes.txt"), "external-edit\n");

    write_text(workspace.path(), "notes.txt", "v2\n");
    coord
        .revert_to_turn(
            "t1",
            0,
            Some(&t2.record.tree_oid),
            Some(&[PathBuf::from("notes.txt")]),
            |_| Ok(()),
        )
        .expect("matching tree oid succeeds");
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v1\n");
}

#[test]
fn non_git_pending_recovery_handles_clean_diverged_and_warm_partial_states() {
    let (workspace, _journals, mut coord, t1, t2) = setup_two_turns("sess-rec");
    let pending = pending_notes_journal("sess-rec", &t1, &t2);
    coord.limits.max_files = pending.effective_paths.len();

    bind_pending_journal_for_test(&coord, &pending);
    assert_eq!(
        coord
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("already at backup"),
        Some(RecoveryAction::RolledBackPending {
            restored_paths: Vec::new(),
        })
    );

    write_text(workspace.path(), "notes.txt", "external-during-crash\n");
    bind_pending_journal_for_test(&coord, &pending);
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(
        read_text(workspace.path(), "notes.txt"),
        "external-during-crash\n"
    );

    write_text(workspace.path(), "notes.txt", "v1\n");
    assert_eq!(
        coord
            .recover_interrupted_revert(0, |_| Ok(()))
            .expect("warm partial write rollback"),
        Some(RecoveryAction::RolledBackPending {
            restored_paths: vec!["notes.txt".to_owned()],
        })
    );
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v2\n");
}

#[test]
fn non_git_cold_start_pending_recovery_rolls_back_partial_write() {
    let (workspace, journals, coord, t1, t2) = setup_two_turns("sess-cold-rec");
    let pending = pending_notes_journal("sess-cold-rec", &t1, &t2);
    write_text(workspace.path(), "notes.txt", "v1\n");
    bind_pending_journal_for_test(&coord, &pending);

    let mut cold = TurnCheckpointCoordinator::new(
        workspace.path(),
        journals.path(),
        "sess-cold-rec",
        CheckpointLimits::default(),
    )
    .expect("cold coord");
    assert_eq!(
        cold.recover_interrupted_revert(0, |_| Ok(()))
            .expect("cold partial write rollback"),
        Some(RecoveryAction::RolledBackPending {
            restored_paths: vec!["notes.txt".to_owned()],
        })
    );
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v2\n");
}

#[test]
fn invalid_file_operations_leave_the_workspace_and_history_unchanged() {
    let (workspace, _journals, coord, t1, mut t2) = setup_two_turns("invalid");
    let outside = [PathBuf::from("../outside")];
    let guard = super::file_backend::RevertGuard {
        expected_current_tree_oid: None,
        confirmation_fingerprint: Some("stale"),
    };
    assert!(coord.capture_backend_record("t3", &outside, &[]).is_err());
    assert!(coord
        .plan_file_snapshot_revert("t1", Some(&outside))
        .is_err());
    assert!(coord
        .preflight_revert_guard(&t1.record, &guard, Some(&outside))
        .is_err());
    assert!(matches!(
        coord.restore_backend_record(&t1.record, "t2", &guard, false, &[]),
        Err(hermes_tools::git_checkpoint::CheckpointError::WorkspaceDiverged)
    ));
    t2.record.turn_id = "missing".into();
    assert!(coord.diff_backend_records(&t1.record, &t2.record).is_err());
    assert_eq!(coord.entries().len(), 2);
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v2\n");
}

#[test]
fn pending_rollback_leaves_files_alone_when_the_store_is_busy() {
    let (workspace, _journals, coord, t1, t2) = setup_two_turns("busy");
    let pending = pending_notes_journal("busy", &t1, &t2);
    write_text(workspace.path(), "notes.txt", "v1\n");
    let lock = fs::File::open(coord.snapshot_store_dir().join(".store.lock")).expect("lock file");
    lock.try_lock().expect("hold store lock");
    assert!(matches!(
        coord.rollback_pending_backend(&pending, coord.entries()),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v1\n");
    lock.unlock().expect("release store lock");
    coord
        .rollback_pending_backend(&pending, coord.entries())
        .expect("retry");
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v2\n");
}

#[test]
fn non_git_pending_rollback_enforces_limits_and_provenance() {
    let (workspace, journals, coord, t1, t2) = setup_two_turns("sess-plim");
    let pending = pending_notes_journal("sess-plim", &t1, &t2);
    bind_pending_journal_for_test(&coord, &pending);

    let mut tight = TurnCheckpointCoordinator::new(
        workspace.path(),
        journals.path(),
        "sess-plim",
        CheckpointLimits {
            max_files: 1,
            ..CheckpointLimits::default()
        },
    )
    .expect("tight");
    assert!(matches!(
        tight.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));

    let mut bad_backup = pending;
    bad_backup.pre_revert_backup.tree_oid = "0".repeat(64);
    bind_pending_journal_for_test(&coord, &bad_backup);
    let mut coord = coord;
    assert!(matches!(
        coord.recover_interrupted_revert(0, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
}

#[test]
fn embedded_journal_dir_retention_and_opt_in_file_backend_on_git_repo() {
    let workspace = TempDir::new().expect("ws");
    let embedded_jdir = workspace.path().join(".hermes-journals");
    let limits = CheckpointLimits {
        max_retained_turns: 2,
        ..CheckpointLimits::default()
    };
    let mut coord =
        TurnCheckpointCoordinator::new(workspace.path(), &embedded_jdir, "sess-emb", limits)
            .expect("coord");
    for (idx, body) in [(1, "r1\n"), (2, "r2\n"), (3, "r3\n")] {
        write_text(workspace.path(), "work.txt", body);
        coord
            .capture_turn_checkpoint(&format!("t{idx}"), idx, &[])
            .expect("capture");
    }
    assert_eq!(coord.entries().len(), 2);
    assert_eq!(coord.list_persisted_refs().expect("pruned refs").len(), 2);
    assert!(coord.manifest_path().exists() && coord.snapshot_store_dir().exists());

    let git_repo = TempDir::new().expect("git repo");
    init_git_repo(git_repo.path());
    let j_opt = TempDir::new().expect("j_opt");
    let mut opt = TurnCheckpointCoordinator::new_file_snapshot(
        git_repo.path(),
        j_opt.path(),
        "sess-opt",
        CheckpointLimits::default(),
    )
    .expect("opt coord");
    assert_eq!(opt.active_backend(), CheckpointBackendKind::FileSnapshot);
    opt.capture_turn_checkpoint("t1", 1, &[]).expect("opt t1");
    assert!(opt.entries()[0]
        .record
        .ref_name
        .starts_with("file-snapshot/"));
}

#[test]
fn rejects_file_snapshot_only_ops_on_git_turns_and_mixed_backend_diffs() {
    let git_repo = TempDir::new().expect("git repo");
    init_git_repo(git_repo.path());
    let journals = TempDir::new().expect("journals");
    let mut coord = TurnCheckpointCoordinator::new(
        git_repo.path(),
        journals.path(),
        "sess-git-mix",
        CheckpointLimits::default(),
    )
    .expect("git coord");
    assert_eq!(coord.active_backend(), CheckpointBackendKind::Git);
    coord.capture_turn_checkpoint("g1", 1, &[]).expect("g1");
    assert_eq!(coord.active_backend(), CheckpointBackendKind::Git);

    assert!(matches!(
        coord.plan_file_snapshot_revert("g1", None),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
    assert!(matches!(
        coord.revert_to_turn_confirmed("g1", 0, "0000", None, |_| Ok(())),
        Err(TurnCheckpointError::Checkpoint(_))
    ));

    let mut fake_file = coord.entries()[0].clone();
    fake_file.turn_id = "f2".into();
    fake_file.record.ref_name = "file-snapshot/sess-git-mix/f2".into();
    assert!(matches!(
        coord.diff_backend_records(&coord.entries()[0].record, &fake_file.record),
        Err(TurnCheckpointError::JournalOwnershipMismatch(_))
    ));

    // Losing Git metadata must not silently switch an existing history to file snapshots.
    fs::rename(
        git_repo.path().join(".git"),
        journals.path().join("moved-git"),
    )
    .expect("move Git metadata");
    assert!(matches!(
        coord.capture_backend_record("g2", &[], &[]),
        Err(TurnCheckpointError::Checkpoint(_))
    ));
}

#[test]
fn full_retention_preserves_pre_revert_backup_and_cold_start_pending_turns() {
    let limits = CheckpointLimits {
        max_retained_turns: 2,
        ..CheckpointLimits::default()
    };
    let (workspace, journals, mut coord, t1, t2) = setup_two_turns_with_limits("sess-cap2", limits);

    // Reverting at full retention (2/2) preserves pre_revert_backup_ref and t1 on disk.
    let outcome = coord
        .revert_to_turn("t1", 0, None, None, |_| Ok(()))
        .expect("revert at max_retained_turns = 2");
    let refs_after = coord.list_persisted_refs().expect("refs after revert");
    assert!(
        refs_after.contains(&outcome.pre_revert_backup_ref),
        "pre_revert_backup must survive undo pruning: {refs_after:?}"
    );
    assert!(refs_after.contains(&t1.record.ref_name));

    // Re-capture t2, then verify cold-start Pending recovery at max_retained_turns = 2
    // preserves BOTH t1 and t2 snapshots on disk.
    write_text(workspace.path(), "notes.txt", "v2\n");
    let t2_re = coord
        .capture_turn_checkpoint("t2", 4, &[])
        .expect("t2 re")
        .clone();
    let pending = pending_notes_journal("sess-cap2", &t1, &t2_re);
    write_text(workspace.path(), "notes.txt", "v1\n");
    bind_pending_journal_for_test(&coord, &pending);

    let mut cold =
        TurnCheckpointCoordinator::new(workspace.path(), journals.path(), "sess-cap2", limits)
            .expect("cold");
    cold.recover_interrupted_revert(0, |_| Ok(()))
        .expect("cold rollback at cap");
    let cold_refs = cold
        .list_persisted_refs()
        .expect("refs after cold recovery");
    assert!(cold_refs.contains(&t1.record.ref_name));
    assert!(cold_refs.contains(&t2.record.ref_name));
}

#[test]
fn full_workspace_drift_detects_new_external_file_and_unconfirmed_revert_respects_scope() {
    let (workspace, _journals, mut coord, _t1, t2) = setup_two_turns("sess-ext-file");
    let ext_path = workspace.path().join("external_new.txt");

    // Creating a new file during pre_restore_hook with restore_paths = None triggers
    // WorkspaceDiverged when expected_current_tree_oid is provided, preserving the new file.
    let err = coord
        .revert_to_turn_with_pre_restore_hook(
            "t1",
            0,
            Some(&t2.record.tree_oid),
            None,
            |_| Ok(()),
            || {
                fs::write(&ext_path, "created-externally\n").expect("create external");
            },
        )
        .expect_err("full-workspace drift must reject newly created external file");
    assert!(matches!(err, TurnCheckpointError::Checkpoint(_)));
    assert!(!coord.journal_path().exists());
    assert_eq!(
        read_text(workspace.path(), "external_new.txt"),
        "created-externally\n"
    );
    fs::remove_file(&ext_path).expect("cleanup external_new");

    // Unconfirmed revert (expected_current_tree_oid = None, restore_paths = None) must NOT
    // delete files created outside journal.effective_paths after backup capture.
    coord
        .revert_to_turn_with_pre_restore_hook(
            "t1",
            0,
            None,
            None,
            |_| Ok(()),
            || {
                fs::write(&ext_path, "keep-outside-journal\n").expect("create external");
            },
        )
        .expect("scoped unconfirmed revert succeeds");
    assert_eq!(read_text(workspace.path(), "notes.txt"), "v1\n");
    assert_eq!(
        read_text(workspace.path(), "external_new.txt"),
        "keep-outside-journal\n"
    );
}
