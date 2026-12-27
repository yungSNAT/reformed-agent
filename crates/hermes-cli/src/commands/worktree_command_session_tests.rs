// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::prune_tests::fixture_app;
use super::*;
use crate::commands;

#[test]
fn prune_keeps_files_in_a_submodule_folder_that_is_not_initialised() {
    let (_tmp, root) = repo();
    let link = format!(
        "160000,{},vendor/lib",
        run_git(&root, &["rev-parse", "HEAD"])
    );
    run_git(&root, &["update-index", "--add", "--cacheinfo", &link]);
    run_git(&root, &["commit", "-q", "-m", "submodule"]);
    let used = new_tree(&root, "used");
    new_tree(&root, "empty");
    let notes = used.path.join("vendor/lib/notes.txt");
    std::fs::create_dir_all(notes.parent().unwrap()).expect("create submodule folder");
    std::fs::write(&notes, "only copy").expect("write notes");

    let report = text(&["prune"], &root, None);
    let kept = "used: uncommitted, untracked or ignored files";
    assert!(report.contains(kept), "{report}");
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "only copy");
    assert!(report.contains("removed empty"), "{report}");
}

#[test]
fn prune_keeps_a_tree_that_any_session_works_in() {
    let _lock = test_env_lock::lock();
    let (_tmp, root) = repo();
    let (first, _) = create(&root, "shared").expect("create tree");
    let second = worktree_command_session::lease(&first.path).expect("join the first session");
    assert!(worktree_command_session::lease(&root).is_none());
    drop(first._lease);
    let report = text(&["prune"], &root, None);
    assert!(report.contains("shared: in use"), "{report}");
    let late = worktree_command_prune::remove(&root, &first.path, "shared", &first.branch);
    assert!(late.unwrap_err().contains("in use"));
    assert!(first.path.join("a.txt").exists());
    drop(second);
    let report = text(&["prune"], &root, None);
    assert!(report.contains("removed shared"), "{report}");

    // A process started inside a tree counts as well.
    let started = new_tree(&root, "started");
    let _env = test_env_lock::EnvGuard::capture(&["TERMINAL_CWD"]);
    std::env::set_var("TERMINAL_CWD", &started.path);
    hold_current_worktree();
    let report = text(&["prune"], &root, None);
    assert!(report.contains("started: in use"), "{report}");
}

#[tokio::test]
async fn a_resumed_session_returns_to_its_worktree_or_says_it_did_not() {
    let _lock = test_env_lock::lock_async().await;
    let (tmp, root) = repo();
    let _env = test_env_lock::EnvGuard::capture(&["TERMINAL_CWD"]);
    std::env::set_var("TERMINAL_CWD", &root);
    let mut app = fixture_app(tmp.path()).await;
    app.messages.push(hermes_core::Message::user("hi"));
    commands::handle_slash_command(&mut app, "/worktree", &["new", "back"])
        .await
        .expect("create tree");
    let tree = app.active_worktree.clone().expect("active tree").path;
    let id = app.session_id.clone();
    let saved = app.state_root.join("sessions").join(format!("{id}.json"));

    app.resume_session_id("other".into());
    assert!(app.active_worktree.is_none());
    commands::load_session_from_path(&mut app, &id, &saved, true).expect("resume");
    let active = app.active_worktree.as_ref().expect("restored tree");
    assert_eq!(
        (&active.path, active.branch.as_str()),
        (&tree, "hermes/back")
    );
    let report = text(&["prune"], &root, None);
    assert!(report.contains("back: in use"), "{report}");

    app.resume_session_id("other".into());
    run_git(&root, &["worktree", "remove", tree.to_str().unwrap()]);
    commands::load_session_from_path(&mut app, &id, &saved, true).expect("resume");
    assert!(app.active_worktree.is_none());
    let shown = app
        .ui_messages
        .iter()
        .rev()
        .find_map(|m| m.message.content.as_deref())
        .expect("report");
    let now = format!("back in the original checkout {}", root.display());
    assert!(shown.contains(&now), "{shown}");
    let info = serde_json::to_value(app.session_info()).expect("session info");
    assert!(info.get("worktree").is_none(), "{info}");
}

#[tokio::test]
async fn background_jobs_run_in_the_sessions_worktree() {
    let _lock = test_env_lock::lock_async().await;
    let (tmp, root) = repo();
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME"]);
    let home = tmp.path().join("home");
    std::env::set_var("HERMES_HOME", &home);
    let mut app = fixture_app(tmp.path()).await;
    let tree = new_tree(&root, "job");
    app.enter_worktree(tree.clone()).expect("enter tree");
    commands::handle_slash_command(&mut app, "/background", &["fixture task"])
        .await
        .expect("queue job");
    let status = std::fs::read_dir(home.join("background_jobs"))
        .expect("jobs folder")
        .map(|entry| entry.expect("job file").path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .expect("job status");
    let status = std::fs::read_to_string(status).expect("read status");
    let status: serde_json::Value = serde_json::from_str(&status).expect("status JSON");
    let cwd = commands::background_job_cwd(status.as_object().unwrap()).expect("job folder");
    assert_eq!(cwd, Some(tree.path.as_path()));

    std::env::set_var("HERMES_HOME", "relative-home");
    let child = commands::background_child_command(Path::new("reformed"), None, cwd);
    let child = child.as_std();
    let env = |key: &str| {
        let found = child.get_envs().find(|(name, _)| *name == key);
        PathBuf::from(found.and_then(|(_, value)| value).expect(key))
    };
    assert_eq!(child.get_current_dir(), Some(tree.path.as_path()));
    assert_eq!(env("TERMINAL_CWD"), tree.path);
    assert!(env("HERMES_HOME").is_absolute());

    // A job never falls back to another folder.
    let job = |cwd: serde_json::Value| serde_json::Map::from_iter([("cwd".to_string(), cwd)]);
    let gone = root.join(".worktrees").join("gone");
    for broken in [gone.to_str().unwrap().into(), "relative".into(), 1.into()] {
        assert!(commands::background_job_cwd(&job(broken)).is_err());
    }
    let old = serde_json::Map::new();
    assert_eq!(commands::background_job_cwd(&old), Ok(None));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let odd = PathBuf::from(OsStr::from_bytes(b"/tree-\xff"));
        let refused = hermes_core::traits::with_tool_worktree(odd, || {
            commands::queue_background_job("fixture task").map(|job| job.id)
        });
        let refused = refused.expect_err("a path that is not UTF-8").to_string();
        assert!(
            refused.contains("Leave the worktree with /new"),
            "{refused}"
        );
    }
}
