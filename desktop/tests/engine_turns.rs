// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Real-engine turns: a message from the window to the real gateway, closed whilst the reply
//! streams and opened again. The model's requests and the tool's effects are counted, so a
//! message sent twice fails here.
//!
//! Finds the engine as `engine_real.rs` does.

use std::env;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;
use tauri::App;
use tauri::Listener;
use tauri::WebviewWindow;
use tauri::test::MockRuntime;
use tempfile::TempDir;

use reformed_desktop_tauri::attach;
use reformed_desktop_tauri::engine;
use reformed_desktop_tauri::owned;
use reformed_desktop_tauri::recovery::RecoveryView;
use reformed_desktop_tauri::rpc::GatewayToken;
use reformed_desktop_tauri::rpc::RpcClient;
use reformed_desktop_tauri::rpc::RpcConfig;
use reformed_desktop_tauri::rpc::resolve_loopback_target;
use reformed_desktop_tauri::sessions::CHAT_STREAM_EVENT;
use reformed_desktop_tauri::sessions::CancelTurnAck;
use reformed_desktop_tauri::sessions::MessageRole;
use reformed_desktop_tauri::sessions::MessageStatus;
use reformed_desktop_tauri::sessions::SendMessageAck;
use reformed_desktop_tauri::sessions::SessionHistory;
use reformed_desktop_tauri::sessions::StreamEvent;
use reformed_desktop_tauri::state::AppState;

#[path = "support/model.rs"]
mod model;
#[path = "support/engine.rs"]
mod support;

use model::ANSWER;
use model::Counts;
use model::Model;
use model::PREFIX;
use model::PROMPT;
use support::ChildGuard;
use support::Window;
use support::invoke;
use support::invoke_raw;
use support::isolated_config;
use support::open_owned_window;
use support::open_window;
use support::require_or_skip_engine;

const WAIT: Duration = Duration::from_secs(120);
const PROMPT_LINE: &str = "Your message: Cedar lantern 8129";

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

type Stream = Arc<Mutex<Vec<StreamEvent>>>;

/// Everything the window is told about its chats from now on.
fn watch_stream(app: &App<MockRuntime>) -> Stream {
    let events = Stream::default();
    let sink = Arc::clone(&events);
    app.listen(CHAT_STREAM_EVENT, move |event| {
        let event = serde_json::from_str(event.payload()).expect("a stream event");
        sink.lock().expect("stream lock").push(event);
    });
    events
}

/// Sends the prompt in a new chat and waits until the window shows the start of the reply.
fn send_prompt(app: &App<MockRuntime>, webview: &WebviewWindow<MockRuntime>) -> SendMessageAck {
    let events = watch_stream(app);
    let body = json!({ "sessionId": null, "text": PROMPT });
    let ack: SendMessageAck = invoke(webview, "send_message", body);
    wait_for("the start of the reply", || {
        let events = events.lock().expect("stream lock");
        events.iter().any(|event| {
            matches!(event, StreamEvent::MessageDelta { message_id, content, .. }
                if Some(message_id) == ack.admission_id.as_ref() && content.trim_start() == PREFIX)
        })
    });
    ack
}

/// Asserts that the window refuses another message until the recorded turn is settled.
fn assert_sending_is_refused(webview: &WebviewWindow<MockRuntime>, session_id: &str) {
    let body = json!({ "sessionId": session_id, "text": "Another message" });
    let refused = invoke_raw(webview, "send_message", body).expect_err("the turn is not settled");
    assert_eq!(
        refused,
        "Follow the notice about the previous reply before you send another message."
    );
}

