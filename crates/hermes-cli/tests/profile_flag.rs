// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The global `--profile` flag: it and `--config-dir` each choose the home, so giving both is
//! an error, and import-hermes-sessions, which writes to the folder --profile-dir names, refuses
//! them rather than ignoring them. `cron inbox` reads the chosen home's results only.

use assert_cmd::Command;

fn hermes(home: &std::path::Path) -> Command {
    let mut command = Command::cargo_bin("reformed").unwrap();
    command.env("HERMES_HOME", home);
    command
}

#[test]
fn profile_and_config_dir_together_exit_1() {
    let dir = tempfile::tempdir().unwrap();
    let output = hermes(dir.path())
        .args(["--profile", "work", "--config-dir"])
        .arg(dir.path())
        .args(["profile", "list"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--profile and --config-dir"), "{stderr}");
}

#[test]
fn import_hermes_sessions_refuses_profile_rather_than_ignoring_it() {
    let dir = tempfile::tempdir().unwrap();
    let export = dir.path().join("export.jsonl");
    std::fs::write(&export, "").unwrap();
    let target = dir.path().join("imported");
    let output = hermes(dir.path())
        .args(["--profile", "work", "import-hermes-sessions"])
        .arg(&export)
        .arg("--profile-dir")
        .arg(&target)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--profile-dir"), "{stderr}");
    assert!(!target.exists(), "the import ran despite --profile");
}

#[test]
fn cron_inbox_shows_only_the_chosen_profiles_results() {
    let dir = tempfile::tempdir().unwrap();
    let work_cron = dir.path().join("profiles").join("work").join("cron");
    let item = hermes_cron::publish_inbox_delivery(
        &hermes_cron::InboxDeliveryConfig::for_cron_dir(&work_cron),
        Some(&hermes_cron::CronJobOwner::local_cli(vec![
            "read_file".into()
        ])),
        &hermes_cron::DeliverConfig {
            target: hermes_cron::DeliverTarget::Inbox,
            platform: None,
        },
        &hermes_cron::InboxDeliveryRequest {
            job_id: "job-1".into(),
            job_name: Some("count the herons".into()),
            run_id: "run-1".into(),
            session_id: None,
            kind: hermes_cron::InboxItemKind::Result,
            output: "seven herons".into(),
        },
    )
    .unwrap()
    .unwrap();
    let run = |args: &[&str]| {
        let output = hermes(dir.path()).args(args).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), stdout, stderr)
    };

    let (code, stdout, stderr) = run(&["cron", "inbox"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains("No results"), "{stdout}");
    let (code, _, stderr) = run(&["cron", "inbox", &item.id]);
    assert_eq!(code, Some(1), "{stderr}");
    assert!(stderr.contains("unknown inbox id"), "{stderr}");
    assert!(
        !dir.path().join("cron").exists(),
        "an empty inbox was created"
    );

    let (code, stdout, stderr) = run(&["--profile", "work", "cron", "inbox"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains("[unread]"), "{stdout}");
    assert!(stdout.contains("count the herons"), "{stdout}");
    let (code, stdout, stderr) = run(&["--profile", "work", "cron", "inbox", &item.id]);
    assert_eq!(code, Some(0), "{stderr}");
    assert!(stdout.contains("seven herons"), "{stdout}");
    let (_, stdout, _) = run(&["--profile", "work", "cron", "inbox"]);
    assert!(stdout.contains("[read]"), "{stdout}");
}
