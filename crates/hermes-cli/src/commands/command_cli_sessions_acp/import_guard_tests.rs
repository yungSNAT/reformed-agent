// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::path::PathBuf;

use hermes_core::Message;

use super::*;
use crate::commands::SessionPersistence;
use crate::commands::{handle_cli_backup, handle_cli_import};
use crate::isolated_test_profile;

const ARCHIVED: &str = "model: archived\n";
const LIVE: &str = "model: live\n";

fn test_name(test: &str) -> String {
    format!("commands::import_guard::tests::{test}")
}

fn save_chat(home: &Path, id: &str) {
    SessionPersistence::new(home)
        .persist_session(id, &[Message::user("hello")], None, None, None, None)
        .expect("save a chat");
}

fn holds_chat(home: &Path, id: &str) -> bool {
    SessionPersistence::new(home)
        .has_session(id)
        .expect("look up a chat")
}

fn config_text(home: &Path) -> String {
    fs::read_to_string(home.join("config.yaml")).expect("read the config")
}

/// Backs up a home with the chat `archived`, then adds the chat `new` and changes the config.
async fn home_changed_since_its_backup() -> (PathBuf, String) {
    let home = hermes_config::hermes_home();
    let archive = std::env::temp_dir().join("backup.tar.gz");
    let archive = archive.to_string_lossy().into_owned();
    fs::write(home.join("config.yaml"), ARCHIVED).expect("write the archived config");
    save_chat(&home, "archived");
    handle_cli_backup(Some(archive.clone()))
        .await
        .expect("back up");
    fs::write(home.join("config.yaml"), LIVE).expect("write the live config");
    save_chat(&home, "new");
    (home, archive)
}

/// The published state snapshots; none when the folder is absent.
fn state_copies(home: &Path) -> Vec<PathBuf> {
    fs::read_dir(home.join("state-snapshots"))
        .into_iter()
        .flatten()
        .map(|entry| entry.expect("list the state snapshots").path())
        .collect()
}

#[test]
fn settings_keys_or_chats_put_a_home_in_use() {
    if !isolated_test_profile::enter(&test_name(
        "settings_keys_or_chats_put_a_home_in_use",
    )) {
        return;
    }
    let home = hermes_config::hermes_home();
    for folder in ["cron", "sessions/saved"] {
        fs::create_dir_all(home.join(folder)).expect("create an empty folder");
    }
    fs::write(home.join("notes.txt"), "").expect("write a file that is not state");
    assert!(!backup_command::holds_state(&home));
    for file in [
        "config.yaml",
        "cli-config.yaml",
        "gateway.json",
        ".env",
        "auth.json",
        "cron/jobs.json",
        "sessions.db",
        "sessions/a.json",
        "sessions/saved/a.json",
    ] {
        fs::write(home.join(file), "").expect("write the marker");
        assert!(backup_command::holds_state(&home), "{file}");
        fs::remove_file(home.join(file)).expect("remove the marker");
    }
}

#[test]
fn only_a_yes_to_the_question_lets_an_import_go_on() {
    let home = tempfile::tempdir().expect("create a home");
    let home = home.path();
    assert!(!confirm(home, false, |_| panic!("asked about an empty home")).expect("go on"));
    fs::write(home.join("config.yaml"), LIVE).expect("write the config");

    assert!(confirm(home, true, |_| panic!("asked despite --yes")).expect("go on"));
    assert!(confirm(home, false, |_| true).expect("go on"));
    let refused = confirm(home, false, |question| {
        assert!(question.contains("can replace"), "{question}");
        false
    })
    .expect_err("the answer was no")
    .to_string();
    assert!(refused.contains("nothing was changed"), "{refused}");
}

