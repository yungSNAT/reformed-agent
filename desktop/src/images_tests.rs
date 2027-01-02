// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! An image goes once, with its own message and to its own chat, or it does not go.

use std::fs;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use tauri::Manager;
use tauri::WebviewWindow;
use tauri::test::MockRuntime;
use tempfile::TempDir;

use super::FILE;
use super::LEFT_BEHIND;
use super::load;
use super::submit;
use super::write_file;
use crate::ipc::tests::build_mock_webview;
use crate::ipc::tests::invoke_raw;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::RpcError;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::rpc::resolve_loopback_target;
use crate::state::AppState;

fn gateway(faults: MockFaults) -> BlockingMockGateway {
    // This gateway keeps no record of a message, so nothing else holds up the next one.
    let behavior = MockBehavior::SharedToken;
    BlockingMockGateway::start_with_behavior(behavior, None, SetupMode::Ready, faults, false)
}

fn window(home: &TempDir, server: &BlockingMockGateway) -> WebviewWindow<MockRuntime> {
    let home = Some(home.path().to_owned());
    let state = AppState::with_home(true, false, Some(server.url.clone()), home);
    let window = build_mock_webview(state);
    invoke_raw(&window, "connect_gateway", json!({})).expect("connect");
    window
}

fn send(
    window: &WebviewWindow<MockRuntime>,
    chat: &Value,
    text: &str,
    images: &[&str],
) -> Result<Value, Value> {
    let args = json!({ "sessionId": chat, "text": text, "messageId": text, "images": images });
    invoke_raw(window, "send_message", args).map(|body| body.deserialize().expect("JSON answer"))
}

/// What the gateway got in a chat: each message with the images that went with it.
fn received(window: &WebviewWindow<MockRuntime>, chat: &Value) -> Vec<String> {
    let args = json!({ "sessionId": chat });
    let chat = invoke_raw(window, "load_session_history", args).expect("chat");
    let chat: Value = chat.deserialize().expect("JSON answer");
    let messages = chat["messages"].as_array().expect("messages").iter();
    messages
        .filter(|msg| msg["role"] == "user")
        .map(|msg| msg["content"].as_str().expect("text").to_owned())
        .collect()
}

/// The images that the gateway was asked to add (+) and to give back (-), in order.
fn asked(server: &BlockingMockGateway) -> Vec<String> {
    let calls = server.key_calls().into_iter();
    calls
        .map(|(_, params)| match params["content_base64"].as_str() {
            Some(image) => format!("+{image}"),
            None => format!("-{}", params["path"].as_str().expect("a path")),
        })
        .collect()
}

fn refused(why: &str) -> Result<Value, Value> {
    Err(json!(format!("The gateway reported a problem: {why}")))
}

#[test]
fn a_message_goes_once_with_its_images_and_the_next_one_has_none() {
    let home = TempDir::new().expect("profile");
    let server = gateway(MockFaults::default());
    let window = window(&home, &server);
    let sent = send(&window, &Value::Null, "One", &["a", "b"]).expect("sent");
    let chat = &sent["session_id"];
    let again = send(&window, chat, "One", &["a", "b"]);
    assert_eq!(again, Err(json!("This message was already sent.")));
    send(&window, chat, "Two", &[]).expect("sent");
    assert_eq!(received(&window, chat), ["One + a + b", "Two"]);
    assert_eq!(asked(&server), ["+a", "+b"]);
    assert!(!home.path().join(FILE).exists());
}

#[test]
fn an_image_that_cannot_be_added_keeps_the_whole_message_back() {
    for (image, why) in [
        ("text", "is not a PNG, JPEG, GIF, WebP or BMP image"),
        ("damaged", "is damaged"),
        ("large", "is too large, or there are too many"),
        ("disk", "could not be added"),
    ] {
        let home = TempDir::new().expect("profile");
        let server = gateway(MockFaults::default());
        let window = window(&home, &server);
        let first = send(&window, &Value::Null, "First", &[]).expect("sent");
        let chat = &first["session_id"];
        let sent = send(&window, chat, "One", &["a", "b", image]);
        assert_eq!(
            sent,
            refused(&format!("image 3 {why}, so nothing was sent"))
        );
        let failed = format!("+{image}");
        assert_eq!(asked(&server), ["+a", "+b", &failed, "-a", "-b", "-none"]);
        assert_eq!(received(&window, chat), ["First"]);

        send(&window, chat, "Two", &[]).expect("sent");
        send(&window, chat, "One", &["a"]).expect("the same message can go again");
        assert_eq!(received(&window, chat), ["First", "Two", "One + a"]);
    }
}

