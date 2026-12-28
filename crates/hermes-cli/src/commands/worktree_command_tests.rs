// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::process::Command;

use super::*;
use crate::test_env_lock;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_CONFIG_COUNT",
    ] {
        cmd.env_remove(key);
    }
    let out = cmd
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git output");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A repository on `main` with one commit, at `<tmp>/proj`.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("proj");
    std::fs::create_dir(&root).expect("create repo dir");
    run_git(&root, &["init", "-q", "-b", "main"]);
    run_git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("a.txt"), "hello\n").expect("write a.txt");
    run_git(&root, &["add", "-A"]);
    run_git(&root, &["commit", "-q", "-m", "init"]);
    // Git for Windows rejects verbatim paths such as `\\?\C:\...` in add.
    #[cfg(not(windows))]
    let root = root.canonicalize().expect("canonical repo root");
    (tmp, root)
}

#[test]
fn a_one_shot_that_starts_with_a_path_gets_a_tree_but_a_command_does_not() {
    if !crate::isolated_test_profile::enter(
        "commands::worktree_command::tests::a_one_shot_that_starts_with_a_path_gets_a_tree_but_a_command_does_not",
    ) {
        return;
    }
    // Only a run that wants a tree minds that the terminal is not local.
    let mut config = GatewayConfig {
        worktree: true,
        ..GatewayConfig::default()
    };
    config.terminal.backend = hermes_config::TerminalBackendType::Docker;
    for (text, wants_tree) in [
        ("/home/ana/error.log why?", true),
        ("/worktree prune", false),
    ] {
        for args in [
            &["reformed", "-z", text][..],
            &["reformed", "chat", "--query", text],
        ] {
            let cli = <crate::Cli as clap::Parser>::try_parse_from(args).unwrap();
            let mut command = cli.effective_command();
            let started = start_in_worktree(&cli, &mut command, Some(&config));
            assert_eq!(started.is_err(), wants_tree, "{args:?}: {started:?}");
        }
    }
}

/// The repository's branches, one per line.
fn branches(root: &Path) -> String {
    run_git(
        root,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

fn text(words: &[&str], cwd: &Path) -> String {
    worktree(&args(words), cwd, "").expect("worktree text")
}

struct Tree {
    path: PathBuf,
    branch: String,
}

fn new_tree(cwd: &Path, name: &str) -> Tree {
    let created = text(&["new", name], cwd);
    let after = |label: &str| {
        let found = created.lines().find_map(|line| line.strip_prefix(label));
        found.unwrap_or_else(|| panic!("no {label:?} in {created}"))
    };
    Tree {
        path: PathBuf::from(after("✓ Worktree created: ")),
        branch: after("  Branch: ").to_string(),
    }
}

fn add_hand_worktrees(root: &Path) -> Vec<PathBuf> {
    let other = root.join(".worktrees/other");
    let hand = root.join(".worktrees/hand");
    for (tree, branch) in [(&other, "feature"), (&hand, "hermes/hand")] {
        let path = tree.to_str().expect("utf8 tree path");
        run_git(root, &["worktree", "add", "-q", "-b", branch, path]);
    }
    std::fs::create_dir(root.join(".worktrees/stray")).expect("mkdir stray");
    std::fs::write(root.join(".worktrees/file"), "").expect("write stray file");
    vec![other, hand]
}

/// The marker of the tree `name`, open but not locked.
fn marker(root: &Path, name: &str) -> std::fs::File {
    let admin = root.join(".git/worktrees").join(name);
    std::fs::File::open(admin.join(WORKTREE_MARK)).expect("open marker")
}

/// The same folder in the form the tests compare.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().expect("canonical path")
}

#[test]
fn outside_a_repository_each_subcommand_says_so() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert!(text(&[], tmp.path()).contains(NOT_IN_REPO));
    assert!(text(&["new"], tmp.path()).contains("requires being inside a git repository"));
    for sub in ["list", "prune"] {
        assert_eq!(text(&[sub], tmp.path()), NOT_IN_REPO);
    }
}

#[test]
fn a_repository_whose_config_names_a_user_gets_no_git() {
    let (_tmp, root) = repo();
    run_git(&root, &["config", "core.excludesFile", "~r2058-croft/x"]);
    let err = worktree(&args(&["list"]), &root, "").expect_err("refuse user config");
    assert!(err.contains("could not be run safely"), "{err}");
}

#[test]
fn status_names_the_tree_only_inside_one_made_here() {
    let (_tmp, root) = repo();
    let none = text(&["status"], &root);
    assert!(none.contains("not in a worktree made by"), "{none}");
    assert!(none.contains("/worktree new [name]:"), "{none}");
    let tree = new_tree(&root, "t");
    let shown = text(&["SHOW"], &tree.path);
    assert!(shown.contains("works in the worktree"), "{shown}");
    assert!(shown.contains("Made on branch: hermes/t\n"), "{shown}");
    add_hand_worktrees(&root);
    assert_eq!(text(&[], &root.join(".worktrees/hand")), none);
    let unknown = text(&["frob"], &root);
    assert!(unknown.contains("Unknown /worktree subcommand: frob") && unknown.contains(USAGE));
}

