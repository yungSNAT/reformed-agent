// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::path::PathBuf;

use hermes_core::Message;

use super::*;
use crate::commands::{handle_cli_backup, handle_cli_import};
use crate::fs_bounded::tests::make_test_link;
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

async fn back_up() -> String {
    let archive = std::env::temp_dir().join("backup.tar.gz");
    let archive = archive.to_string_lossy().into_owned();
    handle_cli_backup(Some(archive.clone()))
        .await
        .expect("back up");
    archive
}

/// Backs up a home with the chat `archived`, then adds the chat `new` and changes the config.
async fn home_changed_since_its_backup() -> (PathBuf, String) {
    let home = hermes_config::hermes_home();
    fs::write(home.join("config.yaml"), ARCHIVED).expect("write the archived config");
    save_chat(&home, "archived");
    let archive = back_up().await;
    fs::write(home.join("config.yaml"), LIVE).expect("write the live config");
    save_chat(&home, "new");
    (home, archive)
}

/// What is in `state-snapshots`; nothing when the folder is absent.
fn copies(home: &Path) -> Vec<PathBuf> {
    fs::read_dir(home.join("state-snapshots"))
        .into_iter()
        .flatten()
        .map(|entry| entry.expect("list the copies").path())
        .collect()
}

/// Imports the only copy, as the import that made it says to.
async fn import_the_copy(home: &Path) {
    let copies = copies(home);
    let [copy] = copies.as_slice() else {
        panic!("expected 1 copy, found {copies:?}");
    };
    handle_cli_import(copy.to_string_lossy().into_owned(), true)
        .await
        .expect("import the copy");
}

#[test]
fn a_persons_data_but_not_what_one_launch_leaves_puts_a_home_in_use() {
    if !isolated_test_profile::enter(&test_name(
        "a_persons_data_but_not_what_one_launch_leaves_puts_a_home_in_use",
    )) {
        return;
    }
    let home = hermes_config::hermes_home();
    for folder in ["auth", "cron/.scheduler", "sessions/saved"] {
        fs::create_dir_all(home.join(folder)).expect("create a folder");
    }
    for (file, text) in [
        (".session-snapshots.lock", ""),
        ("auth/provenance.key", ""),
        ("cron/.scheduler/store.lock", ""),
        ("gateway_state.json", "{}"),
        (
            "sessions/s1.json",
            r#"{"session_info":{"session_id":"s1"},"messages":[]}"#,
        ),
    ] {
        fs::write(home.join(file), text).expect("write what a launch leaves");
    }
    SessionPersistence::new(&home)
        .ensure_db()
        .expect("create the chat database");
    assert!(!holds_state(&home));

    for file in [
        "config.yaml",
        "cli-config.yaml",
        "gateway.json",
        ".env",
        "auth.json",
        "auth/pool.json",
        "auth/google_oauth.json",
        "mcp_auth.json",
        "hub_token",
        "state.db",
        "cron/jobs.json",
        "sessions/a.json",
        "sessions/saved/a.json",
    ] {
        fs::write(home.join(file), "").expect("write the marker");
        assert!(holds_state(&home), "{file}");
        fs::remove_file(home.join(file)).expect("remove the marker");
    }
    fs::create_dir_all(home.join("profiles/work")).expect("create a profile");
    assert!(holds_state(&home), "profiles");
    fs::remove_dir_all(home.join("profiles")).expect("remove the profile");
    assert!(!holds_state(&home));
    save_chat(&home, "new");
    assert!(holds_state(&home), "sessions.db");
}

