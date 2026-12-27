// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

struct PruneFixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    clean: Tree,
    active: (Tree, std::fs::File),
    kept_paths: Vec<PathBuf>,
}

fn setup_prune_fixture() -> PruneFixture {
    let (_tmp, root) = repo();
    assert!(text(&["prune"], &root).contains("Nothing to reclaim:"));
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
    let in_use = marker(&root, "active");
    in_use
        .lock_shared()
        .expect("hold the tree as a process does");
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
        active: (active, in_use),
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
        assert_eq!(text(words, &f.root), USAGE);
    }
    let planned = text(&["prune", "--dry-run"], &f.root);
    assert!(
        planned.contains("would remove clean (clean and merged)"),
        "{planned}"
    );
    assert!(planned.contains("1 action(s) planned.") && f.clean.path.exists());
    assert_eq!(text(&["gc", "-n"], &f.root), planned);

    let done = text(&["clean"], &f.root);
    assert!(
        done.contains("removed clean and branch hermes/clean"),
        "{done}"
    );
    assert!(done.contains("1 action(s) done."), "{done}");
    for (name, reason) in [
        ("active", "in use or cannot lock ownership marker"),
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
    assert!(!done.contains("file:") && !f.clean.path.exists(), "{done}");
    for kept in f.kept_paths.iter().chain(std::iter::once(&f.active.0.path)) {
        assert!(kept.join("a.txt").exists(), "{kept:?}");
    }
    let left = branches(&f.root);
    assert!(!left.contains("hermes/clean"), "{left}");
    for branch in ["feature", "hermes/hand", "hermes/switched", "elsewhere"] {
        assert!(left.lines().any(|line| line == branch), "{branch}: {left}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_swapped_in_after_open_cannot_receive_the_ignore_rule() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join(".gitignore");
    let original = tmp.path().join("original");
    let file = std::fs::File::create_new(&path).expect("create ignore");
    std::fs::rename(&path, &original).expect("move opened file");
    std::os::unix::fs::symlink(&original, &path).expect("link back to the same file");
    let err = append_ignore(&path, file).expect_err("refuse the new link");
    assert!(err.to_string().contains("not a regular file"), "{err}");
    assert_eq!(std::fs::metadata(original).expect("original").len(), 0);
}

#[test]
fn prune_preserves_a_clean_unfinished_merge() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "merging");
    run_git(&root, &["commit", "--allow-empty", "-m", "empty"]);
    run_git(&tree.path, &["merge", "--no-ff", "--no-commit", "main"]);
    assert_eq!(run_git(&tree.path, &["status", "--porcelain"]), "");
    for args in [&["prune", "--dry-run"][..], &["prune"]] {
        let result = text(args, &root);
        assert!(result.contains("Git operation in progress"), "{result}");
        assert_eq!(
            run_git(&tree.path, &["rev-parse", "MERGE_HEAD"]),
            run_git(&root, &["rev-parse", "HEAD"])
        );
    }
}

#[test]
fn prune_preserves_edits_hidden_by_index_flags() {
    let (_tmp, root) = repo();
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let tree = new_tree(&root, flag);
        run_git(&tree.path, &["update-index", flag, "a.txt"]);
        let file = tree.path.join("a.txt");
        std::fs::write(&file, "edited").expect("write hidden edit");
        assert_eq!(run_git(&tree.path, &["status", "--porcelain"]), "");
        let result = text(&["prune"], &root);
        assert!(
            result.contains("cannot verify all tracked files"),
            "{result}"
        );
        assert_eq!(std::fs::read_to_string(file).expect("read edit"), "edited");
    }
}

#[cfg(unix)]
#[test]
fn repository_paths_are_never_trimmed_or_replaced() {
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, root) = repo();
    let sibling = root.with_file_name("proj ");
    std::fs::create_dir(&sibling).expect("create trailing-space repo");
    run_git(&sibling, &["init", "-q"]);
    assert_eq!(
        repo_root(&sibling).expect("repo root"),
        Some(sibling.clone())
    );
    let invalid = root.with_file_name(OsStr::from_bytes(b"proj\xff"));
    std::fs::rename(sibling, &invalid).expect("rename to invalid utf8");
    assert!(repo_root(&invalid).is_err());
}

