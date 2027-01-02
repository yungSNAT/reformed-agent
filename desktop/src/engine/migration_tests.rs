// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::ipc::tests::build_mock_webview;
use crate::ipc::tests::invoke_raw;

/// Answers `migrate --into-existing --from <from> --to <to> [--apply]`. In the mode `garbled` the
/// answer is not a list, in `busy` the source changes whilst it is listed, and `failed` stops early.
#[cfg(windows)]
const SCRIPT: &str = "\
@echo off\r\n\
if \"%MODE%\"==\"garbled\" (echo unexpected & exit /b 0)\r\n\
if \"%MODE%\"==\"busy\" echo changed>>\"%~4\\SOUL.md\"\r\n\
echo Hermes home: %~4\r\n\
echo Reformed home: %~6 (existing)\r\n\
if exist \"%~4\\SOUL.md\" (echo SOUL.md: to copy) else echo SOUL.md: not in the Hermes home\r\n\
if \"%~7\"==\"--apply\" (copy /y \"%~4\\SOUL.md\" \"%~6\\SOUL.md\" >nul & exit /b 0)\r\n\
if \"%MODE%\"==\"failed\" exit /b 1\r\n\
echo Dry run: nothing was written. Run again with --apply to migrate.\r\n";
#[cfg(not(windows))]
const SCRIPT: &str = "\
if [ \"$MODE\" = garbled ]; then echo unexpected; exit 0; fi
if [ \"$MODE\" = busy ]; then echo changed >>\"$4/SOUL.md\"; fi
printf 'Hermes home: %s\\nReformed home: %s (existing)\\n' \"$4\" \"$6\"
if [ -f \"$4/SOUL.md\" ]; then echo 'SOUL.md: to copy'; else echo 'SOUL.md: not in the Hermes home'; fi
if [ \"$7\" = --apply ]; then cp \"$4/SOUL.md\" \"$6/SOUL.md\"; exit 0; fi
if [ \"$MODE\" = failed ]; then exit 1; fi
echo 'Dry run: nothing was written. Run again with --apply to migrate.'
";

/// A stand-in engine for the profile `to`, which needs no built engine beside the tests.
fn engine(to: &Path, mode: &str) -> Config {
    let (shell, options, name): (_, &[&str], _) = if cfg!(windows) {
        ("cmd.exe", &["/D", "/C"], "migrate.cmd")
    } else {
        ("/bin/sh", &[], "migrate.sh")
    };
    let script = to.join(name);
    fs::write(&script, SCRIPT).expect("stand-in engine");
    let mut config = Config::new(shell.into(), to.to_owned());
    config.prefix_args = options.iter().map(Into::into).collect();
    config.prefix_args.push(script.into());
    config.extra_env.push(("MODE".into(), mode.into()));
    config
}

#[test]
fn the_window_lists_the_files_then_copies_them_once() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    fs::write(from.path().join("SOUL.md"), "fixture").expect("source text");
    let copy = to.path().join("SOUL.md");
    let state = AppState::with_home(false, false, None, Some(to.path().to_path_buf()));
    let window = build_mock_webview(state);
    let app = window.app_handle();
    tauri::async_runtime::block_on(async {
        let args = Preview {
            from: Some(from.path().to_string_lossy().into_owned()),
        };
        let listed = plan_with_discovery(app.clone(), args, |home| Ok(engine(home, "ready")))
            .await
            .expect("list");
        assert_eq!(listed["lines"], json!(["SOUL.md: to copy"]));
        assert_eq!(listed["failed"], false);
        assert!(!copy.exists());
        let plan_id = listed["plan_id"].as_str().expect("plan");
        let apply = || {
            let plan_id = plan_id.to_owned();
            super::apply(app.clone(), Apply { plan_id })
        };
        let copied = apply().await.expect("copy");
        assert_eq!(
            copied,
            json!({"lines":["SOUL.md: to copy"], "failed":false})
        );
        assert_eq!(fs::read_to_string(&copy).expect("copied"), "fixture");
        assert!(apply().await.is_err());
    });
    // The page reaches both commands by name.
    let refused = |command, args| invoke_raw(&window, command, args).expect_err("refused");
    let missing = refused("plan_migration", json!({"from":"no such folder"}));
    assert_eq!(missing, MISSING);
    let used = refused("apply_migration", json!({"planId":"used"}));
    assert_eq!(
        used,
        "Choose ‘See what would be copied’ again before copying."
    );
}

#[test]
fn an_odd_answer_a_changing_source_or_the_same_folder_leaves_no_plan() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    fs::write(from.path().join("SOUL.md"), "fixture").expect("source text");
    let migration = Migration::default();
    let refused = |from: &Path, mode: &str| {
        migration
            .preview(engine(to.path(), mode), from.to_owned(), "one".to_owned())
            .expect_err(mode)
    };
    assert_eq!(refused(from.path(), "garbled"), FAILED);
    assert!(refused(from.path(), "busy").starts_with("The files changed."));
    let inside = to.path().join("inside");
    fs::create_dir(&inside).expect("a folder in the destination");
    let around = to.path().parent().expect("the folder around it");
    for overlap in [to.path(), &inside, around] {
        assert!(refused(overlap, "ready").starts_with("Choose separate folders"));
    }
    assert!(migration.apply("one").is_err());
}

#[test]
fn an_empty_source_is_listed_but_offers_no_copy() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    let migration = Migration::default();
    let listed = migration
        .preview(
            engine(to.path(), "ready"),
            from.path().to_owned(),
            "one".to_owned(),
        )
        .expect("list");
    assert_eq!(listed["lines"], json!(["SOUL.md: not in the Hermes home"]));
    assert_eq!(listed["failed"], false);
    assert_eq!(listed["plan_id"], Value::Null);
    assert!(migration.apply("one").is_err());
}

#[test]
fn a_list_that_stops_early_is_shown_whole_but_offers_no_copy() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    fs::write(from.path().join("SOUL.md"), "fixture").expect("source text");
    let listed = Migration::default()
        .preview(
            engine(to.path(), "failed"),
            from.path().to_owned(),
            "one".to_owned(),
        )
        .expect("list");
    assert_eq!(listed["lines"], json!(["SOUL.md: to copy"]));
    assert_eq!(listed["failed"], true);
    assert_eq!(listed["plan_id"], Value::Null);
}

