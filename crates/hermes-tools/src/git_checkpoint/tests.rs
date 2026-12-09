use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

use super::*;

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir.path())
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@local"]);
    std::fs::write(dir.path().join("a.txt"), "initial-a\n").expect("write a");
    std::fs::write(dir.path().join("b.txt"), "initial-b\n").expect("write b");
    run(&["add", "a.txt", "b.txt"]);
    run(&["commit", "-m", "init"]);
    dir
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn capture_diff_restore_preserve_user_index_and_detect_divergence() {
    let repo = init_repo();
    let limits = CheckpointLimits {
        max_retained_turns: 2,
        ..CheckpointLimits::default()
    };

    // Stage a user change in b.txt; checkpointing must NEVER touch the real index or HEAD.
    std::fs::write(repo.path().join("b.txt"), "staged-user-b\n").expect("write b");
    let _ = Command::new("git")
        .current_dir(repo.path())
        .args(["add", "b.txt"])
        .status()
        .expect("stage b");
    let head_before = git_stdout(repo.path(), &["rev-parse", "HEAD"]);
    let index_before = git_stdout(repo.path(), &["diff", "--cached", "--name-only"]);

    // Dirty a.txt before turn and capture pre-turn checkpoint.
    std::fs::write(repo.path().join("a.txt"), "pre-turn-a\n").expect("dirty a");
    let pre = capture_checkpoint(repo.path(), "sess-1", "turn-01", &[], &limits).expect("pre");
    assert!(pre.complete);
    assert_eq!(pre.head_oid.as_deref(), Some(head_before.as_str()));
    assert_eq!(git_stdout(repo.path(), &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        git_stdout(repo.path(), &["diff", "--cached", "--name-only"]),
        index_before
    );

    // Agent modifies a.txt and adds new.txt during turn.
    std::fs::write(repo.path().join("a.txt"), "post-turn-a\n").expect("post a");
    std::fs::write(repo.path().join("new.txt"), "created\n").expect("new");
    let post = capture_checkpoint(
        repo.path(),
        "sess-1",
        "turn-02",
        &[Path::new("new.txt").to_path_buf()],
        &limits,
    )
    .expect("post");

    let diff = diff_checkpoints(repo.path(), &pre.ref_name, &post.ref_name, &limits).expect("diff");
    assert_eq!(
        diff,
        vec![
            CheckpointDiffEntry {
                path: "a.txt".to_owned(),
                status: DiffStatus::Modified,
            },
            CheckpointDiffEntry {
                path: "new.txt".to_owned(),
                status: DiffStatus::Added,
            },
        ]
    );

    // Concurrent user edit causes workspace divergence -> restore MUST refuse!
    std::fs::write(repo.path().join("a.txt"), "concurrent-user-edit\n").expect("diverge");
    assert!(matches!(
        restore_checkpoint(repo.path(), &pre, Some(&post.tree_oid), &limits),
        Err(CheckpointError::WorkspaceDiverged)
    ));

    // Match expected post state -> restore succeeds and removes untracked file if included.
    std::fs::write(repo.path().join("a.txt"), "post-turn-a\n").expect("restore post");
    let mut pre_with_new = pre.clone();
    pre_with_new.captured_paths.push("new.txt".to_owned());
    let restored =
        restore_checkpoint(repo.path(), &pre_with_new, Some(&post.tree_oid), &limits).expect("ok");
    assert!(restored.contains(&"a.txt".to_owned()));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("a.txt")).expect("read a"),
        "pre-turn-a\n"
    );
    assert!(!repo.path().join("new.txt").exists());
    // User's real staging index and HEAD remain completely intact!
    assert_eq!(git_stdout(repo.path(), &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        git_stdout(repo.path(), &["diff", "--cached", "--name-only"]),
        index_before
    );

    // Retention cap prunes oldest hidden ref when exceeding max_retained_turns (2).
    let _t3 = capture_checkpoint(repo.path(), "sess-1", "turn-03", &[], &limits).expect("t3");
    let refs = list_session_checkpoints(repo.path(), "sess-1", &limits).expect("list");
    assert_eq!(refs.len(), 2);
    assert!(refs[0].ends_with("/turn-02"));
    assert!(refs[1].ends_with("/turn-03"));
}