#[test]
fn a_tool_turn_cut_off_by_closing_the_window_is_reported_and_never_sent_again() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let model = Model::serve(home.path(), true);
    let once = Counts {
        first_requests: 1,
        continuations: 1,
        effects: 1,
    };
    let (app, webview, _) = open_owned_window(&engine, home.path());
    let ack = send_prompt(&app, &webview);
    let record = home.path().join("desktop-interrupted.json");
    assert!(record.is_file(), "the turn is recorded before it is sent");
    assert_eq!(model.counts(), once);
    owned::shutdown(app.handle());

    for dismissed in [false, true] {
        let (app, webview, _) = open_owned_window(&engine, home.path());
        let notice: RecoveryView = invoke(&webview, "recovery_notice", json!({}));
        assert_eq!(
            notice.lines[..2],
            [
                "The previous reply was interrupted. A tool may already have run.",
                PROMPT_LINE
            ]
        );
        assert!(notice.dismissible, "{notice:?}");
        assert_sending_is_refused(&webview, &ack.session_id);
        if dismissed {
            let left: RecoveryView = invoke(&webview, "dismiss_recovery", json!({}));
            assert_eq!(left, RecoveryView::default());
        }
        assert_eq!(record.exists(), !dismissed);
        owned::shutdown(app.handle());
        assert_eq!(model.counts(), once, "reopening sent the message again");
    }
}

/// Starts the profile's shared gateway as `reformed gateway run` and waits until it can be joined.
fn start_shared_gateway(engine: &Path, home: &Path) -> ChildGuard {
    let config = isolated_config(engine, home, Arc::default());
    let gateway = Command::new(engine)
        .args(["gateway", "run", "--quiet"])
        .env_clear()
        .envs(engine::child_env(env::vars_os(), home))
        .envs(config.extra_env)
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("start the shared gateway");
    let gateway = ChildGuard(gateway);
    wait_for("the shared gateway", || attach::resolve(home).is_ok());
    gateway
}

/// Opens a mock window as `--attach-gateway` does.
fn open_attached_window(home: &Path) -> Window {
    let state = AppState::with_home(true, false, None, Some(home.to_path_buf()));
    open_window(state, owned::start_owned_for_app)
}

/// The final text of the turn `admission_id`, once the window has it, and whether it was saved.
fn wait_for_reply(events: &Stream, admission_id: &str) -> (String, bool) {
    let finished = || {
        let events = events.lock().expect("stream lock");
        events.iter().find_map(|event| match event {
            StreamEvent::MessageComplete {
                message_id,
                content,
                reply_saved,
                ..
            } if message_id == admission_id => Some((content.clone(), *reply_saved)),
            _ => None,
        })
    };
    wait_for("the end of the reply", || finished().is_some());
    finished().expect("the end of the reply")
}

/// Asserts that the notice says only that a new message waits. The chat shows the reply so far.
fn assert_waiting_for_the_reply(webview: &WebviewWindow<MockRuntime>) {
    let notice: RecoveryView = invoke(webview, "recovery_notice", json!({}));
    assert_eq!(
        notice.lines,
        ["A message that you send now waits until the previous reply finishes."]
    );
}

fn assert_shows_the_reply_so_far(chat: &SessionHistory) {
    let shown: Vec<_> = chat
        .messages
        .iter()
        .map(|row| (row.role, row.content.as_str(), row.status))
        .collect();
    assert_eq!(
        shown,
        [
            (MessageRole::User, PROMPT, MessageStatus::Complete),
            (MessageRole::Assistant, PREFIX, MessageStatus::Streaming)
        ],
        "the message and what its reply says so far"
    );
}

/// A new chat waits for another chat's reply, and the window can leave it and come back.
fn assert_new_chat_waits(webview: &WebviewWindow<MockRuntime>) {
    let body = json!({ "sessionId": null, "text": "In a new chat" });
    let fresh: SendMessageAck = invoke(webview, "send_message", body);
    assert_eq!(fresh.status, "held_elsewhere");
    let body = json!({ "sessionId": fresh.session_id });
    let empty: SessionHistory = invoke(webview, "load_session_history", body);
    assert!(empty.messages.is_empty() && !empty.running, "{empty:?}");
}

fn assert_saved_once(webview: &WebviewWindow<MockRuntime>, session_id: &str) {
    let body = json!({ "sessionId": session_id });
    let saved: SessionHistory = invoke(webview, "load_session_history", body);
    let saved: Vec<_> = saved
        .messages
        .iter()
        .map(|row| (row.role, row.content.as_str()))
        .collect();
    assert_eq!(
        saved,
        [
            (MessageRole::User, PROMPT),
            (MessageRole::Assistant, ANSWER)
        ]
    );
}