#[test]
fn new_prints_the_command_that_continues_the_conversation_there() {
    use clap::Parser;
    let (_tmp, root) = repo();
    let cli = |words: &[&str]| Cli::try_parse_from(words).ok();
    let options = continue_options(cli(&["reformed", "--profile", "work"]), Some("s-1"));
    let created = worktree(&args(&["add", "fix", "login"]), &root, &options).expect("create");
    let command = "reformed --worktree=fix-login --profile work resume s-1";
    assert!(created.ends_with(&format!("\n    {command}")), "{created}");
    let words: Vec<_> = command.split(' ').collect();
    let parsed = cli(&words).expect("a command the program accepts");
    assert_eq!(parsed.worktree.as_deref(), Some("fix-login"));
    assert_eq!(parsed.profile.as_deref(), Some("work"));
    assert!(matches!(
        parsed.effective_command(),
        crate::cli::CliCommand::Resume(_)
    ));
    let home = continue_options(cli(&["reformed", "--config-dir", "a b"]), None);
    assert_eq!(
        home,
        format!(" --config-dir {}", shell_word("a b", cfg!(windows)))
    );
    assert_eq!(shell_word("a b", true), "\"a b\"");
    assert_eq!(shell_word("a $b", false), "'a $b'");
    assert_eq!(shell_word("/srv/home", false), "/srv/home");
    assert_eq!(continue_options(None, None), "");
}

#[test]
fn list_shows_the_repository() {
    let (_tmp, root) = repo();
    let out = text(&["ls"], &root);
    assert!(out.starts_with("  ") && out.contains("[main]"), "{out}");
}

#[test]
fn new_creates_a_named_tree_on_a_hermes_branch_and_ignores_the_folder() {
    let (_tmp, root) = repo();
    std::fs::write(root.join(".gitignore"), "target").expect("write gitignore");
    let tree = new_tree(&root, "fix login");
    assert_eq!(real(&tree.path), real(&root.join(".worktrees/fix-login")));
    assert_eq!(tree.branch, "hermes/fix-login");
    assert_eq!(
        std::fs::read_to_string(tree.path.join("a.txt")).expect("read worktree a.txt"),
        "hello\n"
    );
    assert_eq!(
        run_git(&tree.path, &["branch", "--show-current"]),
        "hermes/fix-login"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).expect("read gitignore"),
        "target\n.worktrees/\n"
    );
    let names: Vec<_> = std::fs::read_dir(&root)
        .expect("read repo dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    assert!(
        !names.iter().any(|n| n.to_string_lossy().ends_with(".tmp")),
        "{names:?}"
    );
    // Creating a second tree from inside the first must stay under `<repo>/.worktrees`.
    let second = new_tree(&tree.path, "second");
    assert_eq!(real(&second.path), real(&root.join(".worktrees/second")));
    assert!(!tree.path.join(".worktrees").exists());
    assert!(!tree.path.join(".gitignore").exists());
    let ignore = std::fs::read_to_string(root.join(".gitignore")).expect("read gitignore");
    assert_eq!(ignore.matches(".worktrees/").count(), 1);
    let listed = text(&["list"], &tree.path);
    assert!(
        listed.contains("fix-login") && listed.contains("second"),
        "{listed}"
    );
    let pruned = text(&["prune", "--dry-run"], &tree.path);
    assert!(pruned.contains("would remove second"), "{pruned}");
}

#[test]
fn ignore_append_keeps_the_open_file_and_pending_edits() {
    use std::io::Write;
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join(".gitignore");
    std::fs::write(&path, "local\r\npending").expect("write gitignore");
    let mut editor = std::fs::OpenOptions::new()
        .read(true)
        .append(true)
        .open(&path)
        .expect("open gitignore");
    editor.try_lock().expect("lock gitignore");
    assert!(ignore_worktrees(tmp.path()).is_err());
    editor.unlock().expect("release editor lock");
    ignore_worktrees(tmp.path()).expect("append worktrees");
    editor.write_all(b"later\r\n").expect("append editor line");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read gitignore"),
        "local\r\npending\r\n.worktrees/\r\nlater\r\n"
    );
}

#[test]
fn new_without_a_name_picks_a_random_hermes_name() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "");
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).expect("read gitignore"),
        ".worktrees/\n"
    );
    let name = tree
        .path
        .file_name()
        .expect("worktree filename")
        .to_string_lossy()
        .to_string();
    assert!(name.starts_with("hermes-") && name.len() == 15, "{name}");
    let tree = new_tree(&root, "!!!");
    assert!(tree.branch.starts_with("hermes/hermes-"));
}

