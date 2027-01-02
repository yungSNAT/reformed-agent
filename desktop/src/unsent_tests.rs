// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What a window keeps for the next one, through the page's own commands and on a damaged file.

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use tauri::WebviewWindow;
use tauri::test::MockRuntime;
use tempfile::TempDir;

use super::ALREADY_SENT;
use super::FILE;
use super::FILE_STUCK;
use super::MAX_BYTES;
use super::Progress;
use super::Unsent;
use super::read;
use super::write;
use crate::ipc::tests::build_mock_webview;
use crate::ipc::tests::invoke_raw;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::state::AppState;

fn nothing() -> Value {
    json!({ "text": "", "newChat": false, "messages": [] })
}

fn revision(number: u64, text: &str) -> Value {
    json!({ "revision": number, "text": text, "newChat": false, "messages": [] })
}

fn kept(home: &Path) -> Value {
    let unsent = read(home).expect("readable profile");
    serde_json::to_value(unsent).expect("plain text")
}

fn draft(text: &str) -> Unsent {
    Unsent {
        text: text.to_owned(),
        ..Unsent::default()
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
    let load = |home| {
        let mut kept = command(Some(home), "load_unsent", json!({}))?;
        assert_eq!(kept["revision"], 0, "a new window starts again");
        kept.as_object_mut().expect("fields").remove("revision");
        Ok::<_, Value>(kept)
    };
    let save = |unsent: &Value| {
        let mut args = unsent.clone();
        args["revision"] = json!(1);
        command(Some(&home), "save_unsent", args)
    };
    assert_eq!(load(&home), Ok(nothing()));
    assert_eq!(save(&nothing()), Ok(Value::Null), "there is no file yet");

    let unsent = json!({ "text": "Draft\n\u{201c}two\u{201d}", "newChat": true, "messages": [
        { "id": "a", "sessionId": "chat", "text": "First" },
        { "id": "b", "sessionId": null, "text": "Second" },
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
    assert!(command(None, "save_unsent", revision(1, "Draft")).is_err());
}

#[test]
fn the_newest_state_wins_in_whatever_order_the_saves_run() {
    let home = TempDir::new().expect("profile");
    let window = build_mock_webview(AppState::with_home(
        false,
        false,
        None,
        Some(home.path().to_owned()),
    ));
    for (number, text) in [(2, "New"), (1, "Old"), (2, "Twice")] {
        invoke_raw(&window, "save_unsent", revision(number, text)).expect("save");
        assert_eq!(kept(home.path())["text"], "New");
    }
    // A page that loads again goes on from there, whatever the clock says.
    let loaded = invoke_raw(&window, "load_unsent", json!({})).expect("load");
    let loaded: Value = loaded.deserialize().expect("JSON answer");
    assert_eq!(loaded["revision"], 2);
    invoke_raw(&window, "save_unsent", revision(3, "Next")).expect("save");
    assert_eq!(kept(home.path())["text"], "Next");
}

/// Opens a window on a profile and connects it to the gateway.
fn connected(home: Option<&TempDir>, server: &BlockingMockGateway) -> WebviewWindow<MockRuntime> {
    let home = home.map(|dir| dir.path().to_owned());
    let state = AppState::with_home(true, false, Some(server.url.clone()), home);
    let window = build_mock_webview(state);
    invoke_raw(&window, "connect_gateway", json!({})).expect("connect");
    window
}

fn gateway() -> BlockingMockGateway {
    BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false)
}

fn send(
    window: &WebviewWindow<MockRuntime>,
    chat: &Value,
    id: &str,
    text: &str,
) -> Result<Value, Value> {
    let args = json!({ "sessionId": chat, "text": text, "messageId": id });
    invoke_raw(window, "send_message", args).map(|body| body.deserialize().expect("JSON answer"))
}

/// What the page asks to keep when `ids` name its messages.
fn messages(number: u64, ids: &[&str]) -> Value {
    let message = |id: &&str| json!({ "id": id, "sessionId": null, "text": "Text" });
    let messages: Vec<Value> = ids.iter().map(message).collect();
    json!({ "revision": number, "text": "Draft", "newChat": false, "messages": messages })
}

fn kept_ids(home: &TempDir) -> Vec<String> {
    let unsent = read(home.path()).expect("readable profile");
    unsent.messages.into_iter().map(|msg| msg.id).collect()
}

#[test]
fn a_message_goes_once_and_an_older_page_cannot_bring_it_back() {
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let save = |unsent| invoke_raw(&window, "save_unsent", unsent).expect("save");
    save(messages(1, &["one", "two"]));
    let sent = send(&window, &Value::Null, "one", "One").expect("sent");
    assert_eq!(sent["status"], "started");
    assert_eq!(kept_ids(&home), ["two"]);
    assert_eq!(kept(home.path())["text"], "Draft");
    save(messages(2, &["one", "two"]));
    assert_eq!(kept_ids(&home), ["two"], "the page did not hear of it yet");

    // The reply to it ends by itself.
    for _ in 0..200 {
        if !home.path().join("desktop-detached.json").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let again = send(&window, &sent["session_id"], "one", "One");
    assert_eq!(again, Err(json!("This message was already sent.")));
    let next = send(&window, &sent["session_id"], "two", "Two").expect("sent");
    assert_eq!(next["status"], "started", "the second try left no turn");
    let chat = json!({ "sessionId": sent["session_id"] });
    let chat = invoke_raw(&window, "load_session_history", chat).expect("chat");
    let chat: Value = chat.deserialize().expect("JSON answer");
    let texts = chat["messages"].as_array().expect("messages").iter();
    assert_eq!(texts.filter(|msg| msg["content"] == "One").count(), 1);
}

#[test]
fn a_sent_draft_does_not_come_back_when_its_last_save_failed() {
    for (listed, left) in [(None, ""), (Some("one"), "One ")] {
        let home = TempDir::new().expect("profile");
        let server = gateway();
        let window = connected(Some(&home), &server);
        let mut unsent = messages(1, listed.as_slice());
        unsent["text"] = json!("One ");
        invoke_raw(&window, "save_unsent", unsent).expect("save");
        send(&window, &Value::Null, "one", "One").expect("sent");
        assert_eq!(kept(home.path())["text"], left);
        assert_eq!(kept_ids(&home), [""; 0]);
    }
}

#[test]
fn a_message_that_did_not_go_can_be_sent_again() {
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let save = |unsent| invoke_raw(&window, "save_unsent", unsent).expect("save");
    save(messages(1, &["one", "two"]));
    for number in [2, 3] {
        let refused = send(&window, &Value::Null, "one", "__fail_submit__").expect_err("refused");
        assert!(refused.to_string().contains("session busy"), "{refused}");
        assert_eq!(kept_ids(&home), ["two"], "it left the file before it went");
        save(messages(number, &["one", "two"]));
        assert_eq!(kept_ids(&home), ["one", "two"], "it is the person's again");
    }

    let running = send(&window, &Value::Null, "hold", "__hold__").expect("sent");
    let held = send(&window, &running["session_id"], "one", "One").expect("held");
    assert_eq!(held["status"], "held");
    assert_eq!(kept_ids(&home), ["one", "two"]);
    let behind = send(&window, &Value::Null, "one", "One").expect("held");
    assert_eq!(behind["status"], "held_elsewhere");
    assert_eq!(kept_ids(&home), ["one", "two"], "it never left the file");
}

#[test]
fn a_newer_save_that_fails_does_not_keep_a_sent_message() {
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let save = |unsent| invoke_raw(&window, "save_unsent", unsent);
    save(messages(1, &["one"])).expect("save");
    let long = "a".repeat(usize::try_from(MAX_BYTES).expect("a small limit"));
    assert!(save(revision(2, &long)).is_err());
    assert_eq!(kept_ids(&home), ["one"], "the earlier state stays");
    send(&window, &Value::Null, "one", "One").expect("sent");
    assert!(kept_ids(&home).is_empty());
    save(revision(2, "Short")).expect("the same revision can try again");
    assert_eq!(kept(home.path())["text"], "Short");
}

#[test]
fn a_draft_saved_before_the_send_cannot_land_after_it() {
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let save = |unsent| invoke_raw(&window, "save_unsent", unsent).expect("save");
    let args = json!({ "text": "One", "messageId": "one", "unsentRevision": 3 });
    invoke_raw(&window, "send_message", args).expect("sent");
    save(revision(2, "One"));
    assert_eq!(
        kept(home.path()),
        nothing(),
        "this save is from before the send"
    );
    save(messages(3, &["one", "two"]));
    assert_eq!(kept_ids(&home), ["two"], "this one knows of the send");
}

/// Until it is dropped, nothing can replace or delete the file.
#[cfg(windows)]
fn hold(home: &TempDir) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = fs::OpenOptions::new();
    // Other programs may read and write it.
    let file = options.read(true).share_mode(3);
    file.open(home.path().join(FILE)).expect("open the file")
}

#[cfg(unix)]
fn hold(home: &TempDir) -> impl Drop {
    use std::os::unix::fs::PermissionsExt;
    struct Held(std::path::PathBuf);
    impl Drop for Held {
        fn drop(&mut self) {
            fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700)).expect("unlock");
        }
    }
    let path = home.path().to_owned();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).expect("lock the folder");
    Held(path)
}