#[tokio::test]
async fn an_import_into_a_used_home_without_a_terminal_changes_nothing() {
    // The piped answer must not count: only a terminal is asked.
    if !isolated_test_profile::enter_with_input(
        &test_name("an_import_into_a_used_home_without_a_terminal_changes_nothing"),
        b"yes\n",
    ) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;

    let refused = handle_cli_import(archive, false)
        .await
        .expect_err("nobody confirmed the import")
        .to_string();

    assert!(refused.contains("nothing was changed"), "{refused}");
    assert!(refused.contains("--yes"), "{refused}");
    assert_eq!(config_text(&home), LIVE);
    assert!(holds_chat(&home, "new"));
    assert!(!home.join("state-snapshots").exists());
}

#[tokio::test]
async fn a_confirmed_import_keeps_a_copy_of_the_chats_it_replaces() {
    if !isolated_test_profile::enter(&test_name(
        "a_confirmed_import_keeps_a_copy_of_the_chats_it_replaces",
    )) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;

    handle_cli_import(archive, true).await.expect("import");

    assert_eq!(config_text(&home), ARCHIVED);
    assert!(holds_chat(&home, "archived") && !holds_chat(&home, "new"));
    let copies = state_copies(&home);
    let [copy] = copies.as_slice() else {
        panic!("expected 1 state snapshot, found {copies:?}");
    };
    assert!(
        copy.to_string_lossy().ends_with("-before-import"),
        "{copy:?}"
    );
    assert!(holds_chat(copy, "new"));
    assert_eq!(config_text(copy), LIVE);
}

#[test]
fn the_copy_names_the_command_that_puts_it_back() {
    if !isolated_test_profile::enter(&test_name("the_copy_names_the_command_that_puts_it_back")) {
        return;
    }
    let home = hermes_config::hermes_home();
    fs::write(home.join("config.yaml"), LIVE).expect("write the config");

    let told = keep_state(&home).expect("copy the state files");

    let copies = state_copies(&home);
    let id = copies[0].file_name().expect("a snapshot has a name");
    let restore = format!("/backup snapshot restore {}", id.to_string_lossy());
    assert!(told.contains(&restore), "{told}");
}

#[tokio::test]
async fn an_import_stops_when_a_state_file_cannot_be_copied() {
    if !isolated_test_profile::enter(&test_name(
        "an_import_stops_when_a_state_file_cannot_be_copied",
    )) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;
    let database = home.join("sessions.db");
    fs::write(&database, "not a database").expect("damage the database");

    let stopped = handle_cli_import(archive, true)
        .await
        .expect_err("the database cannot be copied")
        .to_string();

    assert!(
        stopped.contains("before it changed anything") && stopped.contains("sessions.db"),
        "{stopped}"
    );
    assert_eq!(config_text(&home), LIVE);
    assert_eq!(
        fs::read_to_string(&database).expect("read the database"),
        "not a database"
    );
    assert_eq!(state_copies(&home), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn an_import_looks_for_a_gateway_before_it_copies_anything() {
    if !isolated_test_profile::enter(&test_name(
        "an_import_looks_for_a_gateway_before_it_copies_anything",
    )) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;
    fs::write(home.join("gateway.pid"), "4242\n").expect("write the gateway marker");

    let refused = handle_cli_import(archive, true)
        .await
        .expect_err("a gateway owns the home")
        .to_string();

    assert!(refused.contains("a gateway owns this home"), "{refused}");
    assert_eq!(config_text(&home), LIVE);
    assert!(!home.join("state-snapshots").exists());
}

#[tokio::test]
async fn an_import_of_a_damaged_archive_makes_no_copy() {
    if !isolated_test_profile::enter(&test_name("an_import_of_a_damaged_archive_makes_no_copy")) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;
    let whole = fs::read(&archive).expect("read the archive");
    fs::write(&archive, &whole[..whole.len() / 2]).expect("cut the archive short");

    handle_cli_import(archive, true)
        .await
        .expect_err("the archive is damaged");

    assert_eq!(config_text(&home), LIVE);
    assert!(holds_chat(&home, "new"));
    assert!(!home.join("state-snapshots").exists());
}