#[test]
fn only_an_absolute_folder_that_exists_is_a_source() {
    let home = tempfile::tempdir().expect("source");
    let path = home.path().to_string_lossy();
    assert_eq!(source(Some(&path)).expect("folder"), home.path());
    for bad in ["relative".to_owned(), format!("{path}/missing")] {
        assert_eq!(source(Some(&bad)).expect_err("no folder"), MISSING);
    }
    // This computer may or may not have a Hermes home.
    assert!(source(None).map_or_else(|err| err == MISSING, |found| found.is_dir()));
}

#[test]
fn folders_nested_too_deeply_and_names_that_cannot_be_read_are_refused() {
    let mut digest = Sha256::new();
    let folder = tempfile::tempdir().expect("folder");
    let mut nested = |path: &Path, depth| stamp(path, &mut digest, depth, true);
    // Only a missing file counts as one. This name can never be looked up.
    assert!(nested(Path::new("a\0b"), 0).is_err());
    assert!(nested(folder.path(), 128).expect("an empty folder at the limit"));
    assert!(nested(folder.path(), 129).is_err());
    fs::write(folder.path().join("file"), "one").expect("fixture");
    assert!(nested(folder.path(), 128).is_err());
}

#[cfg(unix)]
#[test]
fn a_link_is_noted_but_not_followed() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    let outside = to.path().join("outside");
    fs::write(&outside, "one").expect("linked file");
    let skills = from.path().join("skills");
    fs::create_dir(&skills).expect("fixture");
    std::os::unix::fs::symlink(&outside, skills.join("link")).expect("link");
    let before = snapshot(from.path(), to.path()).expect("snapshot");
    fs::write(&outside, "a longer text").expect("edit");
    assert_eq!(before, snapshot(from.path(), to.path()).expect("snapshot"));
}

#[test]
fn empty_plans_have_no_apply_button() {
    assert!(has_work("SOUL.md: to copy"));
    assert!(has_work("config.yaml: to copy with named mcp_servers"));
    assert!(has_work("skills/: to copy, 2 files"));
    assert!(has_work(
        "cron/jobs.json: 1 jobs to write paused, 0 skipped"
    ));
    assert!(!has_work(
        "cron/jobs.json: 0 jobs to write paused, 2 skipped"
    ));
    assert!(!has_work(
        "state.db: skipped, the Reformed home already has sessions, left unchanged"
    ));
    assert!(!has_work("  job to copy: skipped, invalid name"));
}

#[test]
fn same_size_edits_nested_files_and_an_arriving_store_invalidate_the_plan() {
    let root = tempfile::tempdir().expect("profile");
    let from = root.path().join("from");
    let to = root.path().join("to");
    fs::create_dir(&to).expect("destination");
    assert_eq!(snapshot(&from, &to).expect_err("missing source"), MISSING);
    let skills = from.join("skills");
    fs::create_dir_all(&skills).expect("fixture");
    let path = skills.join("example");
    fs::write(&path, "one").expect("fixture");
    let before = snapshot(&from, &to).expect("first snapshot");
    fs::write(&path, "two").expect("edit");
    let edited = snapshot(&from, &to).expect("edited");
    assert_ne!(before, edited);
    fs::write(to.join("sessions.db"), "first chat").expect("new store");
    assert_ne!(edited, snapshot(&from, &to).expect("new snapshot"));
}

