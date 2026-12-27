// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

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
        let result = text(args, &root, None);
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
        let result = text(&["prune"], &root, None);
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

    let done = text(&["prune"], &root, None);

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

    let done = text(&["prune"], &root, None);
    assert!(done.contains("victim: a link, not a folder"), "{done}");
    assert!(moved.join("a.txt").exists());

    std::fs::remove_file(&victim.path).expect("remove victim symlink");
    std::fs::remove_dir(root.join(".worktrees")).expect("remove .worktrees");
    std::os::unix::fs::symlink(&outside, root.join(".worktrees")).expect("symlink .worktrees");
    let err = worktree(&args(&["prune"]), &root, None).expect_err("refuse symlinked .worktrees");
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
    let done = text(&["prune"], &root, None);
    assert!(
        done.contains("removed x (branch hermes/x kept: not fully merged)"),
        "{done}"
    );

    let (_tmp, root) = repo();
    run_git(&root, &["branch", "-m", "main", "dev"]);
    new_tree(&root, "y");
    let done = text(&["prune"], &root, None);
    assert!(done.contains("y: no trunk to compare with"), "{done}");
}

#[test]
fn prune_helpers_refuse_missing_admin_uncontained_and_dirty_removals() {
    let (tmp, root) = repo();
    let missing_admin = worktree_command_prune::not_made_here(&[], &root, Some("main"));
    assert_eq!(missing_admin, Some("not made by /worktree new"));

    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).expect("mkdir outside");
    assert!(!contained(&root, &outside), "no worktree directory yet");
    let dirty = new_tree(&root, "dirty");
    let uncontained = worktree_command_prune::remove(&root, &outside, "outside", "main");
    assert_eq!(
        uncontained.expect_err("uncontained kept"),
        "no longer a folder in .worktrees"
    );

    std::fs::write(dirty.path.join("keep.txt"), "data").expect("write dirty file");
    let failed = worktree_command_prune::remove(&root, &dirty.path, "dirty", &dirty.branch);
    assert!(failed
        .expect_err("dirty kept")
        .contains("uncommitted, untracked or ignored files"));
    assert!(dirty.path.join("keep.txt").exists());

    let locked = new_tree(&root, "busy");
    run_git(&root, &["worktree", "lock", locked.path.to_str().unwrap()]);
    let failed = worktree_command_prune::remove(&root, &locked.path, "busy", &locked.branch);
    assert_eq!(failed.unwrap_err(), "failed to remove worktree");
    assert!(locked.path.join("a.txt").exists());
}

#[test]
fn prune_rechecks_ignored_files_immediately_before_removal() {
    let (_tmp, root) = repo();
    let tree = new_tree(&root, "late");
    let planned = text(&["prune", "-n"], &root, None);
    assert!(planned.contains("would remove late"), "{planned}");
    std::fs::write(root.join(".git/info/exclude"), "*.local\n").expect("ignore");
    let file = tree.path.join("keep.local");
    std::fs::write(&file, "notes").expect("late file");
    let result = worktree_command_prune::remove(&root, &tree.path, "late", &tree.branch)
        .expect_err("preserve ignored file");
    assert!(
        result.contains("uncommitted, untracked or ignored files"),
        "{result}"
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "notes");
    assert!(branches(&root).contains("hermes/late"));
}

#[test]
fn a_session_clone_keeps_the_tree_in_use_until_it_too_closes() {
    let (_tmp, root) = repo();
    let (active, _) = create(&root, "live").unwrap();
    let peer = active.clone();
    drop(active);
    let report = text(&["prune"], &root, None);
    assert!(report.contains("live: in use"), "{report}");
    assert!(peer.path.join("a.txt").exists());
    drop(peer);
    let report = text(&["prune"], &root, None);
    assert!(
        report.contains("removed live and branch hermes/live"),
        "{report}"
    );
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
    // Git may prune a stale admin directory unless its worktree is locked.
    let tree = new_tree(&root, "gone");
    run_git(&root, &["worktree", "lock", tree.path.to_str().unwrap()]);
    let admin = root.join(".git/worktrees/gone");
    std::fs::write(admin.join("gitdir"), "missing/.git\n").unwrap();
    assert!(admin_dirs(&root).unwrap().is_empty());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", admin.join("missing")).unwrap();
        let error = admin_dirs(&root).unwrap_err();
        assert!(error.contains("Cannot resolve"), "{error}");
    }
}

