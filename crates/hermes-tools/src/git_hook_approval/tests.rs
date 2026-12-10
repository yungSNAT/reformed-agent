use super::*;
use hermes_core::authority::PermissionMode;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

fn context(repo: &Path) -> GitContext<'_> {
    static GIT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let git = GIT.get_or_init(|| {
        std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .filter(|p| p.is_absolute())
            .map(|p| p.join(if cfg!(windows) { "git.exe" } else { "git" }))
            .find(|p| p.is_file())
            .expect("Git on PATH")
    });
    GitContext {
        session_id: "first",
        git,
        repo,
    }
}

// Apply to discovery as well as setup. Neither may depend on the user's Git configuration.
pub(super) fn isolate_git(cmd: &mut Command) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TEMPLATE_DIR", "")
        .args(["-c", "commit.gpgSign=false"]);
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let status = git_command(context(dir.path()))
        .args(["init", "-q"])
        .status()
        .expect("git init");
    assert!(status.success());
    fs::create_dir_all(dir.path().join(".git/hooks")).unwrap();
    let cfg = git_command(context(dir.path()))
        .args(["config", "core.hooksPath", ".git/hooks"])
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
fn api_only_and_clean_repo_do_not_grant_execution() {
    let repo = init_repo();
    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);

    assert_eq!(
        evaluate_hook_approval(
            &supervised,
            context(repo.path()),
            1,
            GitHookOperation::ApiOnly,
            vec![],
            vec![],
            None
        ),
        HookApprovalDecision::NoGitRequested
    );

    assert_eq!(
        evaluate_hook_approval(
            &supervised,
            context(repo.path()),
            1,
            GitHookOperation::Push,
            vec!["refs/heads/main".into()],
            vec!["origin".into()],
            None
        ),
        HookApprovalDecision::NoHooksObserved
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
        context(repo.path()),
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
            context(repo.path()),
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
            context(repo.path()),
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
            context(repo.path()),
            7,
            GitHookOperation::Push,
            vec!["refs/heads/feature".into()],
            vec!["origin".into()],
            None,
        ),
        HookApprovalDecision::FullAccess
    );

    let check = |generation, reference: &str, arg: &str, token| {
        evaluate_hook_approval(
            &supervised,
            context(repo.path()),
            generation,
            GitHookOperation::Push,
            vec![reference.into()],
            vec![arg.into()],
            Some(token),
        )
    };
    let reference = "refs/heads/feature";
    let current = || match evaluate_hook_approval(
        &supervised,
        context(repo.path()),
        7,
        GitHookOperation::Push,
        vec![reference.into()],
        vec!["origin".into()],
        None,
    ) {
        HookApprovalDecision::RequireApproval(request) => request.approve_once(),
        other => panic!("expected a request, got {other:?}"),
    };
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            GitContext {
                session_id: "other",
                ..context(repo.path())
            },
            7,
            GitHookOperation::Push,
            vec![reference.into()],
            vec!["origin".into()],
            Some(current()),
        ),
        HookApprovalDecision::StaleApproval(_)
    ));
    for option in [
        "-Celsewhere",
        "-ccore.hooksPath=other",
        "--config-env=key=VAR",
        "--git-dir=other",
    ] {
        assert!(matches!(
            check(7, reference, option, current()),
            HookApprovalDecision::DenyAmbiguous(_)
        ));
    }
    assert_eq!(
        check(7, reference, "origin", req.approve_once()),
        HookApprovalDecision::MatchedSnapshot
    );
    for (generation, name, arg) in [
        (8, reference, "origin"),
        (7, "other", "origin"),
        (7, reference, "other"),
    ] {
        assert!(matches!(
            check(generation, name, arg, current()),
            HookApprovalDecision::StaleApproval(_)
        ));
    }
    let token = current();
    write_hook(&hook_path, "#!/bin/sh\nexit 1\n");
    assert!(matches!(
        check(7, reference, "origin", token),
        HookApprovalDecision::StaleApproval(_)
    ));
    let token = current();
    fs::remove_file(&hook_path).unwrap();
    assert!(matches!(
        check(7, reference, "origin", token),
        HookApprovalDecision::StaleApproval(_)
    ));
}

