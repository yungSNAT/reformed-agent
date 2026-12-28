// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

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
    let engine = exe
        .parent()
        .and_then(Path::parent)
        .expect("test target")
        .join(format!("reformed{}", std::env::consts::EXE_SUFFIX));
    if !engine.is_file() {
        assert!(std::env::var_os("REFORMED_TEST_REQUIRE_ENGINE").is_none());
        return;
    }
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
