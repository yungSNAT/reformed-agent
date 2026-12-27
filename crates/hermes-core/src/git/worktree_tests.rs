// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn isolated_git_cmd() -> Command {
    #[cfg(windows)]
    const NULL_CONFIG: &str = "NUL";
    #[cfg(not(windows))]
    const NULL_CONFIG: &str = "/dev/null";
    let mut cmd = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL_CONFIG)
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn git(repo: &Path, args: &[&str]) {
    let output = isolated_git_cmd()
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

fn new_repo(repo: &Path) {
    std::fs::create_dir_all(repo).expect("create repo dir");
    git(repo, &["init", "-q"]);
    assert!(workspace_git(repo, LazyFetchGuard::NoPromisorRemote).is_some());
}

#[test]
fn worktree_git_lists_repo_and_tool_worktree_scopes_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    let out = worktree_git(&repo)
        .expect("worktree git")
        .output(
            WorktreeOp::List { porcelain: true },
            Duration::from_secs(30),
        )
        .expect("worktree list output");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("worktree "), "{text}");

    assert!(crate::traits::tool_worktree().is_none());
    let got = crate::traits::with_tool_worktree(repo.clone(), crate::traits::tool_worktree);
    assert_eq!(got, Some(repo));
    assert!(crate::traits::tool_worktree().is_none());
}

#[test]
fn a_folder_of_a_linked_worktree_maps_to_the_main_checkout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = canonicalize_clean(tmp.path()).expect("canonical tempdir");
    let repo = base.join("repo");
    new_repo(&repo);
    std::fs::create_dir(repo.join("docs")).expect("create docs");
    git(
        &repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ],
    );
    let tree = base.join("side");
    let tree_arg = tree.to_str().expect("utf8 tree path");
    git(&repo, &["worktree", "add", "-q", "-b", "side", tree_arg]);
    for folder in ["docs", "only-here"] {
        std::fs::create_dir(tree.join(folder)).expect("create folder in tree");
    }

    let (top, admin) = linked_worktree(&tree.join("docs")).expect("linked worktree");
    assert_eq!(top, tree);
    assert!(admin.starts_with(repo.join(".git")), "{admin:?}");
    for (folder, main) in [
        (tree.clone(), repo.clone()),
        (tree.join("docs"), repo.join("docs")),
        (tree.join("only-here"), repo.clone()),
    ] {
        assert_eq!(main_checkout_folder(&folder), Some(main), "{folder:?}");
    }
    assert_eq!(linked_worktree(&repo), None);
    assert_eq!(main_checkout_folder(&repo), None);
    let nested = tree.join("nested");
    new_repo(&nested);
    assert_eq!(linked_worktree(&nested), Some((tree.clone(), admin)));
    assert_eq!(main_checkout_folder(&nested), None);

    // A folder that only claims another repository's worktree is not one.
    let copy = base.join("copy");
    std::fs::create_dir(&copy).expect("create copy");
    std::fs::copy(tree.join(".git"), copy.join(".git")).expect("copy gitfile");
    assert_eq!(linked_worktree(&copy), None);
}

