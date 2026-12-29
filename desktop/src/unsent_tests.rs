// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What a window keeps for the next one, through the page's own commands and on a damaged file.

use std::fs;
use std::path::Path;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::FILE;
use super::MAX_BYTES;
use super::Unsent;
use super::read;
use super::write;
use crate::ipc::tests::build_mock_webview;
use crate::ipc::tests::invoke_raw;
use crate::state::AppState;

fn nothing() -> Value {
    json!({ "text": "", "messages": [] })
}

fn kept(home: &Path) -> Value {
    let unsent = read(home).expect("readable profile");
    serde_json::to_value(unsent).expect("plain text")
}

fn draft(text: &str) -> Unsent {
    Unsent {
        text: text.to_owned(),
        messages: Vec::new(),
    }
}

/// Runs one command in a new window, as after the app opens again.
fn command(home: Option<&TempDir>, name: &str, args: Value) -> Result<Value, Value> {
    let home = home.map(|dir| dir.path().to_owned());
    let window = build_mock_webview(AppState::with_home(false, false, None, home));
    invoke_raw(&window, name, args).map(|body| body.deserialize().expect("JSON answer"))
}

#[test]
fn unsent_text_comes_back_in_its_own_profile_until_nothing_is_left() {
    let home = TempDir::new().expect("profile");
    let other = TempDir::new().expect("other profile");
    let load = |home| command(Some(home), "load_unsent", json!({}));
    let save = |unsent: &Value| command(Some(&home), "save_unsent", unsent.clone());
    assert_eq!(load(&home), Ok(nothing()));
    assert_eq!(save(&nothing()), Ok(Value::Null), "there is no file yet");

    let unsent = json!({ "text": "Draft\n\u{201c}two\u{201d}", "messages": [
        { "sessionId": "chat", "text": "First" },
        { "sessionId": null, "text": "Second" },
    ]});
    assert_eq!(save(&unsent), Ok(Value::Null));
    assert_eq!(load(&home), Ok(unsent));
    assert_eq!(load(&other), Ok(nothing()));

    assert_eq!(save(&nothing()), Ok(Value::Null));
    let left = fs::read_dir(home.path()).expect("profile").count();
    assert_eq!(left, 0, "neither the file nor a temporary one stays");
}

#[test]
fn a_window_without_a_profile_keeps_nothing_and_says_so() {
    assert!(command(None, "load_unsent", json!({})).is_err());
    assert!(command(None, "save_unsent", nothing()).is_err());
}

#[test]
fn a_damaged_file_counts_as_empty_and_the_next_save_replaces_it() {
    let home = TempDir::new().expect("profile");
    let path = home.path().join(FILE);
    let long = usize::try_from(MAX_BYTES).expect("a small limit") + 1;
    for damaged in [
        &b"{\"text\":\"Dra"[..],
        b"[1]",
        b"\xff",
        b"",
        &vec![b' '; long],
    ] {
        fs::write(&path, damaged).expect("damage the file");
        assert_eq!(kept(home.path()), nothing());
        write(home.path(), &draft("New")).expect("save");
        assert_eq!(kept(home.path())["text"], "New");
    }
}

#[test]
fn a_save_that_fails_leaves_the_earlier_text() {
    let home = TempDir::new().expect("profile");
    write(home.path(), &draft("Good")).expect("save");
    let long = usize::try_from(MAX_BYTES).expect("a small limit");
    assert!(write(home.path(), &draft(&"a".repeat(long))).is_err());
    assert_eq!(kept(home.path())["text"], "Good");
    assert!(write(&home.path().join("missing"), &draft("Lost")).is_err());

    fs::remove_file(home.path().join(FILE)).expect("clear");
    fs::create_dir(home.path().join(FILE)).expect("block the file");
    assert!(write(home.path(), &draft("Blocked")).is_err());
    assert!(write(home.path(), &draft("")).is_err());
    assert_eq!(kept(home.path()), nothing());
}

#[cfg(unix)]
#[test]
fn a_link_is_refused_and_only_the_owner_can_read_the_text() {
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new().expect("profile");
    let path = home.path().join(FILE);
    let other = home.path().join("other");
    let theirs = r#"{"text":"Theirs","messages":[]}"#;
    fs::write(&other, theirs).expect("other file");
    std::os::unix::fs::symlink(&other, &path).expect("link");
    assert_eq!(kept(home.path()), nothing());
    write(home.path(), &draft("Mine")).expect("replace the link");
    assert_eq!(fs::read_to_string(&other).expect("other file"), theirs);
    let mode = fs::metadata(&path)
        .expect("saved file")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}