#[test]
fn validation_and_budget_caps_fail_closed() {
    let repo = init_repo();
    assert!(validate_identifier("").is_err());
    assert!(validate_identifier(".hidden").is_err());
    assert!(validate_identifier("-flag").is_err());
    assert!(validate_identifier("a..b").is_err());
    assert!(validate_identifier("bad/slash").is_err());
    assert_eq!(
        validate_identifier("sess_1.a-b").expect("valid"),
        "sess_1.a-b"
    );

    assert!(validate_rel_path(repo.path(), Path::new("")).is_err());
    assert!(validate_rel_path(repo.path(), Path::new("../escape")).is_err());
    assert!(validate_rel_path(repo.path(), Path::new(".git/config")).is_err());

    let non_repo = TempDir::new().expect("non-repo");
    assert!(matches!(
        capture_checkpoint(
            non_repo.path(),
            "sess-1",
            "turn-01",
            &[],
            &CheckpointLimits::default()
        ),
        Err(CheckpointError::NotAGitRepo)
    ));

    // Per-file size limit enforced before inserting into Git.
    std::fs::write(repo.path().join("big.bin"), vec![b'x'; 64]).expect("big");
    let tight = CheckpointLimits {
        max_file_bytes: 16,
        ..CheckpointLimits::default()
    };
    assert!(matches!(
        capture_checkpoint(
            repo.path(),
            "sess-1",
            "turn-01",
            &[Path::new("big.bin").to_path_buf()],
            &tight
        ),
        Err(CheckpointError::FileTooLarge { .. })
    ));

    let tight_files = CheckpointLimits {
        max_files: 0,
        ..CheckpointLimits::default()
    };
    assert!(matches!(
        capture_checkpoint(
            repo.path(),
            "sess-1",
            "turn-01",
            &[Path::new("a.txt").to_path_buf()],
            &tight_files
        ),
        Err(CheckpointError::BudgetExceeded { .. })
    ));

    let tight_total = CheckpointLimits {
        max_total_bytes: 5,
        ..CheckpointLimits::default()
    };
    assert!(matches!(
        capture_checkpoint(
            repo.path(),
            "sess-1",
            "turn-01",
            &[Path::new("a.txt").to_path_buf()],
            &tight_total
        ),
        Err(CheckpointError::BudgetExceeded { .. })
    ));

    // Directory (non-regular file) is rejected fail-closed.
    std::fs::create_dir_all(repo.path().join("subdir")).expect("mkdir");
    assert!(matches!(
        capture_checkpoint(
            repo.path(),
            "sess-1",
            "turn-01",
            &[Path::new("subdir").to_path_buf()],
            &CheckpointLimits::default()
        ),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
}

#[test]
fn deletions_nested_paths_unborn_repo_and_restore_error_guards() {
    let repo = init_repo();
    let limits = CheckpointLimits {
        max_retained_turns: 0,
        ..CheckpointLimits::default()
    };

    // Nested file creation + deletion diff + restore recreating parent dirs.
    std::fs::create_dir_all(repo.path().join("nested/dir")).expect("mkdir");
    std::fs::write(repo.path().join("nested/dir/c.txt"), "nested-content\n").expect("write c");
    let cp1 = capture_checkpoint(
        repo.path(),
        "sess-edge",
        "t1",
        &[Path::new("nested/dir/c.txt").to_path_buf()],
        &limits,
    )
    .expect("cp1");

    // Delete tracked b.txt and nested/dir/c.txt, capture cp2.
    std::fs::remove_file(repo.path().join("b.txt")).expect("rm b");
    std::fs::remove_dir_all(repo.path().join("nested")).expect("rm nested");
    let cp2 = capture_checkpoint(
        repo.path(),
        "sess-edge",
        "t2",
        &[Path::new("nested/dir/c.txt").to_path_buf()],
        &limits,
    )
    .expect("cp2");

    let diff = diff_checkpoints(repo.path(), &cp1.ref_name, &cp2.ref_name, &limits).expect("diff");
    assert!(diff
        .iter()
        .any(|e| e.path == "b.txt" && e.status == DiffStatus::Deleted));
    assert!(diff
        .iter()
        .any(|e| e.path == "nested/dir/c.txt" && e.status == DiffStatus::Deleted));

    // Restoring with a per-file cap smaller than the blob fails closed.
    let tiny = CheckpointLimits {
        max_file_bytes: 2,
        ..CheckpointLimits::default()
    };
    assert!(matches!(
        restore_checkpoint(repo.path(), &cp1, None, &tiny),
        Err(CheckpointError::FileTooLarge { .. })
    ));

    // Restore cp1 recreates nested/dir/c.txt.
    let restored = restore_checkpoint(repo.path(), &cp1, Some(&cp2.tree_oid), &limits).expect("ok");
    assert!(restored.contains(&"nested/dir/c.txt".to_owned()));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("nested/dir/c.txt")).expect("read c"),
        "nested-content\n"
    );

    // Divergence when a path absent in expected tree exists on disk.
    assert!(matches!(
        restore_checkpoint(repo.path(), &cp1, Some(&cp2.tree_oid), &limits),
        Err(CheckpointError::WorkspaceDiverged)
    ));

    // Invalid ref in diff_checkpoints fails via GitFailed.
    assert!(matches!(
        diff_checkpoints(repo.path(), "refs/does-not-exist", &cp1.ref_name, &limits),
        Err(CheckpointError::GitFailed(_))
    ));

    // Unborn repository (no HEAD commit yet) captures cleanly.
    let unborn = TempDir::new().expect("unborn");
    let st = Command::new("git")
        .current_dir(unborn.path())
        .args(["init", "-b", "main"])
        .status()
        .expect("git init");
    assert!(st.success());
    std::fs::write(unborn.path().join("first.txt"), "hello\n").expect("write");
    let cp_u = capture_checkpoint(
        unborn.path(),
        "sess-u",
        "t1",
        &[Path::new("first.txt").to_path_buf()],
        &CheckpointLimits::default(),
    )
    .expect("unborn cp");
    assert!(cp_u.head_oid.is_none());
}

