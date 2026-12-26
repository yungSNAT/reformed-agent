// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::fs::{self, File};

#[path = "support/snapshot_fixtures.rs"]
mod fixtures;

use fixtures::*;

#[tokio::test]
async fn snapshot_usage_and_missing_input_branches() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);

    run_snapshot(None, None)
        .await
        .expect("export without skills dir succeeds");
    run_snapshot(Some("unknown-sub"), None)
        .await
        .expect("unknown subcommand prints usage");
    assert_snapshot_err("import", None, "Missing snapshot path").await;
    assert_snapshot_err(
        "import",
        Some(&home.path().join("absent.tar.gz")),
        "Failed to open archive",
    )
    .await;
    setup_round_trip_tree(home.path());
    assert_snapshot_err(
        "export",
        Some(&home.path().join("missing-parent/out.tar.gz")),
        "Failed to create archive",
    )
    .await;
}

#[tokio::test]
#[cfg(unix)]
async fn snapshot_keeps_owner_execute_only() {
    use std::os::unix::fs::PermissionsExt;
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("scripts.tar.gz");
    let scripts = home.path().join("skills/scripts");
    fs::create_dir_all(&scripts).unwrap();
    let script = scripts.join("run.sh");
    fs::write(&script, b"#!/bin/sh\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    run_snapshot(Some("export"), Some(path_str(&archive)))
        .await
        .unwrap();
    fs::remove_file(&script).unwrap();
    run_snapshot(Some("import"), Some(path_str(&archive)))
        .await
        .unwrap();
    assert_eq!(
        fs::metadata(script).unwrap().permissions().mode() & 0o7777,
        0o700
    );
}

#[tokio::test]
async fn snapshot_export_bounds_entries_and_reports_publication_failure() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("archive.tar.gz");
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    fs::create_dir(&archive).unwrap();
    assert_snapshot_err("export", Some(&archive), "Failed to publish archive").await;
    fs::remove_dir(&archive).unwrap();
    for i in 0..2000 {
        File::create(skills.join(i.to_string())).unwrap();
    }
    assert_snapshot_err("export", Some(&archive), "entry limit").await;
    assert!(!archive.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_export_rejects_invalid_segments() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("archive.tar.gz");
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    fs::write(skills.join("not:portable"), b"data").unwrap();
    assert_snapshot_err("export", Some(&archive), "unsupported snapshot path").await;
    assert!(!archive.exists());
}

#[tokio::test]
async fn snapshot_export_refuses_unrestorable_files_and_keeps_previous_archive() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    let archive = home.path().join("existing.tar.gz");
    fs::write(&archive, b"original").unwrap();
    let skills = home.path().join("skills");
    fs::create_dir_all(&skills).unwrap();
    File::create(skills.join("large"))
        .unwrap()
        .set_len(10 * 1024 * 1024 + 1)
        .unwrap();
    assert_snapshot_err("export", Some(&archive), "Failed to archive").await;
    assert_eq!(fs::read(archive).unwrap(), b"original");
    assert_snapshot_err("export", Some(&skills.join("self.tar.gz")), "output inside").await;
}

#[tokio::test]
async fn snapshot_valid_round_trip_and_overwrite() {
    let _lock = ENV_LOCK.lock().await;
    let home = new_tempdir();
    let _env = EnvGuard::enter(home.path(), true);
    setup_round_trip_tree(home.path());

    let archive = home.path().join("roundtrip.tar.gz");
    run_snapshot(Some("export"), Some(path_str(&archive)))
        .await
        .expect("export valid tree");
    run_snapshot(Some("export"), None)
        .await
        .expect("export default filename");
    assert_eq!(count_default_snapshots(home.path()), 1);

    let skills = home.path().join("skills");
    remove_path(&skills);
    run_snapshot(Some("import"), Some(path_str(&archive)))
        .await
        .expect("import into missing skills dir");
    verify_round_trip_tree(home.path());

    reset_skills_as_file(&skills.join("alpha/SKILL.md"), "stale");
    run_snapshot(Some("import"), Some(path_str(&archive)))
        .await
        .expect("re-import overwrites existing files");
    verify_round_trip_tree(home.path());
}