#[test]
fn prune_reports_unreadable_admin_records() {
    let (_tmp, root) = repo();
    new_tree(&root, "bad");
    let gitdir = root.join(".git/worktrees/bad/gitdir");
    std::fs::write(&gitdir, [0xff]).expect("invalid record");
    let err = admin_dirs(&root).expect_err("invalid admin");
    assert!(err.contains("gitdir"), "{err}");
    std::fs::remove_file(gitdir).unwrap();
    let err = worktree(&args(&["prune"]), &root, None).expect_err("missing admin");
    assert!(err.contains("gitdir"), "{err}");
    assert!(root.join(".worktrees/bad/a.txt").exists());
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
    let result = text(&["prune"], &root, None);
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

pub(super) async fn fixture_app(tmp: &Path) -> App {
    use clap::Parser;
    let cfg = tmp.join("config");
    tokio::fs::create_dir_all(&cfg)
        .await
        .expect("create config dir");
    let cli = crate::cli::Cli::try_parse_from([
        "hermes",
        "-C",
        &cfg.display().to_string(),
        "--ignore-user-config",
        "--ignore-rules",
    ])
    .expect("parse cli");
    let mut app = App::new(cli).await.expect("create app");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(tx.into()));
    app
}

#[tokio::test]
async fn non_local_terminal_and_failed_enter_preserve_selection() {
    let _lock = test_env_lock::lock_async().await;
    let (tmp, root) = repo();
    let mut app = fixture_app(tmp.path()).await;
    std::sync::Arc::make_mut(&mut app.config).terminal.backend =
        hermes_config::TerminalBackendType::Docker;
    handle_worktree_command(&mut app, &[])
        .await
        .expect("non-local worktree");
    assert!(app.ui_messages.iter().any(|m| m
        .message
        .content
        .as_deref()
        .is_some_and(|t| t.contains("/worktree requires a local terminal."))));
    std::sync::Arc::make_mut(&mut app.config).terminal.backend =
        hermes_config::TerminalBackendType::Local;

    let tree = Active {
        path: root,
        branch: "hermes/here".into(),
        _lease: None,
    };
    let missing = Active {
        path: tmp.path().join("gone"),
        branch: "hermes/gone".into(),
        _lease: None,
    };
    let out = enter(&mut app, missing, "made".into());
    assert!(
        out.starts_with("made\n  ⚠ Created worktree but could not enter it:"),
        "{out}"
    );
    assert!(app.active_worktree.is_none());
    let out = enter(&mut app, tree.clone(), "made".into());
    assert!(out.contains("✅ Worktree ready:") && out.contains("Terminal and file tools"));
    let agent = app.agent.clone();
    app.force_model_rebuild_failure_for_test(&app.current_model.clone());
    assert!(app
        .enter_worktree(Active {
            path: tmp.path().into(),
            branch: "other".into(),
            _lease: None,
        })
        .is_err());
    let current = app.active_worktree.as_ref().expect("restored selection");
    assert_eq!(current.path, tree.path);
    assert_eq!(current.branch, tree.branch);
    assert!(std::sync::Arc::ptr_eq(&app.agent, &agent), "same tools");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_creates_enters_and_scopes_tools_in_the_session_folder() {
    let _lock = test_env_lock::lock_async().await;
    let before = std::env::current_dir().expect("current dir");
    let (tmp, root) = repo();
    let _env = test_env_lock::EnvGuard::capture(&["TERMINAL_CWD"]);
    std::env::set_var("TERMINAL_CWD", tmp.path());
    let mut app = fixture_app(tmp.path()).await;
    let other = app.clone();
    app.enter_worktree(Active {
        path: root.clone(),
        branch: "main".into(),
        _lease: None,
    })
    .expect("enter root");

    super::super::super::handle_slash_command(&mut app, "/worktree", &["new", "e2e"])
        .await
        .expect("worktree new");
    super::super::super::handle_slash_command(&mut app, "/worktree", &[])
        .await
        .expect("worktree status");
    let wt = root.join(".worktrees").join("e2e");
    assert_eq!(std::env::current_dir().expect("current dir"), before);
    assert_eq!(
        std::env::var_os("TERMINAL_CWD").as_deref(),
        Some(tmp.path().as_os_str())
    );
    assert!(other.active_worktree.is_none());
    assert_eq!(app.agent.config.workspace_dir.as_ref(), Some(&wt));
    assert_eq!(
        super::super::super::diff_command::session_cwd(&app).expect("session cwd"),
        wt
    );
    assert_eq!(app.active_worktree.as_ref().expect("active").path, wt);
    assert_eq!(
        app.active_worktree.as_ref().map(|t| t.branch.as_str()),
        Some("hermes/e2e")
    );
    assert!(super::super::super::SLASH_COMMANDS
        .iter()
        .any(|(name, _)| *name == "/worktree"));
    // A second session must not reclaim this clean tree, even in a dry run.
    for args in [&["prune", "-n"][..], &["prune"]] {
        let report = text(args, &root, None);
        assert!(report.contains("e2e: in use"), "{report}");
        assert!(wt.join("a.txt").exists());
    }
    assert_worktree_tools(&app, &wt, &root);
    app.new_session();
    let report = text(&["prune"], &root, None);
    assert!(
        report.contains("e2e: uncommitted, untracked or ignored files"),
        "{report}"
    );
    assert!(app.active_worktree.is_none());
    assert!(app.agent.config.workspace_dir.is_none());
    app.check_tool_snapshot_sync(true)
        .expect("new session tools");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_init_and_resume_respect_the_active_worktree() {
    let _lock = test_env_lock::lock_async().await;
    let (tmp, root) = repo();
    let mut app = fixture_app(tmp.path()).await;
    let wt = new_tree(&root, "e2e");
    app.enter_worktree(wt.clone()).expect("enter worktree");
    std::fs::write(wt.path.join("a.txt"), "only-in-linked-tree\n").expect("write a.txt");
    super::super::super::handle_slash_command(&mut app, "/diff", &["a.txt"])
        .await
        .expect("diff");
    assert!(app.ui_messages.iter().any(|m| m
        .message
        .content
        .as_deref()
        .is_some_and(|text| text.contains("only-in-linked-tree"))));
    tokio::fs::write(wt.path.join("AGENTS.md"), "linked project instructions")
        .await
        .expect("write AGENTS.md");
    super::super::super::handle_slash_command(&mut app, "/init", &[])
        .await
        .expect("init");
    assert!(app
        .take_pending_agent_seed()
        .expect("pending seed")
        .contains("linked project instructions"));
    let same_id = app.session_id.clone();
    app.resume_session_id(same_id);
    let current = app.active_worktree.as_ref().expect("same selection");
    assert_eq!(current.path, wt.path);
    assert_eq!(current.branch, wt.branch);
    let mut failed = app.clone();
    failed.force_model_rebuild_failure_for_test(&failed.current_model.clone());
    failed.resume_session_id("failed".into());
    assert!(failed.check_tool_snapshot_sync(true).is_err());
    app.active_worktree = None;
    let err = app
        .check_tool_snapshot_sync(false)
        .expect_err("stale workspace");
    assert!(err.to_string().contains("agent workspace is out of sync"));
    app.active_worktree = Some(wt);
    app.resume_session_id("fresh".into());
    assert!(app.active_worktree.is_none());
    assert!(app.agent.config.workspace_dir.is_none());
}

fn assert_worktree_tools(app: &App, wt: &Path, root: &Path) {
    use serde_json::json;
    let call = |name: &str, params| {
        let entry = app.agent.tool_registry.get(name).expect(name);
        (entry.handler)(params).expect("tool call")
    };
    std::fs::write(wt.join("a.txt"), "only-in-linked-tree\n").expect("write a.txt");
    let read = call("read_file", json!({"path": "a.txt"}));
    assert!(read.contains("only-in-linked-tree"), "{read}");
    let denied = call("read_file", json!({"path": ".env"}));
    assert!(denied.to_lowercase().contains("denied"), "{denied}");
    let search = call("search_files", json!({"pattern": "only-in-linked-tree"}));
    assert!(search.contains("a.txt"), "{search}");
    let files = call(
        "search_files",
        json!({"pattern": "a.txt", "target": "files"}),
    );
    assert!(files.contains("a.txt"), "{files}");
    let shell = call("terminal", json!({"command": "git branch --show-current"}));
    assert!(shell.contains("hermes/e2e"), "{shell}");
    app.interrupt_controller.interrupt(None);
    let stopped = call("terminal", json!({"command": "git branch --show-current"}));
    app.interrupt_controller.clear_interrupt();
    assert!(stopped.contains("stopped by the user"), "{stopped}");
    let wrote = call(
        "write_file",
        json!({"path":"worktree-only.txt","content":"new"}),
    );
    assert!(wt.join("worktree-only.txt").exists(), "{wrote}");
    assert!(!root.join("worktree-only.txt").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("a.txt")).expect("read root a.txt"),
        "hello\n"
    );
    assert!(hermes_core::traits::tool_worktree().is_none());
}
