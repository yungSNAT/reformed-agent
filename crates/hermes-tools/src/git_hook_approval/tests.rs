use super::*;
use hermes_core::authority::PermissionMode;
use std::process::Command;
use tempfile::TempDir;

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(status.success());
    let cfg = Command::new("git")
        .args(["config", "core.hooksPath", ".git/hooks"])
        .current_dir(dir.path())
        .status()
        .expect("git config hooksPath");
    assert!(cfg.success());
    dir
}

fn write_hook(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create hook dir");
    }
    fs::write(path, body).expect("write hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).expect("chmod");
    }
}

#[test]
fn api_only_and_clean_repo_allow_without_prompt() {
    let repo = init_repo();
    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);

    assert_eq!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            1,
            GitHookOperation::ApiOnly,
            vec![],
            vec![],
            None
        ),
        HookApprovalDecision::Allow
    );

    assert_eq!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            1,
            GitHookOperation::Push,
            vec!["refs/heads/main".into()],
            vec!["origin".into()],
            None
        ),
        HookApprovalDecision::Allow
    );
}

#[test]
fn detects_hook_requires_one_shot_approval_and_invalidates_on_change_or_reuse() {
    let repo = init_repo();
    let hook_path = repo.path().join(".git").join("hooks").join("pre-push");
    write_hook(&hook_path, "#!/bin/sh\nexit 0\n");

    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);
    let auto_edits = PermissionEnvelope::from_mode(PermissionMode::AutoAcceptEdits);
    let auto_mode = PermissionEnvelope::from_mode(PermissionMode::Auto);
    let full = PermissionEnvelope::from_mode(PermissionMode::FullAccess);

    // Supervised, AutoAcceptEdits and Auto all require approval; FullAccess allows.
    let req = match evaluate_hook_approval(
        &supervised,
        repo.path(),
        7,
        GitHookOperation::Push,
        vec!["refs/heads/feature".into()],
        vec!["origin".into()],
        None,
    ) {
        HookApprovalDecision::RequireApproval(r) => r,
        other => panic!("expected RequireApproval, got {other:?}"),
    };
    assert_eq!(req.hooks.len(), 1);
    assert_eq!(req.hooks[0].name, "pre-push");
    assert_eq!(req.hooks[0].sha256.len(), 64);

    assert!(matches!(
        evaluate_hook_approval(
            &auto_edits,
            repo.path(),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            None,
        ),
        HookApprovalDecision::RequireApproval(_)
    ));
    assert!(matches!(
        evaluate_hook_approval(
            &auto_mode,
            repo.path(),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            None,
        ),
        HookApprovalDecision::RequireApproval(_)
    ));
    assert_eq!(
        evaluate_hook_approval(
            &full,
            repo.path(),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            None,
        ),
        HookApprovalDecision::Allow
    );

    // Mint one-shot token and verify it fails on modified ref, arg, generation or hook content.
    let mut tok = req.approve_once();
    assert!(!tok.is_consumed());
    assert_eq!(tok.binding_sha256(), req.binding_sha256());

    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            8, // changed session generation
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            Some(&mut tok),
        ),
        HookApprovalDecision::StaleApproval(_)
    ));
    assert!(!tok.is_consumed());

    // Exact match consumes the token once.
    assert_eq!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            Some(&mut tok),
        ),
        HookApprovalDecision::Allow
    );
    assert!(tok.is_consumed());

    // Replay of consumed token is rejected as stale.
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            Some(&mut tok),
        ),
        HookApprovalDecision::StaleApproval(_)
    ));

    // Fresh token invalidated when hook file changes on disk.
    let mut tok2 = req.approve_once();
    write_hook(&hook_path, "#!/bin/sh\necho changed\n");
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            Some(&mut tok2),
        ),
        HookApprovalDecision::StaleApproval(_)
    ));
}