#[test]
fn a_refused_message_leaves_no_image_for_the_next_one() {
    let home = TempDir::new().expect("profile");
    let server = gateway(MockFaults::default());
    let window = window(&home, &server);
    let first = send(&window, &Value::Null, "First", &[]).expect("sent");
    let chat = &first["session_id"];
    let sent = send(&window, chat, "__fail_submit__", &["a", "b"]);
    assert_eq!(sent, refused("session busy"));
    assert_eq!(asked(&server), ["+a", "+b", "-a", "-b", "-none"]);
    send(&window, chat, "Two", &[]).expect("sent");
    assert_eq!(received(&window, chat), ["First", "Two"]);
}

#[test]
fn an_image_that_stays_behind_goes_with_no_other_message() {
    // One whose path never arrived, and one that the gateway cannot remove.
    for (images, error) in [
        (
            &["a", "nameless"][..],
            "image 2 could not be added, so nothing was sent",
        ),
        (
            &["stuck", "text"],
            "image 2 is not a PNG, JPEG, GIF, WebP or BMP image, so nothing was sent",
        ),
    ] {
        let home = TempDir::new().expect("profile");
        let server = gateway(MockFaults::default());
        let window = window(&home, &server);
        let first = send(&window, &Value::Null, "First", &[]).expect("sent");
        let chat = &first["session_id"];
        assert_eq!(send(&window, chat, "One", images), refused(error));
        assert_eq!(send(&window, chat, "Two", &[]), refused(LEFT_BEHIND));
        assert_eq!(received(&window, chat), ["First"]);

        let other = send(&window, &Value::Null, "Other", &["b"]).expect("sent");
        assert_eq!(received(&window, &other["session_id"]), ["Other + b"]);
    }
}

async fn connect(server: &BlockingMockGateway) -> RpcClient {
    let target = resolve_loopback_target(&server.url).expect("loopback");
    let config = RpcConfig {
        request_timeout: Duration::from_millis(200),
        ..RpcConfig::default()
    };
    let connected = RpcClient::connect(&target, None, config).await;
    connected.expect("connects").0
}

async fn submit_to(
    client: &RpcClient,
    state: &AppState,
    chat: &str,
    images: &[&str],
) -> Result<Value, RpcError> {
    let images = images.iter().copied().map(str::to_owned).collect();
    let prompt = json!({ "session_id": chat, "text": "Hello" });
    submit(client, state, chat, images, prompt).await
}

#[tokio::test]
async fn a_message_without_an_answer_keeps_its_images_until_the_next_one() {
    let faults = MockFaults {
        ignore_submit: true,
        ..MockFaults::default()
    };
    let server = gateway(faults);
    let client = connect(&server).await;
    let state = AppState::new(false, false, None);
    let sent = submit_to(&client, &state, "chat", &["a"]).await;
    assert_eq!(sent, Err(RpcError::Timeout));
    assert_eq!(asked(&server), ["+a"], "the gateway may still send it");
    submit_to(&client, &state, "other", &[]).await.ok();
    assert_eq!(asked(&server), ["+a"]);
    submit_to(&client, &state, "chat", &["b"]).await.ok();
    assert_eq!(asked(&server), ["+a", "-a", "-none", "+b"]);
}

#[tokio::test]
async fn an_image_without_an_answer_holds_up_its_chat_until_the_gateway_has_none() {
    let left = Err(RpcError::Rpc {
        code: 0,
        message: LEFT_BEHIND.to_owned(),
    });
    let not_added = |number| {
        let message = format!("image {number} could not be added, so nothing was sent");
        Err(RpcError::Rpc { code: 0, message })
    };
    let server = gateway(MockFaults::default());
    let state = AppState::new(false, false, None);
    for image in ["lost", "cut"] {
        let client = connect(&server).await;
        let sent = submit_to(&client, &state, image, &["a", image]).await;
        assert_eq!(sent, not_added(2));
        let client = connect(&server).await;
        assert_eq!(submit_to(&client, &state, image, &[]).await, left);
        client.close();
        assert_eq!(submit_to(&client, &state, image, &[]).await, left);
    }
    let client = connect(&server).await;
    let sent = submit_to(&client, &state, "gone", &["lost"]).await;
    assert_eq!(sent, not_added(1));
    let sent = submit_to(&client, &state, "gone", &[]).await;
    assert_eq!(sent.expect("sent")["status"], "streaming");
}