#[test]
fn skipped_files_need_only_metadata_but_removing_the_store_restores_content_checks() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    let db = to.path().join("sessions.db");
    fs::write(&db, "existing").expect("existing store");
    let state = from.path().join("state.db");
    let auth = from.path().join("auth.json");
    let write = |path: &Path, text: &str| {
        fs::write(path, text).expect("fixture");
        fs::File::options()
            .write(true)
            .open(path)
            .expect("file")
            .set_modified(std::time::UNIX_EPOCH)
            .expect("fixed time");
    };
    let current = || snapshot(from.path(), to.path()).expect("snapshot");
    write(&auth, "one");
    write(&state, "one");
    let skipped = current();
    write(&auth, "two");
    write(&state, "two");
    assert_eq!(skipped, current());
    fs::remove_file(db).expect("remove fixture");
    let copying = current();
    assert_ne!(skipped, copying);
    write(&state, "one");
    assert_ne!(copying, current());
}

#[test]
fn an_edited_script_invalidates_the_plan_even_when_the_destination_has_scripts() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    for home in [&from, &to] {
        fs::create_dir(home.path().join("scripts")).expect("scripts");
    }
    let script = from.path().join("scripts").join("job.py");
    fs::write(&script, "one").expect("fixture");
    let before = snapshot(from.path(), to.path()).expect("snapshot");
    fs::write(&script, "two").expect("edit");
    assert_ne!(before, snapshot(from.path(), to.path()).expect("snapshot"));
}

#[test]
fn a_consumed_or_changed_preview_cannot_copy_again() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    let config = Config::new(PathBuf::new(), to.path().to_owned());
    let plan = Plan {
        id: "one".to_owned(),
        snapshot: snapshot(from.path(), to.path()).expect("snapshot"),
        from: from.path().to_owned(),
        config,
    };
    let state = Migration(Mutex::new(Some(plan)));
    assert!(state.apply("wrong").is_err());
    fs::write(from.path().join("SOUL.md"), "new").expect("fixture");
    let changed = state.apply("one").expect_err("stale");
    assert_eq!(changed, CHANGED);
    assert!(changed.contains("See what would be copied"));
    let consumed = state.apply("one").expect_err("consumed");
    assert!(consumed.contains("See what would be copied"));
    assert!(!to.path().join("SOUL.md").exists());
}

#[test]
fn the_engine_previews_then_copies_once_without_replacing_the_profile() {
    let root = tempfile::tempdir().expect("private home");
    let from = root.path().join("source folder");
    let to = root.path().join("app folder");
    fs::create_dir(&from).expect("source");
    fs::create_dir(&to).expect("destination");
    let exe = std::env::current_exe().expect("test path");
    let name = format!("reformed{}", std::env::consts::EXE_SUFFIX);
    let Some(engine) = exe
        .ancestors()
        .skip(1)
        .take(6)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
    else {
        assert!(std::env::var_os("REFORMED_TEST_REQUIRE_ENGINE").is_none());
        return;
    };
    let mut config = Config::new(engine, to.clone());
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        config.extra_env.push((key.into(), root.path().into()));
    }
    fs::write(from.join("SOUL.md"), "unique fixture content").expect("source text");
    fs::write(to.join("sessions.db"), "keep this").expect("store");
    let migration = Migration::default();
    let preview = migration
        .preview(config, from, "one".to_owned())
        .expect("preview");
    assert_eq!(preview["plan_id"], "one");
    assert!(!preview["lines"].to_string().contains("--apply"));
    assert!(preview["lines"].to_string().contains("SOUL.md: to copy"));
    assert!(!preview.to_string().contains("unique fixture content"));
    assert!(!to.join("SOUL.md").exists());
    let applied = migration.apply("one").expect("apply");
    assert_eq!(applied["failed"], false);
    assert_eq!(
        fs::read_to_string(to.join("SOUL.md")).expect("copied"),
        "unique fixture content"
    );
    assert_eq!(
        fs::read_to_string(to.join("sessions.db")).expect("store"),
        "keep this"
    );
    assert!(migration.apply("one").is_err());
}

#[test]
fn concurrent_and_aborted_migration_calls_fail_cleanly() {
    let from = tempfile::tempdir().expect("source");
    let to = tempfile::tempdir().expect("destination");
    let migration = Migration::default();
    let _busy = migration.0.lock().expect("lock migration");
    assert_eq!(
        migration
            .preview(
                engine(to.path(), "ready"),
                from.path().to_owned(),
                "one".to_owned(),
            )
            .expect_err("busy preview"),
        "Another migration is in progress."
    );
    assert_eq!(
        migration.apply("one").expect_err("busy apply"),
        "Another migration is in progress."
    );
    drop(_busy);

    let bare = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("bare mock app");
    let app = bare.handle().clone();
    tauri::async_runtime::block_on(async {
        assert_eq!(
            plan_with_discovery(app.clone(), Preview { from: None }, Config::discover)
                .await
                .expect_err("missing state fails preview"),
            FAILED
        );
        assert_eq!(
            super::apply(
                app,
                Apply {
                    plan_id: "one".to_owned(),
                },
            )
            .await
            .expect_err("missing state fails apply"),
            FAILED
        );
    });
}