#[test]
fn only_a_yes_to_the_question_lets_an_import_go_on() {
    let home = tempfile::tempdir().expect("create a home");
    let home = home.path();
    confirm(home, false, |_| panic!("asked about an empty home")).expect("go on");
    fs::write(home.join("config.yaml"), LIVE).expect("write the config");

    confirm(home, true, |_| panic!("asked despite --yes")).expect("go on");
    confirm(home, false, |_| true).expect("go on");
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
async fn importing_the_copy_puts_back_every_file_the_import_replaced() {
    if !isolated_test_profile::enter(&test_name(
        "importing_the_copy_puts_back_every_file_the_import_replaced",
    )) {
        return;
    }
    let home = hermes_config::hermes_home();
    let files = ["auth/pool.json", "memories/MEMORY.md", "profiles/work/.env"];
    let write_all = |text: &str| {
        for file in files {
            let file = home.join(file);
            fs::create_dir_all(file.parent().expect("a folder")).expect("create the folder");
            fs::write(file, text).expect("write a file");
        }
    };
    write_all("archived");
    let (home, archive) = home_changed_since_its_backup().await;
    write_all("live");

    handle_cli_import(archive, true).await.expect("import");
    assert_eq!(config_text(&home), ARCHIVED);
    assert!(holds_chat(&home, "archived") && !holds_chat(&home, "new"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).expect("a mode").permissions().mode() & 0o777;
        assert_eq!(mode(&copies(&home)[0]), 0o600);
        assert_eq!(mode(&home.join("state-snapshots")), 0o700);
    }

    import_the_copy(&home).await;
    assert_eq!(config_text(&home), LIVE);
    assert!(holds_chat(&home, "new"));
    for file in files {
        let text = fs::read_to_string(home.join(file)).expect("read a file");
        assert_eq!(text, "live", "{file}");
    }
}

#[tokio::test]
async fn an_import_that_asks_nothing_still_copies_what_it_replaces() {
    if !isolated_test_profile::enter(&test_name(
        "an_import_that_asks_nothing_still_copies_what_it_replaces",
    )) {
        return;
    }
    let home = hermes_config::hermes_home();
    let notes = home.join("notes.txt");
    fs::write(&notes, "archived").expect("write the archived notes");
    let archive = back_up().await;

    fs::remove_file(&notes).expect("remove the notes");
    handle_cli_import(archive.clone(), false)
        .await
        .expect("import into an empty home");
    assert_eq!(copies(&home), Vec::<PathBuf>::new());

    fs::write(&notes, "live").expect("write the live notes");
    handle_cli_import(archive, false).await.expect("import");
    import_the_copy(&home).await;
    assert_eq!(fs::read_to_string(&notes).expect("read the notes"), "live");
}

#[tokio::test]
async fn a_file_replaced_through_a_link_inside_the_home_is_copied() {
    if !isolated_test_profile::enter(&test_name(
        "a_file_replaced_through_a_link_inside_the_home_is_copied",
    )) {
        return;
    }
    let home = hermes_config::hermes_home();
    let saved = home.join("sessions").join("saved");
    fs::create_dir_all(&saved).expect("create a folder");
    fs::write(saved.join("a.json"), "archived").expect("write the archived chat");
    let archive = back_up().await;
    fs::remove_dir_all(&saved).expect("remove the folder");
    let data = home.join("data");
    fs::create_dir(&data).expect("create a folder");
    make_test_link(&saved, &data);
    let chat = data.join("a.json");
    fs::write(&chat, "live").expect("write the live chat");

    handle_cli_import(archive, true).await.expect("import");
    assert_eq!(fs::read_to_string(&chat).expect("read it"), "archived");
    import_the_copy(&home).await;
    assert_eq!(fs::read_to_string(&chat).expect("read it"), "live");
}

#[tokio::test]
async fn importing_the_copy_puts_back_a_damaged_database_as_it_was() {
    if !isolated_test_profile::enter(&test_name(
        "importing_the_copy_puts_back_a_damaged_database_as_it_was",
    )) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;
    let database = home.join("sessions.db");
    fs::remove_file(&database).expect("remove the database");
    Connection::open(&database)
        .expect("create a database")
        .execute_batch(
            "PRAGMA page_size = 4096; CREATE TABLE nums(v TEXT); INSERT INTO nums VALUES ('kept');",
        )
        .expect("write 2 pages");
    let mut damaged = fs::read(&database).expect("read the database");
    damaged[4096..4112].fill(0xff);
    fs::write(&database, &damaged).expect("damage the second page");

    handle_cli_import(archive, true).await.expect("import");
    assert!(holds_chat(&home, "archived"));
    import_the_copy(&home).await;

    let put_back = fs::read(&database).expect("read the database");
    // SQLite counts the copy as a change in the 100-byte file header.
    assert_eq!(put_back[100..], damaged[100..]);
}

#[tokio::test]
async fn an_import_stops_when_a_file_it_replaces_cannot_be_copied() {
    if !isolated_test_profile::enter(&test_name(
        "an_import_stops_when_a_file_it_replaces_cannot_be_copied",
    )) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;
    let database = home.join("sessions.db");
    let mut unreadable = [0; 4096];
    unreadable[..16].copy_from_slice(b"SQLite format 3\0");
    fs::write(&database, unreadable).expect("damage the database");

    let stopped = handle_cli_import(archive, true)
        .await
        .expect_err("the database cannot be copied")
        .to_string();

    assert!(
        stopped.contains("before it changed anything") && stopped.contains("sessions.db"),
        "{stopped}"
    );
    assert_eq!(config_text(&home), LIVE);
    assert_eq!(fs::read(&database).expect("read the database"), unreadable);
    assert_eq!(copies(&home), Vec::<PathBuf>::new());
}

#[tokio::test]
async fn an_import_stops_rather_than_write_its_copy_through_a_link() {
    if !isolated_test_profile::enter(&test_name(
        "an_import_stops_rather_than_write_its_copy_through_a_link",
    )) {
        return;
    }
    let (home, archive) = home_changed_since_its_backup().await;
    let outside = tempfile::tempdir().expect("create a folder");
    make_test_link(&home.join("state-snapshots"), outside.path());

    let stopped = handle_cli_import(archive, true)
        .await
        .expect_err("the folder is a link")
        .to_string();

    assert!(stopped.contains("not a plain folder"), "{stopped}");
    assert_eq!(config_text(&home), LIVE);
    let written = fs::read_dir(outside.path()).expect("list the folder");
    assert_eq!(written.count(), 0);
}

#[test]
fn a_copy_too_large_to_import_is_kept_without_an_import_command() {
    let home = tempfile::tempdir().expect("create a home");
    let (small, large) = (home.path().join("small"), home.path().join("large"));
    fs::write(&small, "x").expect("write a small file");
    fs::File::create(&large)
        .and_then(|file| file.set_len(64 * 1024 * 1024 + 1))
        .expect("write a file over the entry limit");
    let keep = |member: &str, file: PathBuf| {
        keep_replaced(home.path(), &[(PathBuf::from(member), file)]).expect("copy the file")
    };

    let told = keep("hermes/small", small);
    assert!(told.contains("reformed --config-dir "), "{told}");
    let told = keep("hermes/large", large);
    assert!(told.contains("unpack it by hand"), "{told}");
    assert!(!told.contains("reformed --config-dir "), "{told}");
    assert_eq!(copies(home.path()).len(), 2);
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