#[test]
fn a_message_sent_at_the_same_time_does_not_take_the_images() {
    let home = TempDir::new().expect("profile");
    let server = gateway(MockFaults::default());
    let window = window(&home, &server);
    let first = send(&window, &Value::Null, "First", &[]).expect("sent");
    let chat = first["session_id"].as_str().expect("a chat");
    tauri::async_runtime::block_on(async {
        let state = window.state::<AppState>();
        let client = state.active_client().await.expect("connected");
        let prompt = |text| json!({ "session_id": chat, "text": text });
        let images = vec!["a".to_owned(), "b".to_owned()];
        let (one, two) = tokio::join!(
            submit(&client, &state, chat, images, prompt("One")),
            submit(&client, &state, chat, Vec::new(), prompt("Two")),
        );
        one.and(two).expect("sent");
    });
    let chat = json!(chat);
    assert_eq!(received(&window, &chat), ["First", "One + a + b", "Two"]);
}

#[tokio::test]
async fn a_restarted_window_clears_or_blocks_staged_images_left_by_an_earlier_launch() {
    let home = TempDir::new().expect("profile");
    let path = home.path().join(FILE);
    let faults = MockFaults {
        ignore_submit: true,
        ..MockFaults::default()
    };
    let server = gateway(faults);
    let first = AppState::with_home(false, false, None, Some(home.path().to_owned()));
    let client = connect(&server).await;
    assert_eq!(
        submit_to(&client, &first, "chat", &["a"]).await,
        Err(RpcError::Timeout)
    );
    assert!(path.is_file());
    let server = gateway(MockFaults::default());
    let second = AppState::with_home(false, false, None, Some(home.path().to_owned()));
    let client = connect(&server).await;
    let sent = submit_to(&client, &second, "chat", &[]).await;
    assert_eq!(sent.expect("sent")["status"], "streaming");
    assert_eq!(asked(&server), ["-a", "-none"]);
    assert!(!path.exists());

    let lost_server = gateway(MockFaults::default());
    let client = connect(&lost_server).await;
    let first = AppState::with_home(false, false, None, Some(home.path().to_owned()));
    assert!(submit_to(&client, &first, "lost", &["lost"]).await.is_err());
    assert!(path.is_file());
    let second = AppState::with_home(false, false, None, Some(home.path().to_owned()));
    let client = connect(&lost_server).await;
    let left = Err(RpcError::Rpc {
        code: 0,
        message: LEFT_BEHIND.to_owned(),
    });
    assert_eq!(submit_to(&client, &second, "lost", &[]).await, left);
}

#[test]
fn non_regular_or_damaged_staged_files_load_as_empty_and_empty_writes_clean_up() {
    let home = TempDir::new().expect("profile");
    let path = home.path().join(FILE);
    assert!(load(None).is_empty());
    assert!(load(Some(home.path())).is_empty());
    write_file(home.path(), &super::Staged::new()).expect("missing file ok");

    fs::write(&path, "not json").expect("damaged");
    assert!(load(Some(home.path())).is_empty());

    fs::remove_file(&path).expect("clear");
    fs::create_dir(&path).expect("dir");
    assert!(load(Some(home.path())).is_empty());
    assert!(write_file(home.path(), &super::Staged::new()).is_err());
    fs::remove_dir(&path).expect("clear dir");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let other = home.path().join("other");
        fs::write(&other, r#"{"chat":["secret"]}"#).expect("other");
        std::os::unix::fs::symlink(&other, &path).expect("link");
        assert!(load(Some(home.path())).is_empty());
        let mut staged = super::Staged::new();
        staged.insert("chat".to_owned(), vec!["a".to_owned()]);
        write_file(home.path(), &staged).expect("replace link");
        let mode = fs::metadata(&path).expect("file").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(
            fs::read_to_string(&other).expect("other"),
            r#"{"chat":["secret"]}"#
        );
    }
}
