// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs;
use std::path::PathBuf;

use hermes_core::Message;
use serde_json::json;

use super::*;
use crate::commands::{handle_cli_sessions, CliSessionsOptions};

fn entered(test: &str) -> bool {
    crate::isolated_test_profile::enter(&format!("commands::session_names::tests::{test}"))
}

/// Saves `<name>.json` holding the chat `id`, as `/save` and `sessions rename` leave it.
fn save_file(home: &Path, name: &str, id: &str) -> PathBuf {
    let dir = home.join("sessions");
    fs::create_dir_all(&dir).expect("create the sessions folder");
    let path = dir.join(format!("{name}.json"));
    let body = json!({
        "session_info": {"session_id": id},
        "messages": [{"role": "user", "content": name}],
    });
    fs::write(&path, body.to_string()).expect("write a snapshot");
    path
}

fn save_rows(home: &Path, id: &str) -> SessionPersistence {
    let store = SessionPersistence::new(home);
    store
        .persist_session(id, &[Message::user("hello")], None, None, None, None)
        .expect("store a chat");
    store
}

fn stored(store: &SessionPersistence, id: &str) -> bool {
    store.has_session(id).expect("look up a chat")
}

fn file_names(home: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(home.join("sessions"))
        .expect("list the sessions folder")
        .map(|entry| entry.expect("read an entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort_unstable();
    names
}

async fn sessions(action: &str, id: &str, name: Option<&str>) -> Result<(), AgentError> {
    handle_cli_sessions(CliSessionsOptions {
        action: Some(action.into()),
        session: None,
        id: Some(id.into()),
        session_id: None,
        name: name.map(Into::into),
        format: None,
        only: None,
        output: None,
        redact: false,
        yes: true,
        source: None,
        older_than: None,
    })
    .await
}

fn entry(home: &Path, name: &str) -> SessionSnapshotEntry {
    resolve_unique_session_snapshot(&home.join("sessions"), name)
        .expect("read the snapshots")
        .expect("the snapshot exists")
}

#[tokio::test]
async fn a_rename_onto_another_chat_changes_neither() {
    if !entered("a_rename_onto_another_chat_changes_neither") {
        return;
    }
    let home = hermes_config::hermes_home();
    let first = save_file(&home, "first", "first");
    let notes = save_file(&home, "notes", "second");
    let before = [&first, &notes].map(|path| fs::read(path).expect("read a chat"));
    save_rows(&home, "gateway-chat");

    for taken in ["notes", "NOTES", " notes ", "gateway-chat"] {
        let refused = sessions("rename", "first", Some(taken))
            .await
            .expect_err(taken)
            .to_string();
        assert!(
            refused.contains("Nothing was renamed") && refused.contains("another chat"),
            "{refused}"
        );
    }

    assert_eq!(file_names(&home), ["first.json", "notes.json"]);
    let after = [&first, &notes].map(|path| fs::read(path).expect("read a chat"));
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_rename_takes_only_a_plain_unreserved_name() {
    if !entered("a_rename_takes_only_a_plain_unreserved_name") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "first", "first");
    let one_shot = "oneshot-3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3";
    for (name, reason) in [
        ("../config", "plain file name"),
        ("a/b", "plain file name"),
        ("a\\b", "plain file name"),
        ("a:b", "plain file name"),
        ("..", "plain file name"),
        ("  ", "plain file name"),
        ("nul", "Windows reserves"),
        ("Con.old", "Windows reserves"),
        (one_shot, "reserved for one-shot runs"),
    ] {
        let refused = sessions("rename", "first", Some(name))
            .await
            .expect_err(name);
        assert!(
            matches!(&refused, AgentError::Config(text)
                if text.contains("Nothing was renamed") && text.contains(reason)),
            "{name}: {refused}"
        );
    }
    assert_eq!(file_names(&home), ["first.json"]);
    assert!(!home.join("config.json").exists());
}

#[tokio::test]
async fn a_rename_cannot_reach_a_file_outside_the_sessions_folder() {
    if !entered("a_rename_cannot_reach_a_file_outside_the_sessions_folder") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "first", "first");
    fs::write(home.join("config.json"), "{}").expect("write a file outside the folder");

    sessions("rename", "../config", Some("taken"))
        .await
        .expect("an unknown chat is reported, not an error");

    assert!(home.join("config.json").is_file());
    assert_eq!(file_names(&home), ["first.json"]);
}

#[tokio::test]
async fn a_rename_takes_a_prefix_and_can_change_only_the_case() {
    if !entered("a_rename_takes_a_prefix_and_can_change_only_the_case") {
        return;
    }
    let home = hermes_config::hermes_home();
    let id = "3f2a9c1e";
    save_file(&home, id, id);
    save_rows(&home, id);

    sessions("rename", "3f2a", Some("notes"))
        .await
        .expect("rename by prefix");
    assert_eq!(file_names(&home), ["notes.json"]);
    sessions("rename", "notes", Some("Notes"))
        .await
        .expect("change the case");
    assert_eq!(file_names(&home), ["Notes.json"]);

    // The rows of the chat being renamed do not take its own name.
    save_rows(&home, "Notes");
    sessions("rename", "Notes", Some("Notes"))
        .await
        .expect("keep the name");
    assert_eq!(file_names(&home), ["Notes.json"]);
}

#[tokio::test]
async fn a_change_of_case_refuses_the_name_of_a_chat_that_has_only_rows() {
    if !entered("a_change_of_case_refuses_the_name_of_a_chat_that_has_only_rows") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "notes", "a1");
    save_rows(&home, "Notes");

    let refused = sessions("rename", "notes", Some("Notes"))
        .await
        .expect_err("another chat is stored as 'Notes'")
        .to_string();

    assert!(refused.contains("another chat already has"), "{refused}");
    assert_eq!(file_names(&home), ["notes.json"]);
}