#[test]
fn respects_relative_and_absolute_core_hooks_path_and_operations() {
    let repo = init_repo();
    let custom_rel = repo.path().join("custom-hooks");
    write_hook(&custom_rel.join("pre-commit"), "#!/bin/sh\nexit 0\n");

    let status = git_command(context(repo.path()))
        .args(["config", "core.hooksPath", "custom-hooks"])
        .status()
        .expect("git config");
    assert!(status.success());

    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);
    let decision = evaluate_hook_approval(
        &supervised,
        context(repo.path()),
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
    let status = git_command(context(repo.path()))
        .args([
            "config",
            "core.hooksPath",
            &abs_dir.path().to_string_lossy(),
        ])
        .status()
        .expect("git config abs");
    assert!(status.success());

    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            context(repo.path()),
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
    assert!(GitHookOperation::OtherRefUpdate
        .candidate_hooks()
        .contains(&"reference-transaction"));
    assert!(GitHookOperation::Commit
        .candidate_hooks()
        .contains(&"post-rewrite"));
    assert!(GitHookOperation::Rebase
        .candidate_hooks()
        .contains(&"post-index-change"));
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
            context(not_a_repo.path()),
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
            context(not_a_repo.path()),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::FullAccess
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
            context(repo.path()),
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
    let status = git_command(context(bare.path()))
        .args(["init", "--bare", "-q"])
        .status()
        .expect("git init bare");
    assert!(status.success());
    let cfg = git_command(context(bare.path()))
        .args(["config", "core.hooksPath", "hooks"])
        .status()
        .expect("git config bare hooksPath");
    assert!(cfg.success());

    let hooks_dir = bare.path().join("hooks");
    fs::create_dir_all(hooks_dir.join("pre-push")).expect("dir named pre-push");
    let supervised = PermissionEnvelope::from_mode(PermissionMode::Supervised);
    // A directory is ambiguous, even if Git would skip it on this platform.
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            context(bare.path()),
            1,
            GitHookOperation::Push,
            vec![],
            vec![],
            None,
        ),
        HookApprovalDecision::DenyAmbiguous(_)
    ));

    // Empty core.hooksPath fails closed as ambiguous.
    let status = git_command(context(bare.path()))
        .args(["config", "core.hooksPath", ""])
        .status()
        .expect("git config empty");
    assert!(status.success());
    assert!(matches!(
        evaluate_hook_approval(
            &supervised,
            context(bare.path()),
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
        discover_hooks(context(&repo.path().join(".git")), GitHookOperation::Push),
        HookDiscoveryOutcome::Ambiguous(_)
    ));
    assert!(inspect_hook_file(Path::new("bad\0hook"), "pre-push").is_err());

    #[cfg(unix)]
    {
        let dangling = repo.path().join(".git").join("hooks").join("pre-push");
        std::os::unix::fs::symlink(repo.path().join("does-not-exist"), &dangling)
            .expect("dangling symlink");
        assert!(matches!(
            discover_hooks(context(repo.path()), GitHookOperation::Push),
            HookDiscoveryOutcome::Ambiguous(_)
        ));
        fs::remove_file(&dangling).unwrap();
    }
    let status = git_command(context(repo.path()))
        .args(["config", "--unset", "core.hooksPath"])
        .status()
        .unwrap();
    assert!(status.success());
    let HookDiscoveryOutcome::Verified(found) =
        discover_hooks(context(repo.path()), GitHookOperation::Push)
    else {
        panic!("expected default hooks directory");
    };
    assert_eq!(found.hooks_dir, found.repo_common_dir.join("hooks"));

    // Corrupt .git/config causes git config core.hooksPath to fail with non-1 exit status.
    let bad_cfg = init_repo();
    fs::write(bad_cfg.path().join(".git").join("config"), "[broken\n").expect("bad cfg");
    assert!(resolve_hooks_dir(context(bad_cfg.path()), bad_cfg.path(), bad_cfg.path()).is_err());
}