#[test]
fn clean_capture_rename_submodule_timeout_worktree_and_symlink_guards() {
    let repo = init_repo();
    let limits = CheckpointLimits::default();

    // Clean repo with no explicit paths exercises empty-path fast paths.
    let clean = capture_checkpoint(repo.path(), "sess-clean", "t0", &[], &limits).expect("clean");
    assert!(clean.captured_paths.is_empty());

    // Restoring a record with an absent path that is already absent on disk is a no-op.
    let mut absent_rec = clean.clone();
    absent_rec
        .captured_paths
        .push("never-existed.txt".to_owned());
    let noop = restore_checkpoint(repo.path(), &absent_rec, None, &limits).expect("noop");
    assert_eq!(noop, vec!["never-existed.txt".to_owned()]);

    // Staged rename (`git mv`) exercises porcelain rename source+dest parsing.
    let mv = Command::new("git")
        .current_dir(repo.path())
        .args(["mv", "b.txt", "b_renamed.txt"])
        .status()
        .expect("git mv");
    assert!(mv.success());
    let renamed = capture_checkpoint(repo.path(), "sess-clean", "t1", &[], &limits).expect("mv");
    assert!(renamed.captured_paths.contains(&"b_renamed.txt".to_owned()));
    assert!(renamed.captured_paths.contains(&"b.txt".to_owned()));

    // Replacing a tracked file with a directory fails divergence check with SymlinkOrSpecialFile.
    let pre_dir = capture_checkpoint(
        repo.path(),
        "sess-clean",
        "t2",
        &[Path::new("a.txt").to_path_buf()],
        &limits,
    )
    .expect("pre_dir");
    std::fs::remove_file(repo.path().join("a.txt")).expect("rm a");
    std::fs::create_dir(repo.path().join("a.txt")).expect("mkdir a");
    assert!(matches!(
        restore_checkpoint(repo.path(), &pre_dir, Some(&pre_dir.tree_oid), &limits),
        Err(CheckpointError::SymlinkOrSpecialFile(_))
    ));
    std::fs::remove_dir(repo.path().join("a.txt")).expect("rmdir a");
    std::fs::write(repo.path().join("a.txt"), "initial-a\n").expect("restore a");

    // Gitlink / submodule mode 160000 in index is rejected fail-closed.
    let head = git_stdout(repo.path(), &["rev-parse", "HEAD"]);
    let add_gl = Command::new("git")
        .current_dir(repo.path())
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},submod"),
        ])
        .status()
        .expect("gitlink");
    assert!(add_gl.success());
    assert!(matches!(
        capture_checkpoint(
            repo.path(),
            "sess-clean",
            "t3",
            &[Path::new("submod").to_path_buf()],
            &limits
        ),
        Err(CheckpointError::SubmoduleUnsupported(_))
    ));

    // Zero-timeout fails closed with TimedOut.
    let zero_timeout = CheckpointLimits {
        command_timeout: std::time::Duration::from_nanos(0),
        ..CheckpointLimits::default()
    };
    assert!(matches!(
        capture_checkpoint(repo.path(), "sess-clean", "t4", &[], &zero_timeout),
        Err(CheckpointError::TimedOut)
    ));

    // Linked worktree resolves absolute --git-common-dir.
    let wt_parent = TempDir::new().expect("wt parent");
    let wt_dir = wt_parent.path().join("linked");
    let wt_st = Command::new("git")
        .current_dir(repo.path())
        .args([
            "worktree",
            "add",
            "--detach",
            wt_dir.to_str().unwrap(),
            "HEAD",
        ])
        .status()
        .expect("worktree add");
    assert!(wt_st.success());
    let wt_cp = capture_checkpoint(&wt_dir, "sess-wt", "t1", &[], &limits).expect("wt cp");
    assert!(wt_cp.repo_common_dir.is_absolute());

    // Symlink / junction in relative path is rejected fail-closed.
    let link_target = repo.path().join("link_target");
    std::fs::create_dir(&link_target).expect("mkdir target");
    let link_path = repo.path().join("link_dir");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&link_target, &link_path).is_ok();
    #[cfg(windows)]
    let linked = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            link_path.to_str().unwrap(),
            link_target.to_str().unwrap(),
        ])
        .output()
        .is_ok_and(|o| o.status.success());
    if linked {
        assert!(matches!(
            validate_rel_path(repo.path(), Path::new("link_dir/file.txt")),
            Err(CheckpointError::SymlinkOrSpecialFile(_))
        ));
    }

    // Traversing through a regular file triggers NotADirectory (Io) on Unix.
    let _ = capture_checkpoint(
        repo.path(),
        "sess-clean",
        "t5",
        &[Path::new("a.txt/child").to_path_buf()],
        &limits,
    );
}