/// `worktree add` runs `post-checkout` and `reference-transaction` from the
/// hooks folder the repository names and checks files out through its smudge
/// filter, and `branch -d` runs `reference-transaction`, and git 2.54 also
/// runs the hook that config defines for them; a [`WorktreeGit`]
/// runs none of them, and git still refuses to remove a dirty tree.
#[cfg(unix)]
fn install_worktree_hooks_and_filter(tmp: &Path, repo: &Path, log: &Path) {
    std::fs::write(repo.join(".gitattributes"), "f.txt filter=x\n").expect("write gitattributes");
    std::fs::write(repo.join("f.txt"), "data\n").expect("write tracked file");
    git(repo, &["add", "-A"]);
    git(
        repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "i",
        ],
    );
    let hooks = repo.join("hooks");
    std::fs::create_dir(&hooks).expect("create hooks dir");
    let script = |path: &Path, body: &str| {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    };
    for hook in ["post-checkout", "reference-transaction"] {
        script(
            &hooks.join(hook),
            &format!("echo {hook} >> '{}'", log.display()),
        );
    }
    let filter = tmp.join("filter");
    script(&filter, &format!("echo filter >> '{}'\ncat", log.display()));
    git(repo, &["config", "core.hooksPath", "hooks"]);
    for key in ["filter.x.smudge", "filter.x.clean"] {
        git(
            repo,
            &["config", key, filter.to_str().expect("utf8 filter path")],
        );
    }
    git(repo, &["config", "filter.x.required", "true"]);
    let command = format!("echo config-hook >> '{}'", log.display());
    git(repo, &["config", "hook.cfg.command", &command]);
    for event in ["post-checkout", "reference-transaction"] {
        git(repo, &["config", "--add", "hook.cfg.event", event]);
    }
}

/// Whether this git runs hooks that config defines, new in 2.54.
#[cfg(unix)]
fn git_runs_config_hooks() -> bool {
    let out = isolated_git_cmd()
        .arg("version")
        .output()
        .expect("run git version");
    let text = String::from_utf8_lossy(&out.stdout);
    let mut numbers = text
        .trim_start_matches("git version ")
        .split('.')
        .map(|number| number.parse::<u32>().unwrap_or(0));
    (numbers.next(), numbers.next()) >= (Some(2), Some(54))
}

#[cfg(unix)]
#[test]
fn a_worktree_git_runs_no_hook_or_filter_and_never_forces() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    new_repo(&repo);
    let log = tmp.path().join("ran");
    install_worktree_hooks_and_filter(tmp.path(), &repo, &log);
    let run = |op: WorktreeOp| {
        let git = workspace_git(&repo, LazyFetchGuard::NoPromisorRemote).expect("workspace git");
        WorktreeGit::new(git)
            .output(op, Duration::from_secs(30))
            .expect("git output")
            .status
            .success()
    };
    let side = tmp.path().join("side");
    assert!(run(WorktreeOp::Add {
        branch: "side",
        path: &side,
    }));
    assert_eq!(
        std::fs::read_to_string(side.join("f.txt")).expect("read f.txt"),
        "data\n"
    );
    std::fs::write(side.join("new.txt"), "work").expect("write dirty file");
    assert!(!run(WorktreeOp::Remove(&side)), "removed a dirty tree");
    assert!(side.join("new.txt").exists());
    std::fs::remove_file(side.join("new.txt")).expect("remove dirty file");
    assert!(run(WorktreeOp::Remove(&side)));
    assert!(run(WorktreeOp::DeleteBranch("side")));
    assert!(!side.exists());
    let ran = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(ran.is_empty(), "ran: {ran}");

    let plain = tmp.path().join("plain");
    let plain_arg = plain.to_str().expect("utf8 plain path");
    git(&repo, &["worktree", "add", "-q", "-b", "plain", plain_arg]);
    git(&repo, &["worktree", "remove", plain_arg]);
    git(&repo, &["branch", "-d", "plain"]);
    let ran = std::fs::read_to_string(&log).expect("read hook log");
    for name in ["post-checkout", "reference-transaction", "filter"] {
        assert!(ran.contains(name), "{name} did not run: {ran}");
    }
    assert_eq!(ran.contains("config-hook"), git_runs_config_hooks());

    // Every git gets the override, whether or not it runs these hooks.
    let cmd = workspace_git(&repo, LazyFetchGuard::NoPromisorRemote)
        .expect("workspace git")
        .command(GitRead::Status);
    let env = |key: &str| {
        cmd.get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value?.to_str())
    };
    let hook = (0..64)
        .find(|n| env(&format!("GIT_CONFIG_KEY_{n}")) == Some("hook.cfg.enabled"))
        .expect("the hook is overridden");
    assert_eq!(env(&format!("GIT_CONFIG_VALUE_{hook}")), Some("false"));
}