/// `worktree remove` deletes ignored files without asking, and the
/// repository's config can hide untracked ones from a plain status.
#[test]
fn prune_keeps_a_tree_with_ignored_or_hidden_untracked_files() {
    let (_tmp, root) = repo();
    let ignored = new_tree(&root, "ignored");
    let common = run_git(&root, &["rev-parse", "--git-common-dir"]);
    std::fs::write(root.join(common).join("info/exclude"), "*.secret\n").expect("write exclude");
    std::fs::write(ignored.path.join("valuable.secret"), "key").expect("write secret");
    let hidden = new_tree(&root, "hidden");
    run_git(&root, &["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(hidden.path.join("notes.txt"), "work").expect("write hidden file");

    let done = text(&["prune"], &root);

    assert!(done.contains("Nothing to reclaim:"), "{done}");
    assert!(!done.contains('—'), "{done}");
    assert!(ignored.path.join("valuable.secret").exists());
    assert!(hidden.path.join("notes.txt").exists());
}

#[cfg(unix)]
#[test]
fn prune_never_follows_a_linked_worktrees_folder_or_tree() {
    let (tmp, root) = repo();
    let victim = new_tree(&root, "victim");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).expect("create outside");
    let moved = outside.join("victim");
    let from = victim.path.to_str().expect("utf8 victim path");
    let to = moved.to_str().expect("utf8 moved path");
    run_git(&root, &["worktree", "move", from, to]);
    std::os::unix::fs::symlink(&moved, &victim.path).expect("symlink victim");

    let done = text(&["prune"], &root);
    assert!(done.contains("victim: a link, not a folder"), "{done}");
    assert!(moved.join("a.txt").exists());

    std::fs::remove_file(&victim.path).expect("remove victim symlink");
    std::fs::remove_dir(root.join(".worktrees")).expect("remove .worktrees");
    std::os::unix::fs::symlink(&outside, root.join(".worktrees")).expect("symlink .worktrees");
    let err = worktree(&args(&["prune"]), &root, "").expect_err("refuse symlinked .worktrees");
    assert!(err.contains("is not a folder in the repository"), "{err}");
    assert!(moved.join("a.txt").exists());
    assert!(branches(&root).contains("hermes/victim"));
}

#[test]
fn a_failed_create_forces_nothing_away() {
    let (_tmp, root) = repo();
    let stale = root.join(".worktrees/gone");
    let stale_arg = stale.to_str().expect("utf8 stale path");
    run_git(&root, &["worktree", "add", "-q", "-b", "kept", stale_arg]);
    std::fs::remove_dir_all(&stale).expect("remove stale dir");

    let err = create(&root, "gone").expect_err("refuse stale registered path");

    assert!(!root.join(".gitignore").exists());
    assert!(err.contains("Failed to create worktree"), "{err}");
    let listed = run_git(&root, &["worktree", "list", "--porcelain"]);
    assert!(listed.contains(".worktrees/gone"), "{listed}");
    assert!(err.contains("branch hermes/gone"), "{err}");
    assert_eq!(branches(&root), "hermes/gone\nkept\nmain");
}

#[test]
fn prune_keeps_a_branch_git_calls_unmerged_and_every_tree_without_a_trunk() {
    let (_tmp, root) = repo();
    run_git(&root, &["branch", "dev"]);
    run_git(&root, &["commit", "-q", "--allow-empty", "-m", "on main"]);
    run_git(&root, &["checkout", "-q", "dev"]);
    let tree = new_tree(&root, "x");
    run_git(&tree.path, &["reset", "-q", "--hard", "main"]);
    let done = text(&["prune"], &root);
    assert!(
        done.contains("removed x (branch hermes/x kept: not fully merged)"),
        "{done}"
    );

    let (_tmp, root) = repo();
    run_git(&root, &["branch", "-m", "main", "dev"]);
    new_tree(&root, "y");
    let done = text(&["prune"], &root);
    assert!(done.contains("y: no trunk to compare with"), "{done}");
}

#[test]
fn prune_reports_a_tree_git_does_not_remove() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "kept");
    // Git does not remove a worktree that has submodules.
    std::fs::create_dir(root.join(".git/worktrees/kept/modules")).expect("create modules");
    let report = text(&["prune"], &root);
    assert!(
        report.contains("kept: failed to remove worktree"),
        "{report}"
    );
    assert!(tree.path.join("a.txt").exists());
}

/// A process that starts in a tree waits for the lock, so prune must hold it
/// until git has finished, not only whilst it looks.
#[test]
fn a_claim_keeps_every_other_process_out_until_it_is_dropped() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "claimed");
    let other = marker(&root, "claimed");
    let held = claim(&root, &tree.path).expect("an unused tree");
    assert!(other.try_lock_shared().is_err());
    assert!(claim(&root, &tree.path).is_err());
    drop(held);
    other.try_lock_shared().expect("free again");
    let outside = root.with_file_name("outside");
    std::fs::create_dir(&outside).expect("mkdir outside");
    for tree in [outside, root.join(".worktrees/missing")] {
        let refused = claim(&root, &tree).err();
        assert_eq!(refused.as_deref(), Some("a link, not a folder"));
    }
}