#[test]
fn respects_relative_and_absolute_core_hooks_path_and_operations() {
    let repo = init_repo();
    let custom_rel = repo.path().join("custom-hooks");
    write_hook(&custom_rel.join("pre-commit"), "#!/bin/sh\nexit 0\n");

    let status = Command::new("git")
        .args(["config", "core.hooksPath", "custom-hooks"])
        .current_dir(repo.path())
        .status()
        .expect("git config");
    assert!(status.success());

    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);
    let decision = evaluate_hook_approval(
        &supervised,
        repo.path(),
        1,
        GitHookOperation::Commit,
        vec![],
        vec![],
        None,
    );
    match decision {
        HookApprovalDecision::RequireApproval(req) => {
            assert_eq!(req.hooks.len(), 1);
            assert_eq!(req.hooks[0].name, "pre-commit");
        }
        other => panic!("expected RequireApproval, got {other:?}"),
    }

    // Absolute core.hooksPath
    let abs_dir = TempDir::new().expect("abs hooks");
    write_hook(&abs_dir.path().join("post-checkout"), "#!/bin/sh\nexit 0\n");
    let status = Command::new("git")
        .args([
            "config",
            "core.hooksPath",
            &abs_dir.path().to_string_lossy(),
        ])
        .current_dir(repo.path())
        .status()
        .expect("git config abs");
    assert!(status.success());

    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            1,
            GitHookOperation::Checkout,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::RequireApproval(_)
    ));

    // Candidate hook lists for Merge, Rebase, OtherRefUpdate.
    assert!(GitHookOperation::Merge
        .candidate_hooks()
        .contains(&"pre-merge-commit"));
    assert!(GitHookOperation::Rebase
        .candidate_hooks()
        .contains(&"pre-rebase"));
    assert_eq!(
        GitHookOperation::OtherRefUpdate.candidate_hooks(),
        &["reference-transaction"]
    );
    for op in [
        GitHookOperation::Commit,
        GitHookOperation::Push,
        GitHookOperation::Merge,
        GitHookOperation::Rebase,
        GitHookOperation::Checkout,
        GitHookOperation::OtherRefUpdate,
        GitHookOperation::ApiOnly,
    ] {
        assert!(!op.tag().is_empty());
    }
}

#[test]
fn ambiguous_repo_or_oversized_hook_denies_below_full_access() {
    let not_a_repo = TempDir::new().expect("not a repo");
    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);
    let full = PermissionEnvelope::from_mode(PermissionMode::FullAccess);

    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            not_a_repo.path(),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::DenyAmbiguous(_)
    ));
    assert_eq!(
        evaluate_hook_approval(
            &full,
            not_a_repo.path(),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::Allow
    );

    // Oversized hook rejected as ambiguous.
    let repo = init_repo();
    let hook_path = repo.path().join(".git").join("hooks").join("pre-push");
    fs::create_dir_all(hook_path.parent().expect("parent")).expect("mkdir");
    let big = vec![b'a'; (MAX_HOOK_BYTES as usize) + 1];
    fs::write(&hook_path, big).expect("write big");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&hook_path).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&hook_path, perms).expect("chmod");
    }
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            repo.path(),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::DenyAmbiguous(_)
    ));
}

#[test]
fn bare_repo_and_empty_or_directory_hooks_handled_safely() {
    let bare = TempDir::new().expect("bare");
    let status = Command::new("git")
        .args(["init", "--bare", "-q"])
        .current_dir(bare.path())
        .status()
        .expect("git init bare");
    assert!(status.success());
    let cfg = Command::new("git")
        .args(["config", "core.hooksPath", "hooks"])
        .current_dir(bare.path())
        .status()
        .expect("git config bare hooksPath");
    assert!(cfg.success());

    let hooks_dir = bare.path().join("hooks");
    fs::create_dir_all(hooks_dir.join("pre-push")).expect("dir named pre-push");
    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);
    // Directory named like a hook is ignored, not treated as an executable hook.
    assert_eq!(
        evaluate_hook_approval(
            &supervised,
            bare.path(),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::Allow
    );

    // Empty core.hooksPath fails closed as ambiguous.
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ""])
        .current_dir(bare.path())
        .status()
        .expect("git config empty");
    assert!(status.success());
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            bare.path(),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::DenyAmbiguous(_)
    ));

    // Cover ApiOnly candidate_hooks, short rev-parse, .git dir without worktree,
    // invalid .git/config, unset hooksPath default, bad hook path IO error and symlink hook.
    assert!(GitHookOperation::ApiOnly.candidate_hooks().is_empty());
    assert!(parse_rev_parse_dirs("only-one-line").is_err());

    let repo = init_repo();
    assert!(matches!(
        discover_hooks(&repo.path().join(".git"), GitHookOperation::Push),
        HookDiscoveryOutcome::Ambiguous(_)
    ));
    assert!(inspect_hook_file(Path::new("bad\0hook"), "pre-push").is_err());

    #[cfg(unix)]
    {
        let dangling = repo.path().join(".git").join("hooks").join("pre-push");
        std::os::unix::fs::symlink(repo.path().join("does-not-exist"), &dangling)
            .expect("dangling symlink");
        assert!(matches!(
            discover_hooks(repo.path(), GitHookOperation::Push),
            HookDiscoveryOutcome::Ambiguous(_)
        ));
        let _ = fs::remove_file(&dangling);
        // Unset local core.hooksPath so default common_dir/hooks fallback runs on clean runners.
        let _ = Command::new("git")
            .args(["config", "--unset", "core.hooksPath"])
            .current_dir(repo.path())
            .status();
        let _ = discover_hooks(repo.path(), GitHookOperation::Push);
    }

    // Corrupt .git/config causes git config core.hooksPath to fail with non-1 exit status.
    let bad_cfg = init_repo();
    fs::write(bad_cfg.path().join(".git").join("config"), "[broken\n").expect("bad cfg");
    assert!(resolve_hooks_dir(bad_cfg.path(), bad_cfg.path(), bad_cfg.path()).is_err());
}