#[test]
fn a_message_that_a_stuck_file_still_offers_does_not_go() {
    for (left, id, refused) in [
        (messages(1, &["one"]), "one", true),
        (messages(1, &["one"]), "two", false),
        (revision(1, "One "), "one", true),
    ] {
        let home = TempDir::new().expect("profile");
        let unsent = serde_json::from_value(left.clone()).expect("unsent text");
        write(home.path(), &unsent).expect("save");
        let mut progress = Progress::default();
        let mut take_out = || progress.take_out(home.path(), id.to_owned(), "One");
        let held = hold(&home);
        assert_eq!(take_out(), refused.then_some(FILE_STUCK), "{left} {id}");
        drop(held);
        let again = (!refused).then_some(ALREADY_SENT);
        assert_eq!(
            take_out(),
            again,
            "it goes once the file is free: {left} {id}"
        );
    }
}

#[test]
fn a_message_goes_when_the_file_cannot_change() {
    let home = TempDir::new().expect("profile");
    fs::create_dir(home.path().join(FILE)).expect("block the file");
    let server = gateway();
    for home in [Some(&home), None] {
        let window = connected(home, &server);
        let sent = send(&window, &Value::Null, "one", "One").expect("sent");
        assert_eq!(sent["status"], "started");
    }
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_does_not_offer_a_sent_message() {
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let path = home.path().join(FILE);
    let only =
        r#"{"text":"","newChat":false,"messages":[{"id":"one","sessionId":null,"text":"One"}]}"#;
    fs::write(&path, only).expect("save");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).expect("lock the file");
    send(&window, &Value::Null, "one", "One").expect("sent");
    assert!(!path.exists());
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
    let limit = usize::try_from(MAX_BYTES).expect("a small limit");
    let room = limit - serde_json::to_vec(&draft("")).expect("JSON").len();
    let longest = "a".repeat(room);
    write(home.path(), &draft(&longest)).expect("save as much as fits");
    assert!(write(home.path(), &draft(&"b".repeat(room + 1))).is_err());
    assert!(
        kept(home.path())["text"] == longest,
        "the earlier text stays"
    );
    assert!(write(&home.path().join("missing"), &draft("Lost")).is_err());

    fs::remove_file(home.path().join(FILE)).expect("clear");
    fs::create_dir(home.path().join(FILE)).expect("block the file");
    assert!(write(home.path(), &draft("Blocked")).is_err());
    assert!(write(home.path(), &draft("")).is_err());
    assert_eq!(kept(home.path()), nothing());
}

