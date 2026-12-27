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

fn text(words: &[&str], cwd: &Path, active: Option<&Active>) -> String {
    match worktree(&args(words), cwd, active).expect("worktree text outcome") {
        Outcome::Text(text) => text,
        other => panic!("expected text, got {other:?}"),
    }
}

fn new_tree(root: &Path, name: &str) -> Active {
    match worktree(&args(&["new", name]), root, None).expect("worktree enter outcome") {
        Outcome::Enter(mut tree, created) => {
            assert!(created.contains("✓ Worktree created:"), "{created}");
            // These fixtures model completed sessions.
            drop(tree._lease.take().expect("locked ownership marker"));
            tree
        }
        other => panic!("expected a new tree, got {other:?}"),
    }
}

#[test]
fn outside_a_repository_each_subcommand_says_so() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert!(text(&[], tmp.path(), None).contains("(not inside a git repository)"));
    assert!(text(&["new"], tmp.path(), None).contains("requires being inside a git repository"));
    for sub in ["list", "prune"] {
        assert_eq!(text(&[sub], tmp.path(), None), NOT_IN_REPO);
    }
}

#[test]
fn a_repository_whose_config_names_a_user_gets_no_git() {
    let (_tmp, root) = repo();
    run_git(&root, &["config", "core.excludesFile", "~r2058-croft/x"]);
    let err = worktree(&args(&["list"]), &root, None).expect_err("refuse user config");
    assert!(err.contains("could not be run safely"), "{err}");
}

#[test]
fn status_shows_the_active_tree_and_unknown_subcommands_show_usage() {
    let (_tmp, root) = repo();
    let none = text(&["status"], &root, None);
    assert!(none.contains("No active worktree") && none.contains("/worktree new [name]:"));
    assert!(!none.contains('—'), "{none}");
    let tree = Active {
        path: root.join("t"),
        branch: "hermes/t".into(),
        _lease: None,
    };
    let shown = text(&["SHOW"], &root, Some(&tree));
    assert!(shown.contains("Active worktree:") && shown.contains("Branch: hermes/t"));
    let unknown = text(&["frob"], &root, None);
    assert!(unknown.contains("Unknown /worktree subcommand: frob") && unknown.contains(USAGE));
}

#[test]
fn list_shows_the_repository() {
    let (_tmp, root) = repo();
    let out = text(&["ls"], &root, None);
    assert!(out.starts_with("  ") && out.contains("[main]"), "{out}");
}

#[test]
fn new_creates_a_named_tree_on_a_hermes_branch_and_ignores_the_folder() {
    let (_tmp, root) = repo();
    std::fs::write(root.join(".gitignore"), "target").expect("write gitignore");
    let tree = new_tree(&root, "fix login");
    assert_eq!(tree.path, root.join(".worktrees").join("fix-login"));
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
    assert_eq!(second.path, root.join(".worktrees").join("second"));
    assert!(!tree.path.join(".worktrees").exists());
    assert!(!tree.path.join(".gitignore").exists());
    let ignore = std::fs::read_to_string(root.join(".gitignore")).expect("read gitignore");
    assert_eq!(ignore.matches(".worktrees/").count(), 1);
    let listed = text(&["list"], &tree.path, Some(&tree));
    assert!(
        listed.contains("fix-login") && listed.contains("second"),
        "{listed}"
    );
    let pruned = text(&["prune", "--dry-run"], &tree.path, Some(&tree));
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
    assert_eq!(tree.path, root.join(".worktrees").join("outside"));
    assert!(!root.parent().expect("parent").join("outside").exists());
}