#[test]
fn a_reopened_window_rejoins_the_turn_that_the_shared_gateway_still_runs() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let model = Model::serve(home.path(), false);
    let once = Counts {
        first_requests: 1,
        continuations: 0,
        effects: 0,
    };
    let mut gateway = start_shared_gateway(&engine, home.path());
    let (app, webview, first) = open_attached_window(home.path());
    let ack = send_prompt(&app, &webview);
    let record = home.path().join("desktop-detached.json");
    assert!(record.is_file(), "the turn is recorded before it is sent");
    owned::shutdown(app.handle());

    let (app, webview, second) = open_attached_window(home.path());
    assert_eq!(second.replay_epoch, first.replay_epoch, "the same gateway");
    let rejoined = second.active_session.expect("the chat that still runs");
    assert_eq!(rejoined.session_id, ack.session_id);
    assert!(rejoined.running, "{rejoined:?}");
    assert_shows_the_reply_so_far(&rejoined);
    assert_waiting_for_the_reply(&webview);
    let body = json!({ "sessionId": ack.session_id, "text": "Another message" });
    let another: SendMessageAck = invoke(&webview, "send_message", body);
    assert_eq!(
        another.status, "held",
        "the page sends it when the reply ends"
    );
    assert_new_chat_waits(&webview);

    let events = watch_stream(&app);
    model.release();
    let admission_id = ack.admission_id.expect("an admission");
    let reply = wait_for_reply(&events, &admission_id);
    assert_eq!(reply, (ANSWER.to_owned(), true));
    let pieces = events.lock().expect("stream lock");
    let said = pieces.iter().find_map(|event| match event {
        StreamEvent::MessageDelta { content, .. } => Some(content.trim_start()),
        _ => None,
    });
    assert_eq!(said, Some(ANSWER), "a piece comes with the start");
    drop(pieces);
    assert!(!record.exists(), "a finished turn is no longer recorded");
    assert_saved_once(&webview, &ack.session_id);
    owned::shutdown(app.handle());
    assert_eq!(model.counts(), once);
    let ended = gateway.0.try_wait().expect("gateway status");
    assert_eq!(ended, None, "closing a window stopped the shared gateway");
}

/// Whether the window heard that the turn `admission_id` was stopped.
fn was_stopped(events: &Stream, admission_id: &str) -> bool {
    let events = events.lock().expect("stream lock");
    events.iter().any(|event| {
        matches!(
            event,
            StreamEvent::MessageComplete { message_id, status: MessageStatus::Interrupted, .. }
                if message_id == admission_id
        )
    })
}

#[test]
fn stop_ends_a_reply_that_a_reopened_window_rejoined() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let _model = Model::serve(home.path(), false);
    let _gateway = start_shared_gateway(&engine, home.path());
    let (app, webview, _) = open_attached_window(home.path());
    let ack = send_prompt(&app, &webview);
    owned::shutdown(app.handle());

    let (app, webview, _) = open_attached_window(home.path());
    let events = watch_stream(&app);
    let chat = json!({ "sessionId": ack.session_id });
    let stop: CancelTurnAck = invoke(&webview, "cancel_turn", chat);
    assert!(stop.cancelled, "the gateway knows the message by its name");
    let admission_id = ack.admission_id.expect("an admission");
    wait_for("the end of the stopped reply", || {
        was_stopped(&events, &admission_id)
    });
    assert!(!home.path().join("desktop-detached.json").exists());
    let body = json!({ "sessionId": ack.session_id, "text": "Another message" });
    let another: SendMessageAck = invoke(&webview, "send_message", body);
    assert_eq!(another.status, "started");
    owned::shutdown(app.handle());
}

/// Starts a reply in a new chat of the shared gateway, as another program does, and returns its
/// connection, the chat and the reply's admission.
async fn start_another_programs_reply(
    addr: SocketAddr,
    ticket: GatewayToken,
) -> (RpcClient, String, String) {
    let target = resolve_loopback_target(&format!("ws://{addr}/api/ws")).expect("target");
    let (client, _, _) = RpcClient::connect(&target, Some(&ticket), RpcConfig::default())
        .await
        .expect("another program connects");
    let made = json!({ "request_id": "another-program-00000001", "source": "cli" });
    let made: Value = client
        .request("session.create", made)
        .await
        .expect("a chat");
    let session_id = made["session_id"].as_str().expect("its id").to_owned();
    let prompt = json!({ "session_id": session_id, "text": "Theirs", "submission_id": "theirs-1" });
    let receipt: Value = client
        .request("prompt.submit", prompt)
        .await
        .expect("a reply starts");
    let admission_id = receipt["admission_id"].as_str().expect("its admission");
    (client, session_id, admission_id.to_owned())
}