#[test]
fn a_file_that_cannot_be_reached_is_an_error_and_not_an_empty_one() {
    assert!(read(Path::new("no\0such")).is_err());
}

#[cfg(unix)]
#[test]
fn a_link_is_refused_and_only_the_owner_can_read_the_text() {
    use std::os::unix::fs::PermissionsExt;
    let home = TempDir::new().expect("profile");
    let path = home.path().join(FILE);
    let other = home.path().join("other");
    let theirs = r#"{"text":"Theirs","newChat":false,"messages":[]}"#;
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

#[test]
fn the_file_holds_the_number_of_images_and_never_an_image() {
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let save = |unsent| invoke_raw(&window, "save_unsent", unsent).expect("save");
    let mut unsent = messages(1, &["one", "two"]);
    unsent["images"] = json!(3);
    unsent["messages"][1]["images"] = json!(2);
    save(unsent);
    let file = kept(home.path());
    assert_eq!(file["images"], 3);
    assert_eq!(file["messages"][0].get("images"), None);
    assert_eq!(file["messages"][1]["images"], 2);

    let chat = Value::Null;
    let args =
        json!({ "sessionId": chat, "text": "Text", "messageId": "two", "images": ["c2VjcmV0"] });
    invoke_raw(&window, "send_message", args).expect("sent");
    let bytes = fs::read_to_string(home.path().join(FILE)).expect("file");
    assert!(!bytes.contains("c2VjcmV0"), "{bytes}");
    assert_eq!(kept_ids(&home), ["one"]);

    // Images without text are worth a word after a restart too.
    save(json!({ "revision": 9, "text": "", "newChat": false, "messages": [], "images": 1 }));
    assert_eq!(kept(home.path())["images"], 1);
    save(revision(10, ""));
    assert!(!home.path().join(FILE).exists());
}

#[test]
fn a_draft_that_went_leaves_no_word_about_its_images() {
    let home = TempDir::new().expect("profile");
    let server = gateway();
    let window = connected(Some(&home), &server);
    let mut unsent = revision(1, "One");
    unsent["images"] = json!(1);
    invoke_raw(&window, "save_unsent", unsent).expect("save");
    send(&window, &Value::Null, "one", "One").expect("sent");
    assert!(!home.path().join(FILE).exists());
}