#[test]
fn a_taken_name_or_branch_or_bad_ref_is_refused_and_leaves_nothing() {
    let (_tmp, root) = repo();
    new_tree(&root, "dup");
    let err = worktree(&args(&["new", "dup"]), &root, None).expect_err("duplicate worktree");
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

#[test]
fn an_inactive_malformed_config_is_not_copied_into_a_worktree() {
    let (_tmp, root) = repo();
    std::fs::write(root.join(".git/config.worktree"), "[broken\n").expect("write bad config");
    let err = create(&root, "refused").expect_err("cannot copy malformed config");
    assert!(
        err.contains("Cannot read the repository's worktree config"),
        "{err}"
    );
    assert!(!root.join(".worktrees/refused").exists());
}

#[test]
fn worktree_config_checks_relative_non_utf8_and_corrupt_files() {
    let (tmp, root) = repo();
    run_git(&root, &["config", "extensions.worktreeConfig", "true"]);
    let absolute = tmp.path().join("abs.cfg");
    std::fs::write(&absolute, "").expect("write abs.cfg");
    let cfg = root.join(".git/config.worktree");
    std::fs::write(&cfg, "").expect("write empty config.worktree");
    copied_config_is_safe(&root).expect("empty config.worktree is safe");
    let abs = absolute.to_str().expect("utf8 absolute path");
    run_git(&root, &["config", "--worktree", "include.path", abs]);
    new_tree(&root, "fine");
    run_git(
        &root,
        &[
            "config",
            "--worktree",
            "--add",
            "includeIf.onbranch:x.path",
            "rel.cfg",
        ],
    );
    let err = create(&root, "refused").expect_err("refuse relative include");
    assert!(err.contains("relative path"), "{err}");
    assert!(!root.join(".worktrees/refused").exists());

    std::fs::write(&cfg, "[broken\n").expect("write corrupt config.worktree");
    let err = copied_config_is_safe(&root).expect_err("corrupt config fails closed");
    assert!(
        err.contains("configuration could not be read") || err.contains("Cannot read"),
        "{err}"
    );

    assert!(has_relative_include(
        b"includeif.onbranch:\xff.path\nrel.cfg\0"
    ));
    assert!(has_relative_include(b"include.path\n\xff\0"));
    assert!(has_relative_include(b"include.path\0"));
    assert!(!has_relative_include(b"nodot\nval\0"));
    assert!(!has_relative_include(
        format!("include.path\n{abs}\0other.key\nval\0").as_bytes()
    ));
    assert!(mark_note(None).is_empty());
    assert!(mark_note(Some("disk full")).contains("Could not mark"));
}

struct PruneFixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    clean: Active,
    active: Active,
    kept_paths: Vec<PathBuf>,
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

fn setup_prune_fixture() -> PruneFixture {
    let (_tmp, root) = repo();
    assert!(text(&["prune"], &root, None).contains("Nothing to reclaim:"));
    let clean = new_tree(&root, "clean");
    let dirty = new_tree(&root, "dirty");
    std::fs::write(dirty.path.join("new.txt"), "work").expect("write dirty");
    let edited = new_tree(&root, "edited");
    std::fs::write(edited.path.join("a.txt"), "changed").expect("write edited");
    let ahead = new_tree(&root, "ahead");
    run_git(
        &ahead.path,
        &["commit", "-q", "--allow-empty", "-m", "work"],
    );
    let active = new_tree(&root, "active");
    let locked = new_tree(&root, "locked");
    let locked_arg = locked.path.to_str().expect("utf8 locked path");
    run_git(&root, &["worktree", "lock", locked_arg]);
    let switched = new_tree(&root, "switched");
    run_git(&switched.path, &["checkout", "-q", "-b", "elsewhere"]);
    let mut kept_paths = vec![
        dirty.path,
        edited.path,
        ahead.path,
        locked.path,
        switched.path,
    ];
    kept_paths.extend(add_hand_worktrees(&root));
    PruneFixture {
        _tmp,
        root,
        clean,
        active,
        kept_paths,
    }
}

#[test]
fn prune_removes_only_clean_merged_trees_it_made_and_their_branches() {
    let f = setup_prune_fixture();
    for words in [
        &["prune", "--dryrun"][..],
        &["clean", "one"],
        &["gc", "-n", "extra"],
    ] {
        assert_eq!(text(words, &f.root, Some(&f.active)), USAGE);
    }
    let planned = text(&["prune", "--dry-run"], &f.root, Some(&f.active));
    assert!(
        planned.contains("would remove clean (clean and merged)"),
        "{planned}"
    );
    assert!(planned.contains("1 action(s) planned.") && f.clean.path.exists());
    assert_eq!(text(&["gc", "-n"], &f.root, Some(&f.active)), planned);

    let done = text(&["clean"], &f.root, Some(&f.active));
    assert!(
        done.contains("removed clean and branch hermes/clean"),
        "{done}"
    );
    assert!(done.contains("1 action(s) done."), "{done}");
    for (name, reason) in [
        ("dirty", "uncommitted, untracked or ignored files"),
        ("edited", "uncommitted, untracked or ignored files"),
        ("ahead", "commits not on main"),
        ("locked", "locked"),
        ("switched", "not on the branch /worktree new made"),
        ("other", "not made by /worktree new"),
        ("hand", "not made by /worktree new"),
        ("stray", "not a registered worktree"),
    ] {
        assert!(
            done.contains(&format!("    {name}: {reason}\n"))
                || done.ends_with(&format!("    {name}: {reason}")),
            "{name}: {done}"
        );
    }
    assert!(!done.contains("active") && !f.clean.path.exists(), "{done}");
    for kept in f.kept_paths.iter().chain(std::iter::once(&f.active.path)) {
        assert!(kept.join("a.txt").exists(), "{kept:?}");
    }
    let left = branches(&f.root);
    assert!(!left.contains("hermes/clean"), "{left}");
    for branch in ["feature", "hermes/hand", "hermes/switched", "elsewhere"] {
        assert!(left.lines().any(|line| line == branch), "{branch}: {left}");
    }
}

/// Git stopped part way through deleting a tree leaves files missing, so a removal gets as long
/// as a checkout.
#[test]
fn removing_a_tree_may_take_as_long_as_making_it() {
    let path = Path::new("tree");
    let add = time_limit(WorktreeOp::Add { branch: "b", path });
    assert_eq!(time_limit(WorktreeOp::Remove(path)), add);
    assert!(add > time_limit(WorktreeOp::List { porcelain: true }));
}

#[path = "worktree_command_prune_tests.rs"]
mod prune_tests;

#[path = "worktree_command_session_tests.rs"]
mod session_tests;