#[tokio::test]
async fn a_rename_can_make_a_path_longer_than_260_characters() {
    if !entered("a_rename_can_make_a_path_longer_than_260_characters") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "first", "first");
    let long = "n".repeat(240);

    sessions("rename", "first", Some(&long))
        .await
        .expect("rename to a long name");

    assert_eq!(file_names(&home), [format!("{long}.json")]);
}

#[tokio::test]
async fn an_exact_stored_id_does_not_rename_a_file_that_starts_with_it() {
    if !entered("an_exact_stored_id_does_not_rename_a_file_that_starts_with_it") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "websocket-chat-notes", "b2");
    save_rows(&home, "websocket-chat");

    let refused = sessions("rename", "websocket-chat", Some("work"))
        .await
        .expect_err("the chat has no file")
        .to_string();

    assert!(refused.contains("has only stored messages"), "{refused}");
    assert_eq!(file_names(&home), ["websocket-chat-notes.json"]);
}

#[tokio::test]
async fn a_rename_refuses_the_name_of_a_chat_that_has_only_rows_in_any_case() {
    if !entered("a_rename_refuses_the_name_of_a_chat_that_has_only_rows_in_any_case") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "first", "first");
    save_rows(&home, "Notes");
    save_rows(&home, "\u{c9}t\u{e9}");

    for name in ["Notes", "NOTES", "\u{e9}t\u{e9}"] {
        let refused = sessions("rename", "first", Some(name))
            .await
            .expect_err(name)
            .to_string();
        assert!(refused.contains("another chat already has"), "{refused}");
    }
    assert_eq!(file_names(&home), ["first.json"]);
}

#[test]
fn a_chat_saved_after_the_name_check_is_not_replaced() {
    let home = tempfile::tempdir().expect("create a home");
    let first = save_file(home.path(), "first", "first");
    let notes = save_file(home.path(), "notes", "second");
    let before = [&first, &notes].map(|path| fs::read(path).expect("read a chat"));

    let refused = move_to_free_name(&first, &notes)
        .expect_err("the name was taken in the meantime")
        .to_string();

    assert!(refused.contains("Nothing was renamed"), "{refused}");
    let after = [&first, &notes].map(|path| fs::read(path).expect("read a chat"));
    assert_eq!(after, before);
}

/// Only here, as 2 names that differ in case are 1 file on Windows and macOS.
#[cfg(target_os = "linux")]
#[test]
fn names_that_differ_only_in_case_stay_2_chats() {
    let home = tempfile::tempdir().expect("create a home");
    let lower = save_file(home.path(), "notes", "a1");
    let upper = save_file(home.path(), "Notes", "b2");

    // Both, as the folder can list either first.
    assert_eq!(entry(home.path(), "notes").path, lower);
    assert_eq!(entry(home.path(), "Notes").path, upper);

    let before = [&lower, &upper].map(|path| fs::read(path).expect("read a chat"));
    move_to_free_name(&lower, &upper).expect_err("a change of case replaces no other chat");
    let after = [&lower, &upper].map(|path| fs::read(path).expect("read a chat"));
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_renamed_chat_can_take_its_first_name_back() {
    if !entered("a_renamed_chat_can_take_its_first_name_back") {
        return;
    }
    let home = hermes_config::hermes_home();
    for first in ["first", "oneshot-3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3"] {
        let file = save_file(&home, first, first);
        save_rows(&home, first);

        for (from, to) in [(first, "notes"), ("notes", first)] {
            sessions("rename", from, Some(to)).await.expect(to);
            assert_eq!(file_names(&home), [format!("{to}.json")]);
        }
        fs::remove_file(file).expect("remove the chat's file");
    }
}

#[test]
fn only_a_copy_beside_another_file_of_its_chat_is_an_artifact() {
    let shown = |files: &[(&str, Option<&str>)]| {
        let files: Vec<_> = files
            .iter()
            .map(|(name, id)| (name.to_string(), id.map(ToString::to_string)))
            .collect();
        shown_as_sessions(&files)
    };
    // Renamed, so the only file of its chat.
    assert_eq!(
        shown(&[("notes", Some("a")), ("b", Some("b"))]),
        [true, true]
    );
    // Beside its original, whose own ID differs in case and spacing.
    assert_eq!(
        shown(&[("notes", Some("a")), ("A", Some(" a "))]),
        [false, true]
    );
    // Copies whose original is gone.
    assert_eq!(
        shown(&[("one", Some("a")), ("two", Some("A"))]),
        [false, false]
    );
    // No ID to go by.
    assert_eq!(shown(&[("x", None), ("", Some(" "))]), [false, false]);
}

#[tokio::test]
async fn deleting_a_renamed_chat_names_the_command_that_removes_its_messages() {
    if !entered("deleting_a_renamed_chat_names_the_command_that_removes_its_messages") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "a1", "a1");
    let store = save_rows(&home, "a1");
    sessions("rename", "a1", Some("notes"))
        .await
        .expect("rename");
    let renamed = entry(&home, "notes");

    sessions("delete", "notes", None).await.expect("delete");

    assert!(file_names(&home).is_empty());
    assert!(stored(&store, "a1"));
    let said = kept_messages(&store, &renamed).expect("look for kept messages");
    let [note] = said.as_slice() else {
        panic!("expected 1 note, found {said:?}");
    };
    assert!(
        note.ends_with("run: reformed sessions delete --id a1"),
        "{note}"
    );

    sessions("delete", "a1", None)
        .await
        .expect("the named command");
    assert!(!stored(&store, "a1"));
    let said = kept_messages(&store, &renamed).expect("look for kept messages");
    assert!(said.is_empty(), "{said:?}");
}