#[test]
fn a_message_sent_during_another_programs_reply_waits_and_names_its_own_reply() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let model = Model::serve(home.path(), false);
    let _gateway = start_shared_gateway(&engine, home.path());
    let (app, webview, _) = open_attached_window(home.path());
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let (addr, ticket) = attach::resolve(home.path()).expect("the shared gateway");
    let (other, session_id, theirs) = runtime.block_on(start_another_programs_reply(addr, ticket));

    let events = watch_stream(&app);
    let chat = json!({ "sessionId": session_id });
    let open: SessionHistory = invoke(&webview, "load_session_history", chat.clone());
    assert!(open.running, "{open:?}");
    let body = json!({ "sessionId": session_id, "text": PROMPT });
    let ack: SendMessageAck = invoke(&webview, "send_message", body);
    assert_eq!(ack.status, "queued");
    let mine = ack.admission_id.expect("an admission");

    let reopened: SessionHistory = invoke(&webview, "load_session_history", chat);
    let last = reopened.messages.last().expect("the waiting message");
    assert_eq!(
        (
            last.content.as_str(),
            last.status,
            last.admission_id.as_ref()
        ),
        (PROMPT, MessageStatus::Queued, Some(&mine))
    );
    assert_eq!(last.id, format!("user-{}", ack.submission_id));

    model.release();
    wait_for_reply(&events, &theirs);
    model.release();
    let reply = wait_for_reply(&events, &mine);
    assert_eq!(reply, (ANSWER.to_owned(), true));
    other.close();
    owned::shutdown(app.handle());
}

/// The smallest PNG.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// How many images the gateway kept with each message of the person.
fn images_kept(webview: &WebviewWindow<MockRuntime>, chat: &Value) -> Vec<usize> {
    let body = json!({ "sessionId": chat });
    let history: SessionHistory = invoke(webview, "load_session_history", body);
    let messages = history.messages.iter();
    messages
        .filter(|msg| msg.role == MessageRole::User)
        .map(|msg| msg.content.matches("[Image attached at: ").count())
        .collect()
}

#[test]
fn an_image_goes_with_its_own_message_and_a_refused_one_sends_nothing() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let model = Model::serve(home.path(), false);
    let settings = home.path().join("config.yaml");
    let mut text = std::fs::read_to_string(&settings).expect("the settings");
    text.push_str("agent:\n  image_input_mode: native\n");
    std::fs::write(&settings, text).expect("write the settings");
    // Nothing here has to wait, so that a request for a chat's title takes no reply's turn.
    (0..8).for_each(|_| model.release());
    let (app, webview, _) = open_owned_window(&engine, home.path());
    let events = watch_stream(&app);
    let send = |chat: &Value, images: &[&str]| {
        let body = json!({ "sessionId": chat, "text": PROMPT, "images": images });
        let ack: SendMessageAck = invoke(&webview, "send_message", body);
        let admission = ack.admission_id.expect("the message goes now");
        assert_eq!(wait_for_reply(&events, &admission).0, ANSWER);
        json!(ack.session_id)
    };
    let chat = send(&Value::Null, &[PNG, PNG]);
    let body = json!({ "sessionId": chat, "text": PROMPT, "images": [PNG, "bm90IGFuIGltYWdl"] });
    let refused = invoke_raw(&webview, "send_message", body).expect_err("not an image");
    let refused = refused.as_str().expect("a reason");
    assert!(refused.contains("image 2 is not a PNG"), "{refused}");
    send(&chat, &[]);

    assert_eq!(images_kept(&webview, &chat), [2, 0]);
    assert_eq!(model.images(), [2]);
    let left = std::fs::read_dir(home.path().join("images")).expect("the images");
    assert_eq!(left.count(), 2, "the refused message left its image behind");
    owned::shutdown(app.handle());
}