#[test]
fn configured_hooks_in_includes_and_relative_programs_are_refused() {
    let repo = init_repo();
    let ctx = context(repo.path());
    let include = repo.path().join("extra.config");
    fs::write(
        &include,
        "[hook \"local\"]\n event = post-rewrite\n command = false\n",
    )
    .unwrap();
    assert!(git_command(ctx)
        .args(["config", "include.path"])
        .arg(&include)
        .status()
        .unwrap()
        .success());
    assert!(matches!(
        discover_hooks(ctx, GitHookOperation::Commit),
        HookDiscoveryOutcome::Ambiguous(_)
    ));
    assert!(matches!(
        discover_hooks(
            GitContext {
                session_id: "first",
                git: Path::new("git"),
                ..ctx
            },
            GitHookOperation::Push
        ),
        HookDiscoveryOutcome::Ambiguous(_)
    ));
}

#[test]
fn retargeting_the_worktree_invalidates_an_unchanged_absolute_hook() {
    let repo = init_repo();
    let other = TempDir::new().unwrap();
    let hooks = repo.path().join(".git/hooks");
    write_hook(&hooks.join("pre-commit"), "#!/bin/sh\nexit 0\n");
    let set = |key: &str, value: &Path| {
        let status = git_command(context(repo.path()))
            .args(["config", key])
            .arg(value)
            .status()
            .unwrap();
        assert!(status.success());
    };
    set("core.hooksPath", &hooks);
    let evaluate = |token| {
        evaluate_hook_approval(
            &PermissionEnvelope::from_mode(PermissionMode::Supervised),
            context(repo.path()),
            7,
            GitHookOperation::Commit,
            vec![],
            vec![],
            token,
        )
    };
    let HookApprovalDecision::RequireApproval(request) = evaluate(None) else {
        panic!("expected approval request");
    };
    assert_eq!(request.worktree, Some(canonical(repo.path()).unwrap()));
    let receipt = request.approve_once();
    set("core.worktree", other.path());
    let HookApprovalDecision::StaleApproval(changed) = evaluate(Some(receipt)) else {
        panic!("expected stale approval after changing core.worktree");
    };
    assert_eq!(changed.worktree, Some(canonical(other.path()).unwrap()));
}

#[test]
fn linked_worktrees_and_trailing_spaces_are_distinct() {
    let repo = init_repo();
    let ctx = context(repo.path());
    assert!(git_command(ctx)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture"
        ])
        .status()
        .unwrap()
        .success());
    let other = TempDir::new().unwrap();
    let worktree = other.path().join("linked");
    assert!(git_command(ctx)
        .args(["worktree", "add", "--detach"])
        .arg(&worktree)
        .status()
        .unwrap()
        .success());
    let hooks = repo.path().join("shared hooks");
    write_hook(&hooks.join("post-rewrite"), "#!/bin/sh\nexit 0\n");
    assert!(git_command(ctx)
        .args(["config", "core.hooksPath"])
        .arg(&hooks)
        .status()
        .unwrap()
        .success());
    let request = |path: &Path| match evaluate_hook_approval(
        &PermissionEnvelope::from_mode(PermissionMode::Supervised),
        context(path),
        7,
        GitHookOperation::Commit,
        vec![],
        vec!["--amend".into(), "-C".into(), "HEAD".into()],
        None,
    ) {
        HookApprovalDecision::RequireApproval(req) => req,
        other => panic!("expected the rewrite hook, got {other:?}"),
    };
    let primary = request(repo.path());
    let linked = request(&worktree);
    assert_eq!(primary.hooks, linked.hooks);
    assert_eq!(primary.repo_common_dir, linked.repo_common_dir);
    assert_ne!(primary.git_dir, linked.git_dir);
    assert_ne!(primary.binding_sha256(), linked.binding_sha256());
    assert_eq!(
        single_path(&format!("{} \n", repo.path().display())).unwrap(),
        PathBuf::from(format!("{} ", repo.path().display()))
    );
    let malformed = format!("{0}\n{0}\ninvalid\n", repo.path().display());
    assert!(parse_rev_parse_dirs(&malformed).is_err());
    let ambiguous = format!("{0}\r\n{0}\nfalse\n", repo.path().display());
    assert!(parse_rev_parse_dirs(&ambiguous).is_err());
}