#[tokio::test]
async fn deleting_a_copy_keeps_the_rows_of_its_original() {
    if !entered("deleting_a_copy_keeps_the_rows_of_its_original") {
        return;
    }
    let home = hermes_config::hermes_home();
    let store = save_rows(&home, "a1");
    for original_has_a_file in [true, false] {
        let original = save_file(&home, "a1", "a1");
        if !original_has_a_file {
            fs::remove_file(&original).expect("remove the original's file");
        }
        let copy = save_file(&home, "notes", "a1");
        // The copy's own name can also have rows, and those go with it.
        save_rows(&home, "notes");

        sessions("delete", "notes", None).await.expect("delete");

        assert!(!copy.exists());
        assert_eq!(original.exists(), original_has_a_file);
        assert!(stored(&store, "a1"));
        assert!(!stored(&store, "notes"));
    }
}

#[tokio::test]
async fn deleting_an_exact_stored_id_keeps_a_file_that_starts_with_it() {
    if !entered("deleting_an_exact_stored_id_keeps_a_file_that_starts_with_it") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "a1-backup", "a1");
    save_rows(&home, "a1-backup");
    let store = save_rows(&home, "a1");

    sessions("delete", "a1", None).await.expect("delete");

    assert!(!stored(&store, "a1"));
    assert!(stored(&store, "a1-backup"));
    assert_eq!(file_names(&home), ["a1-backup.json"]);
}

#[tokio::test]
async fn an_exact_stored_id_never_means_another_chats_file_in_other_capitals() {
    if !entered("an_exact_stored_id_never_means_another_chats_file_in_other_capitals") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "notes", "a1");
    let store = save_rows(&home, "Notes");

    sessions("rename", "Notes", Some("work"))
        .await
        .expect_err("the chat has no file");
    sessions("delete", "Notes", None).await.expect("delete");
    assert!(!stored(&store, "Notes"));
    assert_eq!(file_names(&home), ["notes.json"]);
}

#[tokio::test]
async fn deleting_an_unreadable_snapshot_says_its_messages_were_kept() {
    if !entered("deleting_an_unreadable_snapshot_says_its_messages_were_kept") {
        return;
    }
    let home = hermes_config::hermes_home();
    let store = save_rows(&home, "a1");
    let broken = save_file(&home, "broken", "a1");
    fs::write(&broken, "not JSON").expect("damage the snapshot");
    let snapshot = entry(&home, "broken");

    sessions("delete", "broken", None).await.expect("delete");

    assert!(!broken.exists());
    assert!(stored(&store, "a1"));
    let said = kept_messages(&store, &snapshot).expect("look for kept messages");
    let [note] = said.as_slice() else {
        panic!("expected 1 note, found {said:?}");
    };
    assert!(note.contains("could not be read"), "{note}");
    assert!(note.contains("were kept"), "{note}");
}

#[test]
fn a_chat_under_its_own_name_leaves_nothing_to_say() {
    if !entered("a_chat_under_its_own_name_leaves_nothing_to_say") {
        return;
    }
    let home = hermes_config::hermes_home();
    save_file(&home, "a1", "a1");
    let store = save_rows(&home, "a1");
    let said = kept_messages(&store, &entry(&home, "a1")).expect("look for kept messages");
    assert!(said.is_empty(), "{said:?}");
}
