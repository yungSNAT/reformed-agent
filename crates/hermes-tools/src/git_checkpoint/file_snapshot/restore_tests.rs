use super::super::core_tests::{capture_ws, make_store, read_ws, write_ws};
use super::*;

#[test]
fn undo_must_capture_the_preflighted_files_before_any_restore_write() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let root = workspace.path();
    write_ws(root, "a", "old");
    capture_ws(&store, "session", "target");
    write_ws(root, "a", "new");
    let ctx = store.context();
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let prepared = prepare_restore(&ctx, "session", "target", None, deadline).expect("plan");
    write_ws(root, "a", "external");
    let undo = capture_pre_rollback_undo(&ctx, "session", &prepared, None, &[]).expect("undo");
    assert!(matches!(
        apply_prepared_restore(&ctx, prepared, undo, deadline),
        Err(CheckpointError::WorkspaceDiverged)
    ));
    assert_eq!(read_ws(root, "a"), "external");
}

#[test]
fn failed_recovery_names_the_missing_undo_and_preserves_the_external_edit() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let root = workspace.path();
    write_ws(root, "a", "old");
    capture_ws(&store, "session", "target");
    write_ws(root, "a", "new");
    write_ws(root, "b", "extra");
    let ctx = store.context();
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let prepared = prepare_restore(&ctx, "session", "target", None, deadline).expect("plan");
    let mut undo = capture_pre_rollback_undo(&ctx, "session", &prepared, None, &[]).expect("undo");
    undo.snapshot_id = "missing".into();
    write_ws(root, "b", "external");
    let err = apply_prepared_restore(&ctx, prepared, undo, deadline).expect_err("cannot recover");
    assert!(
        matches!(err, CheckpointError::Io(error) if error.to_string().contains("undo snapshot: missing"))
    );
    assert_eq!(read_ws(root, "b"), "external");
}

#[test]
fn recovery_checks_for_external_edits_and_exclusions_before_writing_or_deleting() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let root = workspace.path();
    write_ws(root, "dir/a", "old");
    let target = capture_ws(&store, "session", "target");
    write_ws(root, "dir/a", "new");
    capture_ws(&store, "session", "undo");
    let ctx = store.context();
    let attempted = [PathBuf::from("dir/a")];
    recover_attempted(&ctx, root, &[], &target, "missing", &[]).expect("nothing to undo");
    write_ws(root, "dir/a", "external");
    assert!(matches!(
        recover_attempted(&ctx, root, &[], &target, "undo", &attempted),
        Err(CheckpointError::WorkspaceDiverged)
    ));
    assert_eq!(read_ws(root, "dir/a"), "external");
    std::fs::remove_file(root.join("dir/a")).expect("remove fixture");
    capture_ws(&store, "session", "without");
    write_ws(root, "dir/a", "old");
    let excluded = std::fs::canonicalize(root.join("dir")).expect("excluded dir");
    for undo in ["undo", "without"] {
        assert!(matches!(
            recover_attempted(&ctx, root, &[&excluded], &target, undo, &attempted),
            Err(CheckpointError::InvalidPath(_))
        ));
        assert_eq!(read_ws(root, "dir/a"), "old");
    }
}

#[test]
fn drift_after_undo_capture_preserves_external_edit_and_recovers_prior_write() {
    let (workspace, _snapshots, store) = make_store(CheckpointLimits::default());
    let root = workspace.path();
    write_ws(root, "a", "old");
    capture_ws(&store, "session", "target");
    write_ws(root, "a", "new");
    write_ws(root, "b", "one");
    let ctx = store.context();
    let deadline = Instant::now() + ctx.limits.command_timeout;
    let prepared = prepare_restore(&ctx, "session", "target", None, deadline).expect("plan");
    let undo = capture_pre_rollback_undo(&ctx, "session", &prepared, None, &[]).expect("undo");
    let mut attempted = Vec::new();
    apply_restore_writes(
        root,
        &[],
        prepared.writes,
        &prepared.preimages,
        deadline,
        &mut attempted,
    )
    .expect("write");
    write_ws(root, "b", "two");
    assert!(matches!(
        apply_restore_deletes(
            root,
            &[],
            prepared.deletes,
            &prepared.preimages,
            deadline,
            &mut attempted
        ),
        Err(CheckpointError::WorkspaceDiverged)
    ));
    recover_attempted(
        &ctx,
        root,
        &[],
        &prepared.target_record,
        &undo.snapshot_id,
        &attempted,
    )
    .expect("recover");
    assert_eq!(read_ws(root, "a"), "new");
    assert_eq!(read_ws(root, "b"), "two");
}