#[cfg(windows)]
#[test]
fn executable_alias_and_network_hooks_directory_are_ambiguous() {
    let repo = init_repo();
    let ctx = context(repo.path());
    let alias = repo.path().join(".git/hooks/pre-commit.exe");
    write_hook(&alias, "unused");
    assert!(matches!(
        discover_hooks(ctx, GitHookOperation::Commit),
        HookDiscoveryOutcome::Ambiguous(reason) if reason.contains("pre-commit.exe")
    ));
    fs::remove_file(alias).unwrap();
    assert!(git_command(ctx)
        .args(["config", "core.hooksPath", r"\\invalid.example\share\hooks"])
        .status()
        .unwrap()
        .success());
    assert!(resolve_hooks_dir(ctx, repo.path(), repo.path()).is_err());
}

#[cfg(unix)]
#[test]
fn invalid_git_commands_and_unrepresentable_directories_fail_closed() {
    use std::os::unix::fs::PermissionsExt;
    let repo = init_repo();
    let git = repo.path().join("not-git");
    fs::write(&git, "#!/bin/sh\nexit 2\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o600)).unwrap();
    let ctx = GitContext {
        git: &git,
        ..context(repo.path())
    };
    assert!(matches!(
        discover_hooks(ctx, GitHookOperation::Commit),
        HookDiscoveryOutcome::Ambiguous(_)
    ));
    assert!(resolve_hooks_dir(ctx, repo.path(), repo.path()).is_err());
    assert!(inspect_hook_file(&git, "pre-commit").unwrap().is_none());
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(resolve_hooks_dir(ctx, repo.path(), repo.path()).is_err());

    let ambiguous = repo.path().join("line\nbreak");
    fs::create_dir(&ambiguous).unwrap();
    assert!(canonical(&ambiguous).is_err());
    let base = repo.path().canonicalize().unwrap();
    assert!(check_hooks_dir(&base.join("absent/hooks")).is_ok());
    assert!(check_hooks_dir(&base.join("x".repeat(8192))).is_err());
}

#[cfg(unix)]
#[test]
fn non_utf8_paths_links_and_pipes_are_refused() {
    use std::os::unix::ffi::OsStrExt;
    let repo = init_repo();
    let ctx = context(repo.path());
    let path = std::ffi::OsStr::from_bytes(b"bad-\xff");
    assert!(git_command(ctx)
        .args(["config", "core.hooksPath"])
        .arg(path)
        .status()
        .unwrap()
        .success());
    assert!(matches!(
        discover_hooks(ctx, GitHookOperation::Commit),
        HookDiscoveryOutcome::Ambiguous(_)
    ));
    let ordinary = repo.path().join("ordinary");
    write_hook(&ordinary, "#!/bin/sh\nexit 0\n");
    let link = repo.path().join("link");
    std::os::unix::fs::symlink(&ordinary, &link).unwrap();
    assert!(inspect_hook_file(&link, "pre-commit").is_err());
    let redirected = repo.path().join("redirected");
    std::os::unix::fs::symlink(repo.path().join(".git"), &redirected).unwrap();
    assert!(check_hooks_dir(&redirected.join("hooks")).is_err());
    assert!(check_hooks_dir(&repo.path().join("../hooks")).is_err());
    let fifo = repo.path().join("fifo");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    assert!(inspect_hook_file(&fifo, "pre-commit").is_err());
}