#[test]
fn prune_keeps_files_in_a_submodule_folder_that_is_not_initialised() {
    let (_tmp, root) = repo();
    let head = run_git(&root, &["rev-parse", "HEAD"]);
    let entry = format!("160000,{head},sub");
    run_git(&root, &["update-index", "--add", "--cacheinfo", &entry]);
    run_git(&root, &["commit", "-q", "-m", "submodule"]);
    let tree = new_tree(&root, "sub");
    let file = tree.path.join("sub/notes.txt");
    std::fs::write(&file, "work").expect("write in the submodule folder");
    let report = text(&["prune"], &root);
    assert!(
        report.contains("sub: uncommitted, untracked or ignored files"),
        "{report}"
    );
    assert!(file.exists());
    std::fs::remove_file(&file).expect("empty the submodule folder");
    let report = text(&["prune"], &root);
    assert!(report.contains("removed sub and branch"), "{report}");
}

#[test]
fn only_missing_directories_count_as_empty() {
    let (_tmp, root) = repo();
    assert!(entries(&root.join("missing")).unwrap().is_empty());
    let err = entries(&root.join("a.txt")).unwrap_err();
    assert!(
        err.contains("Cannot list") && err.contains("a.txt"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn prune_reports_unreadable_tree_between_successes() {
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, root) = repo();
    new_tree(&root, "first");
    let bad = new_tree(&root, "middle");
    new_tree(&root, "third");
    let path = bad.path.join(OsStr::from_bytes(b"bad\xff"));
    std::fs::write(&path, "saved").expect("write file");
    run_git(&bad.path, &["add", "-A"]);
    let result = text(&["prune"], &root);
    for want in [
        "removed first",
        "middle: Git output is not UTF-8.",
        "removed third",
        "2 action(s) done.",
    ] {
        assert!(result.contains(want), "{result}");
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), "saved");
}

#[test]
fn git_bash_paths_become_drive_paths_on_windows_only() {
    for (text, want) in [
        ("/c/Users/r", r"C:\Users\r"),
        ("/cygdrive/d/a/b", r"D:\a\b"),
        ("/mnt/e/x", r"E:\x"),
        ("/c", "/c"),
        ("/home/x", "/home/x"),
        ("/cygdrive/home", "/cygdrive/home"),
        ("C:/x/y", "C:/x/y"),
    ] {
        assert_eq!(git_bash_path(text, true), PathBuf::from(want), "{text}");
    }
    assert_eq!(git_bash_path("/c/x", false), PathBuf::from("/c/x"));
}

#[tokio::test]
async fn new_saves_the_conversation_and_a_non_local_terminal_is_refused() {
    use clap::Parser;
    let _lock = test_env_lock::lock_async().await;
    let _env = test_env_lock::EnvGuard::capture(&["TERMINAL_ENV", "TERMINAL_BACKEND"]);
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().display().to_string();
    let flags = ["--ignore-user-config", "--ignore-rules"];
    let cli = Cli::try_parse_from([&["hermes", "-C", &home][..], &flags].concat());
    let mut app = App::new(cli.expect("parse cli")).await.expect("create app");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(tx.into()));

    // Never local below, as the process folder is this program's own checkout.
    let config = std::sync::Arc::make_mut(&mut app.config);
    std::env::remove_var("TERMINAL_ENV");
    std::env::remove_var("TERMINAL_BACKEND");
    assert!(is_local(config));
    std::env::set_var("TERMINAL_ENV", "ssh");
    assert!(!is_local(config));
    std::env::remove_var("TERMINAL_ENV");
    config.terminal.backend = hermes_config::TerminalBackendType::Docker;
    assert!(!is_local(config));

    let saved = app.state_root.join("sessions");
    let saved = saved.join(format!("{}.json", app.session_id));
    let holds = || std::fs::read_to_string(&saved).is_ok_and(|text| text.contains("paper lantern"));
    let dispatch = super::super::super::handle_slash_command;
    dispatch(&mut app, "/worktree", &["new"])
        .await
        .expect("no messages");
    app.messages
        .push(hermes_core::Message::user("paper lantern"));
    dispatch(&mut app, "/worktree", &["list"])
        .await
        .expect("list");
    assert!(!holds());
    dispatch(&mut app, "/worktree", &["NEW", "x"])
        .await
        .expect("new");
    assert!(holds(), "the printed command resumes a saved session");
    let refused = app.ui_messages.iter().filter(|shown| {
        let text = shown.message.content.as_deref().unwrap_or_default();
        text.contains("/worktree requires a local terminal.")
    });
    assert_eq!(refused.count(), 3);
}