#[test]
fn names_are_cleaned_so_they_stay_in_the_worktree_folder() {
    for (raw, want) in [
        ("weird name!@#", Some("weird-name")),
        ("../../etc/passwd", Some("etc-passwd")),
        ("--force", Some("force")),
        (r"..\..\win", Some("win")),
        ("C:\\x", Some("C-x")),
        ("..", None),
        ("///", None),
        ("", None),
        ("console", Some("console")),
        ("com", Some("com")),
    ] {
        assert_eq!(
            tree_name(raw).expect("tree name").as_deref(),
            want,
            "{raw:?}"
        );
    }
    let long = tree_name(&format!("{}-tail", "a".repeat(39)))
        .expect("long tree name")
        .expect("non-empty name");
    assert_eq!(long, "a".repeat(39), "trailing '-' after the cut goes too");
    for device in ["CON", "nul.txt", "com1", "LPT9", "aux"] {
        let err = tree_name(device).expect_err("reserved device name");
        assert!(err.contains("reserved device name"), "{device}: {err}");
    }

    let (_tmp, root) = repo();
    let tree = new_tree(&root, "../../outside");
    assert_eq!(real(&tree.path), real(&root.join(".worktrees/outside")));
    assert!(!root.parent().expect("parent").join("outside").exists());
}

#[test]
fn a_taken_name_or_branch_or_bad_ref_is_refused_and_leaves_nothing() {
    let (_tmp, root) = repo();
    new_tree(&root, "dup");
    let err = worktree(&args(&["new", "dup"]), &root, "").expect_err("duplicate worktree");
    assert!(err.contains("Worktree already exists"), "{err}");

    run_git(&root, &["branch", "hermes/taken"]);
    let err = create(&root, "taken").expect_err("existing branch");
    assert!(err.contains("Branch already exists: hermes/taken"), "{err}");
    assert!(!root.join(".worktrees/taken").exists());

    let err = create(&root, "a..b").expect_err("invalid ref");
    assert!(err.contains("Failed to create worktree"), "{err}");
    assert!(!root.join(".worktrees/a..b").exists());
    assert_eq!(branches(&root), "hermes/dup\nhermes/taken\nmain");

    let err = create(&root, "nul").expect_err("reserved device");
    assert!(err.contains("reserved device name"), "{err}");
}

#[test]
fn a_file_at_the_worktrees_path_is_preserved() {
    let (_tmp, root) = repo();
    let path = root.join(".worktrees");
    std::fs::write(&path, "keep").expect("write file");
    let err = create(&root, "x").expect_err("refuse a regular file");
    assert!(err.contains("is not a folder in the repository"), "{err}");
    assert_eq!(std::fs::read_to_string(path).expect("read file"), "keep");
}

#[cfg(unix)]
#[test]
fn ignore_does_not_create_the_target_of_a_dangling_link() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("missing");
    std::os::unix::fs::symlink(&target, tmp.path().join(".gitignore")).expect("symlink ignore");
    ignore_worktrees(tmp.path()).expect_err("refuse dangling symlink");
    assert!(!target.try_exists().expect("check target"));
}

#[cfg(unix)]
#[test]
fn a_linked_worktrees_folder_or_gitignore_or_fifo_is_not_followed() {
    let (tmp, root) = repo();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).expect("create outside dir");
    std::os::unix::fs::symlink(&outside, root.join(".worktrees")).expect("symlink worktrees");
    let err = create(&root, "x").expect_err("refuse symlinked worktrees");
    assert!(err.contains("is not a folder in the repository"), "{err}");
    assert_eq!(
        std::fs::read_dir(&outside).expect("read outside").count(),
        0
    );

    let (tmp, root) = repo();
    let target = tmp.path().join("elsewhere");
    std::fs::write(&target, "keep").expect("write target");
    std::os::unix::fs::symlink(&target, root.join(".gitignore")).expect("symlink gitignore");
    new_tree(&root, "y");
    assert_eq!(
        std::fs::read_to_string(&target).expect("read target"),
        "keep"
    );

    let (tmp, root) = repo();
    let status = Command::new("mkfifo")
        .arg(root.join(".gitignore"))
        .status()
        .expect("run mkfifo");
    assert!(status.success(), "mkfifo failed: {status}");
    let err = ignore_worktrees(&root).expect_err("refuse fifo");
    assert!(err.to_string().contains("not a regular file"), "{err}");
    drop(tmp);
}

