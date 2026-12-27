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
fn worktree_git_lists_the_repository() {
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
    assert!(text.starts_with("worktree "), "{text}");
}

/// A folder `tree` that is the worktree `t` of a repository in `base`, with its
/// admin folder in `kind`. Both hold only the files git links them with.
fn linked_tree(base: &Path, kind: &str) -> (PathBuf, PathBuf) {
    let tree = base.join(format!("{kind}-tree"));
    let admin = base.join("repo/.git").join(kind).join("t");
    std::fs::create_dir_all(tree.join("docs")).expect("create tree");
    std::fs::create_dir_all(&admin).expect("create admin folder");
    let gitfile = tree.join(".git");
    std::fs::write(&gitfile, format!("gitdir: {}\n", admin.display())).expect("write gitfile");
    std::fs::write(admin.join("gitdir"), format!("{}\n", gitfile.display())).expect("write gitdir");
    (tree, admin)
}

#[test]
fn a_worktree_and_its_admin_folder_must_name_each_other() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = canonicalize_clean(tmp.path()).expect("canonical tempdir");
    let (tree, admin) = linked_tree(&base, "worktrees");
    assert_eq!(worktree_admin(&tree), Some(admin.clone()));
    assert_eq!(worktree_admin(&tree.join("docs")), None);
    std::fs::write(admin.join("gitdir"), "../../../../worktrees-tree/.git\n")
        .expect("write relative gitdir");
    assert_eq!(worktree_admin(&tree), Some(admin));

    let copy = base.join("copy");
    std::fs::create_dir(&copy).expect("create copy");
    std::fs::copy(tree.join(".git"), copy.join(".git")).expect("copy gitfile");
    assert_eq!(worktree_admin(&copy), None);
    let (submodule, _) = linked_tree(&base, "modules");
    assert_eq!(worktree_admin(&submodule), None);
}

#[test]
fn a_marked_tree_is_shared_unless_it_is_being_removed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = canonicalize_clean(tmp.path()).expect("canonical tempdir");
    let (tree, admin) = linked_tree(&base, "worktrees");
    let docs = tree.join("docs");
    assert!(share_worktree(&docs).expect("unmarked tree").is_none());
    assert!(share_worktree(&base).expect("no tree").is_none());

    let mark = admin.join(WORKTREE_MARK);
    std::fs::write(&mark, "hermes/t\n").expect("write marker");
    let other = std::fs::File::open(&mark).expect("open marker");
    let first = share_worktree(&docs)
        .expect("share")
        .expect("a marked tree");
    let second = share_worktree(&tree)
        .expect("share")
        .expect("a marked tree");
    drop(first);
    assert!(other.try_lock().is_err(), "the second process holds it");
    drop(second);

    other.try_lock().expect("lock as prune does");
    let err = share_worktree(&docs).expect_err("the tree is going");
    assert!(err.to_string().contains("being removed"), "{err}");
    other.unlock().expect("prune ends");
    std::fs::remove_file(&mark).expect("remove marker");
    let err = worktree::share(&mark, other).expect_err("the tree went");
    assert!(err.to_string().contains("being removed"), "{err}");
}

/// Run in a child of this test binary, whose folder and environment are its own.
#[test]
fn a_process_holds_the_trees_it_works_in_until_it_ends() {
    const MARKS: &str = "WORKTREE_TEST_MARKS";
    const NAME: &str = "git::worktree_tests::a_process_holds_the_trees_it_works_in_until_it_ends";
    if let Some(marks) = std::env::var_os(MARKS) {
        hold_current_worktree().expect("hold both trees");
        for mark in std::env::split_paths(&marks) {
            let file = std::fs::File::open(&mark).expect("open marker");
            assert!(file.try_lock().is_err(), "{mark:?} is not held");
        }
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let trees = ["one", "two"].map(|name| {
        let base = tmp.path().join(name);
        std::fs::create_dir(&base).expect("create base");
        let base = canonicalize_clean(&base).expect("canonical base");
        let (tree, admin) = linked_tree(&base, "worktrees");
        let mark = admin.join(WORKTREE_MARK);
        std::fs::write(&mark, "hermes/t\n").expect("write marker");
        (tree, mark)
    });
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    child
        .args(["--exact", NAME, "--nocapture"])
        .env(
            MARKS,
            std::env::join_paths(trees.iter().map(|(_, mark)| mark)).expect("join markers"),
        )
        .env("TERMINAL_CWD", &trees[0].0)
        .current_dir(&trees[1].0);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        let here = std::env::current_dir().expect("current folder");
        child.env("LLVM_PROFILE_FILE", here.join(profile));
    }
    let out = output_within_timeout(&mut child, Duration::from_secs(30)).expect("child test");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{out:?}");
    for (_, mark) in &trees {
        let file = std::fs::File::open(mark).expect("open marker");
        file.try_lock().expect("free once the process has ended");
    }
}

/// `worktree add` runs `post-checkout` and `reference-transaction` from the
/// hooks folder the repository names and checks files out through its smudge
/// filter, and `branch -d` runs `reference-transaction`, and git 2.54 also
/// runs the hook that config defines for them, and `worktree remove` cleans a
/// changed file through the filter that the tree's own config names; a
/// [`WorktreeGit`] runs none of them, and git still refuses to remove a dirty
/// tree.
#[cfg(unix)]
fn install_worktree_hooks_and_filter(tmp: &Path, repo: &Path, log: &Path) {
    std::fs::write(
        repo.join(".gitattributes"),
        "f.txt filter=x\ng.txt filter=own\n",
    )
    .expect("write gitattributes");
    for name in ["f.txt", "g.txt"] {
        std::fs::write(repo.join(name), "data\n").expect("write tracked file");
    }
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
    let run_in = |dir: &Path, op: WorktreeOp| {
        let git = workspace_git(dir, LazyFetchGuard::NoPromisorRemote).expect("workspace git");
        WorktreeGit::new(git)
            .output(op, Duration::from_secs(30))
            .expect("git output")
            .status
            .success()
    };
    let run = |op: WorktreeOp| run_in(&repo, op);
    let side = tmp.path().join("side");
    assert!(run(WorktreeOp::Add {
        branch: "side",
        path: &side,
    }));
    assert_eq!(
        std::fs::read_to_string(side.join("f.txt")).expect("read f.txt"),
        "data\n"
    );
    git(&repo, &["config", "extensions.worktreeConfig", "true"]);
    let filter = tmp.path().join("filter");
    let filter = filter.to_str().expect("utf8 filter path");
    git(&side, &["config", "--worktree", "filter.own.clean", filter]);
    let remove = || {
        let op = WorktreeOp::Remove {
            root: &repo,
            tree: &side,
        };
        run_in(&side, op)
    };
    std::fs::write(side.join("new.txt"), "work").expect("write dirty file");
    assert!(!remove(), "removed a dirty tree");
    assert!(side.join("new.txt").exists());
    std::fs::remove_file(side.join("new.txt")).expect("remove dirty file");
    // The same text in a new file, which git has to read to see it is clean.
    std::fs::remove_file(side.join("g.txt")).expect("remove tracked file");
    std::fs::write(side.join("g.txt"), "data\n").expect("rewrite tracked file");
    assert!(remove());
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