#[test]
fn a_gitignore_with_another_hard_link_or_that_is_no_file_is_left_alone() {
    let (tmp, root) = repo();
    let important = tmp.path().join("important");
    std::fs::write(&important, "keep\n").expect("write important");
    std::fs::hard_link(&important, root.join(".gitignore")).expect("hard link gitignore");
    new_tree(&root, "x");
    assert_eq!(
        std::fs::read_to_string(&important).expect("read important"),
        "keep\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join(".gitignore")).expect("read gitignore"),
        "keep\n"
    );

    let (_tmp, root) = repo();
    std::fs::create_dir(root.join(".gitignore")).expect("mkdir gitignore");
    new_tree(&root, "y");
    assert!(root.join(".gitignore").is_dir());
}

/// A configuration whose includes can change names other filters once git has
/// made the tree, or whilst it removes one.
#[test]
fn a_repository_config_that_can_change_is_refused() {
    let (tmp, root) = repo();
    let include = tmp.path().join("extra.cfg");
    std::fs::write(&include, "").expect("write included file");
    let include = include.to_str().expect("utf8 include path");
    let tree = new_tree(&root, "earlier");
    let refused = |key: &str| {
        let err = create(&root, "refused").expect_err("refuse an include");
        assert!(err.contains(&format!("sets {key},")), "{err}");
        assert!(!root.join(".worktrees/refused").exists());
        let kept = text(&["prune"], &root);
        assert!(
            kept.contains(&format!(
                "earlier: ✗ Refused: the repository's configuration sets {key},"
            )),
            "{kept}"
        );
        assert!(tree.path.join("a.txt").exists());
    };

    run_git(&root, &["config", "include.path", include]);
    new_tree(&root, "plain-include");
    let key = "includeif.onbranch:x.path";
    run_git(&root, &["config", key, include]);
    refused(key);
    run_git(&root, &["config", "--unset", key]);

    run_git(&root, &["config", "extensions.worktreeConfig", "true"]);
    let per_tree = |key: &str, unset: bool| {
        for dir in [&root, &tree.path] {
            let value = if unset {
                ["--unset", key]
            } else {
                [key, include]
            };
            run_git(dir, &[&["config", "--worktree"][..], &value].concat());
        }
    };
    for key in ["include.path", key] {
        per_tree(key, false);
        refused(key);
        per_tree(key, true);
    }
    new_tree(&root, "refused");

    std::fs::write(root.join(".git/config.worktree"), "[broken\n").expect("break config");
    let err = create(&root, "broken").expect_err("a config git cannot read");
    assert!(err.contains("could not be run safely"), "{err}");
}

/// Git lists the git folder as the main worktree for both kinds of repository.
#[test]
fn a_repository_with_its_git_folder_elsewhere_keeps_trees_in_its_own_folder() {
    let (tmp, module) = repo();
    let outer = tmp.path().join("outer");
    let apart = tmp.path().join("apart");
    for dir in [&outer, &apart] {
        std::fs::create_dir(dir).expect("create repository folder");
    }
    run_git(&outer, &["init", "-q", "-b", "main"]);
    let url = module.to_str().expect("utf8 module path");
    let allow = "protocol.file.allow=always";
    run_git(&outer, &["-c", allow, "submodule", "add", "-q", url, "sub"]);
    let git_dir = tmp.path().join("apart-git");
    let git_dir = git_dir.to_str().expect("utf8 git folder");
    run_git(&apart, &["init", "-q", "--separate-git-dir", git_dir]);
    run_git(&apart, &["commit", "-q", "--allow-empty", "-m", "i"]);
    for root in [outer.join("sub"), apart] {
        let tree = new_tree(&root, "here");
        assert_eq!(real(&tree.path), real(&root.join(".worktrees/here")));
        assert_eq!(
            repo_root(&root).unwrap().map(|root| real(&root)),
            Some(real(&root))
        );
    }
}

#[test]
fn a_tree_that_cannot_be_marked_is_reported() {
    let (_tmp, root) = repo();
    assert!(mark(&root, "main").unwrap_err().contains("was not found"));
    let tree = new_tree(&root, "once");
    assert!(
        mark(&tree.path, "main").is_err(),
        "a marker is never replaced"
    );
    assert!(mark_note(None).is_empty());
    assert!(mark_note(Some("disk full".into())).contains("will keep it: disk full"));
}

/// Git stopped part way through deleting a tree leaves files missing, so a removal gets as long
/// as a checkout.
#[test]
fn removing_a_tree_may_take_as_long_as_making_it() {
    let path = Path::new("tree");
    let add = time_limit(WorktreeOp::Add { branch: "b", path });
    assert_eq!(
        time_limit(WorktreeOp::Remove {
            root: path,
            tree: path
        }),
        add
    );
    assert!(add > time_limit(WorktreeOp::List { porcelain: true }));
}

#[path = "worktree_command_prune_tests.rs"]
mod prune_tests;
