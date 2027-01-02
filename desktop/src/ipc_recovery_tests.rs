// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Interrupted-turn recovery through IPC: a turn is recorded before `prompt.submit`, retired when
//! it completes, and on reconnect only reported, never sent again.

use std::fs;
use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use serde_json::json;
use tauri::Manager;
use tempfile::TempDir;

use crate::recovery::RecoveryView;
use crate::recovery::TurnLedger;
use crate::rpc::GatewayNotification;
use crate::rpc::RpcEvent;
use crate::rpc::TOKEN_FILE_NAME;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::sessions::CancelTurnAck;
use crate::sessions::ConnectOutcome;
use crate::sessions::MessageStatus;
use crate::sessions::SendMessageAck;
use crate::sessions::SessionHistory;
use crate::sessions::StreamAccumulator;
use crate::state::AppState;

use super::forward_rpc_event;
use super::tests::build_mock_webview;
use super::tests::invoke_ok;
use super::tests::invoke_raw;

#[path = "ipc_unanswered_tests.rs"]
mod unanswered;

pub(super) const SHARED_RECORD: &str = "desktop-detached.json";
const OWNED_RECORD: &str = "desktop-interrupted.json";
pub(super) const SEEDED_SESSION: &str = "20261218_100000_cedar01";

pub(super) fn write_record(home: &Path, session_id: &str) {
    write_record_to(&home.join(SHARED_RECORD), session_id);
}

fn write_record_to(path: &Path, session_id: &str) {
    let home = path.parent().expect("a file in the profile home");
    let record = json!({
        "profile": home.to_string_lossy(),
        "session_id": session_id,
        "submission_id": "desktop-sub-old-00000001",
        "gateway_epoch": "epoch-mock-1",
    });
    fs::write(path, record.to_string()).expect("write record");
}

pub(super) fn wait_until_absent(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while path.exists() {
        assert!(Instant::now() < deadline, "record was never retired");
        std::thread::sleep(Duration::from_millis(15));
    }
}

pub(super) fn attached_app(
    home: &Path,
    server: &BlockingMockGateway,
) -> tauri::WebviewWindow<tauri::test::MockRuntime> {
    build_mock_webview(AppState::with_home(
        true,
        false,
        Some(server.url.clone()),
        Some(home.to_path_buf()),
    ))
}

pub(super) fn notice(webview: &tauri::WebviewWindow<tauri::test::MockRuntime>) -> RecoveryView {
    invoke_ok(webview, "recovery_notice", json!({}))
}

fn dismiss(webview: &tauri::WebviewWindow<tauri::test::MockRuntime>) -> RecoveryView {
    invoke_ok(webview, "dismiss_recovery", json!({}))
}

fn notification(kind: &str, id: &str) -> GatewayNotification {
    GatewayNotification {
        kind: kind.to_owned(),
        session_id: Some(SEEDED_SESSION.to_owned()),
        seq: None,
        replay_epoch: None,
        admission_id: Some(id.to_owned()),
        payload: json!({ "text": "reply" }),
    }
}

#[test]
fn only_the_current_connection_can_start_or_finish_a_recorded_turn() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    invoke_raw(&webview, "connect_gateway", json!({})).expect("reconnects");

    let app = webview.app_handle();
    app.state::<TurnLedger>()
        .begin(
            &app.state::<AppState>(),
            SEEDED_SESSION,
            "desktop-sub-live-00000002",
            Some("epoch-mock-1"),
        )
        .expect("record the new turn");
    app.state::<TurnLedger>().settle_submit(
        "desktop-sub-live-00000002",
        &Ok(json!({ "status": "queued", "admission_id": "current" })),
    );
    let stop_names = || app.state::<TurnLedger>().stop_target(SEEDED_SESSION);
    let note = |kind| RpcEvent::Notification(notification(kind, "current"));
    tauri::async_runtime::block_on(async {
        let mut stream = StreamAccumulator::default();
        forward_rpc_event(app, 1, &mut stream, note("message.start")).await;
        assert_eq!(stop_names(), None, "the previous connection started it");
        forward_rpc_event(app, 1, &mut stream, note("message.complete")).await;
        assert!(
            path.exists(),
            "the previous connection retired the new turn"
        );
        forward_rpc_event(app, 2, &mut stream, note("message.start")).await;
        assert_eq!(stop_names().as_deref(), Some("desktop-sub-live-00000002"));
        forward_rpc_event(app, 2, &mut stream, note("message.delta")).await;
        assert!(path.exists(), "a partial reply retired the turn");
        forward_rpc_event(app, 2, &mut stream, note("message.complete")).await;
        assert!(
            !path.exists(),
            "the current completion must retire the turn"
        );
    });
}

#[test]
fn a_recorded_turn_promises_no_end_whilst_the_gateway_is_away() {
    let home = TempDir::new().expect("tempdir");
    let state = AppState::with_home(false, false, None, Some(home.path().to_path_buf()));
    let webview = build_mock_webview(state);
    let app = webview.app_handle();
    let state = app.state::<AppState>();
    app.state::<TurnLedger>()
        .begin(&state, SEEDED_SESSION, "desktop-sub-1", Some("e"))
        .expect("records");
    for (gateway, line) in [
        (
            "connected",
            "A message that you send now waits until the previous reply finishes.",
        ),
        (
            "stopped",
            "The app will check the previous reply when it connects again.",
        ),
    ] {
        state.update_owned_status(gateway, None, None);
        assert_eq!(notice(&webview).lines, [line]);
        assert_eq!(dismiss(&webview).lines, [line]);
    }
}

#[test]
fn a_sent_turn_is_recorded_before_submit_and_retired_when_it_completes() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    let faults = MockFaults {
        record_at: Some(Box::leak(path.clone().into_boxed_path())),
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, false);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    assert_eq!(
        notice(&webview),
        RecoveryView::default(),
        "nothing was recorded"
    );

    let sent: SendMessageAck = invoke_ok(
        &webview,
        "send_message",
        json!({ "sessionId": null, "text": "private prompt text" }),
    );
    assert_eq!(sent.status, "started");
    wait_until_absent(&path);
    let again: SendMessageAck = invoke_ok(
        &webview,
        "send_message",
        json!({ "sessionId": sent.session_id, "text": "next" }),
    );
    assert_eq!(again.status, "started");
    wait_until_absent(&path);
}

#[test]
fn a_stopped_turn_retires_its_record_so_the_next_message_is_sent() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    let faults = MockFaults::default();
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, false);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let send = |chat: Option<&str>, text: &str| -> SendMessageAck {
        let args = json!({ "sessionId": chat, "text": text });
        invoke_ok(&webview, "send_message", args)
    };

    let held = send(None, "__hold__");
    assert!(path.exists(), "the turn is still running");
    let waits = send(Some(&held.session_id), "next");
    assert_eq!(waits.status, "held", "the page keeps it for later");
    for chat in [None, Some(SEEDED_SESSION)] {
        let other = send(chat, "in another chat");
        assert_eq!(other.status, "held_elsewhere", "{chat:?} waits");
        assert_ne!(other.session_id, held.session_id);
        assert!(chat.is_none_or(|id| id == other.session_id));
    }
    let stopped: CancelTurnAck = invoke_ok(
        &webview,
        "cancel_turn",
        json!({ "sessionId": held.session_id }),
    );
    assert!(stopped.cancelled);
    let named = json!({ "session_id": held.session_id, "submission_id": held.submission_id });
    assert_eq!(
        server.key_calls(),
        [("session.interrupt".to_owned(), named)],
        "a late Stop must not end the next turn"
    );
    wait_until_absent(&path);
    assert_eq!(
        notice(&webview),
        RecoveryView::default(),
        "a turn the user stopped needs no recovery notice"
    );
    let next = send(Some(&held.session_id), "next");
    assert_eq!(next.status, "started");
    wait_until_absent(&path);
}

#[test]
fn a_turn_left_under_the_other_kind_of_gateway_is_reported_too() {
    for (attach, left_as) in [(true, OWNED_RECORD), (false, SHARED_RECORD)] {
        let home = TempDir::new().expect("tempdir");
        let path = home.path().join(left_as);
        write_record_to(&path, "s-gone");
        let server =
            BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
        let webview = build_mock_webview(AppState::with_home(
            attach,
            false,
            Some(server.url.clone()),
            Some(home.path().to_path_buf()),
        ));

        invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
        let view = notice(&webview);
        assert!(view.dismissible, "{left_as} was not read: {view:?}");
        assert!(view.lines[0].contains("could not tell whether"), "{view:?}");
        let message = json!({ "sessionId": null, "text": "hello" });
        let blocked = invoke_raw(&webview, "send_message", message)
            .expect_err("nothing is sent over an unknown turn");
        assert!(blocked.to_string().contains("previous reply"), "{blocked}");
        assert_eq!(dismiss(&webview), RecoveryView::default());
        assert!(!path.exists(), "{left_as} stays after it was dismissed");
    }
}

#[test]
fn reopening_reports_an_unknown_turn_and_blocks_sending_until_dismissed() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    write_record(home.path(), "s-gone");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let webview = attached_app(home.path(), &server);

    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let view = notice(&webview);
    assert!(
        view.lines[0].contains("could not tell whether your last message arrived")
            && view.dismissible
    );
    let blocked = invoke_raw(
        &webview,
        "send_message",
        json!({ "sessionId": null, "text": "hello" }),
    )
    .expect_err("nothing is sent over an unknown turn");
    assert!(blocked.to_string().contains("previous reply"), "{blocked}");
    assert!(path.exists());

    assert_eq!(dismiss(&webview), RecoveryView::default());
    assert!(!path.exists());

    fs::write(&path, "{ corrupt").expect("corrupt record");
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    assert!(notice(&webview).dismissible, "a corrupt record is reported");
    assert_eq!(dismiss(&webview), RecoveryView::default());
    assert!(!path.exists());

    let sent: SendMessageAck = invoke_ok(
        &webview,
        "send_message",
        json!({ "sessionId": null, "text": "hello" }),
    );
    assert_eq!(sent.status, "started");
}

#[test]
fn an_unconfirmed_turn_is_kept_for_the_next_connect_and_names_its_record() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    write_record(home.path(), SEEDED_SESSION);
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);

    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let view = notice(&webview);
    assert!(view.lines[0].contains("Could not check the previous chat") && !view.dismissible);
    let named = view.lines.last().expect("the record's line");
    assert!(named.ends_with(&path.display().to_string()), "{named}");
    let after = dismiss(&webview);
    assert!(
        after
            .lines
            .last()
            .expect("why")
            .contains("Could not check the previous reply")
    );
    assert!(path.exists(), "the next connect asks again");
    let history: SessionHistory = invoke_ok(
        &webview,
        "load_session_history",
        json!({ "sessionId": SEEDED_SESSION }),
    );
    assert_eq!(history.messages.len(), 2, "the turn was never sent again");
    assert!(json!(history).get("recovered_admission_id").is_none());

    fs::remove_file(&path).expect("remove record");
    fs::create_dir(&path).expect("a folder in the record's place");
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    assert!(notice(&webview).lines[0].contains("Could not check the previous reply"));
    dismiss(&webview);
    assert!(path.is_dir(), "an unreadable record is never removed");

    let moved = move_file(&webview);
    assert!(!path.exists() && moved.dismissible, "{moved:?}");
    assert!(moved.lines[0].contains("You can send messages again"));
    assert_eq!(dismiss(&webview), RecoveryView::default());
    let sent: SendMessageAck = invoke_ok(
        &webview,
        "send_message",
        json!({ "sessionId": SEEDED_SESSION, "text": "hello" }),
    );
    assert_eq!(sent.status, "started");
}

fn move_file(webview: &tauri::WebviewWindow<tauri::test::MockRuntime>) -> RecoveryView {
    invoke_ok(webview, "move_recovery_file", json!({}))
}

fn answering(submitted: &'static str) -> BlockingMockGateway {
    let faults = MockFaults {
        submitted: Some(submitted),
        ..MockFaults::default()
    };
    BlockingMockGateway::start(None, SetupMode::Ready, faults, true)
}

/// Records a message that is being answered, then damages its file.
fn damage_a_live_record(webview: &tauri::WebviewWindow<tauri::test::MockRuntime>, path: &Path) {
    let id = "desktop-sub-live-00000002";
    let state = webview.state::<AppState>();
    webview
        .state::<TurnLedger>()
        .begin(&state, SEEDED_SESSION, id, Some("epoch-mock-1"))
        .expect("records");
    fs::write(path, "{ corrupt").expect("damaged");
}

#[test]
fn a_damaged_record_stays_when_the_gateway_cannot_say_whether_its_reply_runs() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    damage_a_live_record(&webview, &path);

    invoke_raw(&webview, "connect_gateway", json!({})).expect("reconnects");
    let view = notice(&webview);
    assert!(view.lines[0].contains("Could not check the previous chat"));
    assert!(!view.dismissible && !view.movable, "it may run: {view:?}");
    assert_eq!(fs::read(&path).expect("stays"), b"{ corrupt");
}

#[test]
fn a_damaged_record_is_let_go_only_once_its_reply_has_ended() {
    for (submitted, runs) in [("started", true), ("completed", false)] {
        let home = TempDir::new().expect("tempdir");
        let path = home.path().join(SHARED_RECORD);
        let server = answering(submitted);
        let webview = attached_app(home.path(), &server);
        invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
        let ledger = webview.state::<TurnLedger>();
        damage_a_live_record(&webview, &path);

        invoke_raw(&webview, "connect_gateway", json!({})).expect("reconnects");
        let view = notice(&webview);
        assert_eq!(view.dismissible, !runs, "{submitted}: {view:?}");
        assert!(!view.movable, "{submitted}: {view:?}");
        if runs {
            ledger.complete(&notification("message.complete", "adm-1"));
            assert!(notice(&webview).movable, "the reply has ended");
            assert!(move_file(&webview).dismissible, "the file can be read");
        }
        assert_eq!(dismiss(&webview), RecoveryView::default());
        assert!(!path.exists());
    }
}

#[test]
fn a_record_that_can_be_read_by_now_is_checked_with_the_gateway() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    fs::create_dir(&path).expect("a folder in the record's place");
    let server = answering("started");
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    assert!(notice(&webview).movable);
    fs::remove_dir(&path).expect("remove");
    write_record(home.path(), SEEDED_SESSION);

    let view = move_file(&webview);
    assert!(path.exists() && !view.movable, "{view:?}");
    assert!(!view.dismissible, "its reply still runs: {view:?}");
    let target = webview.state::<TurnLedger>().stop_target(SEEDED_SESSION);
    assert!(target.is_some(), "Stop names the reply that it rejoined");
}

#[test]
fn a_record_that_can_be_read_by_now_stays_without_a_connection() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    fs::create_dir(&path).expect("a folder in the record's place");
    let server = answering("started");
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    fs::remove_dir(&path).expect("remove");
    write_record(home.path(), SEEDED_SESSION);
    let state = webview.state::<AppState>();
    assert!(tauri::async_runtime::block_on(
        state.close_client_for_generation(1)
    ));

    let view = move_file(&webview);
    let why = view.lines.last().expect("why");
    assert!(why.contains("Reconnect to check again"), "{view:?}");
    assert!(path.exists() && !view.dismissible, "{view:?}");
}

#[test]
fn stop_names_a_rejoined_message_only_once_it_is_being_answered() {
    for (submitted, named) in [("started", true), ("queued", false)] {
        let home = TempDir::new().expect("tempdir");
        let path = home.path().join(SHARED_RECORD);
        write_record(home.path(), SEEDED_SESSION);
        let server = answering(submitted);
        let webview = attached_app(home.path(), &server);
        let ledger = webview.state::<TurnLedger>();
        // The second connection finds the same message with a file that it cannot read.
        for file in ["whole", "damaged"] {
            let connected: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
            let chat = connected.active_session.expect("recovered chat");
            assert_eq!(chat.recovered_admission_id.as_deref(), Some("adm-1"));
            let target = ledger.stop_target(SEEDED_SESSION);
            assert_eq!(target.is_some(), named, "{submitted}, {file}");
            fs::write(&path, "{ corrupt").expect("damaged");
        }
    }
}

#[test]
fn a_reply_that_this_apps_message_waits_behind_shows_from_its_start() {
    let home = TempDir::new().expect("tempdir");
    write_record(home.path(), SEEDED_SESSION);
    let faults = MockFaults {
        submitted: Some("queued"),
        replying: true,
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    let connected: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    let chat = connected.active_session.expect("the recovered chat");
    let rows = chat.messages.iter().rev().take(2);
    let rows: Vec<_> = rows.map(|row| (row.content.as_str(), row.status)).collect();
    assert_eq!(
        rows,
        [
            ("hello", MessageStatus::Queued),
            ("**One** two", MessageStatus::Streaming),
        ]
    );

    let ledger = webview.state::<TurnLedger>();
    let mut earlier = notification("message.complete", "adm-9");
    earlier.payload = json!({"status": "error"});
    ledger.complete(&earlier);
    assert!(home.path().join(SHARED_RECORD).exists());
    ledger.started(&notification("message.start", "adm-1"));
    ledger.complete(&notification("message.complete", "adm-1"));
    assert!(!home.path().join(SHARED_RECORD).exists());
    assert_eq!(chat.recovered_admission_id.as_deref(), Some("adm-1"));
}

#[test]
fn a_shared_token_connection_never_sends_over_a_held_record() {
    let home = TempDir::new().expect("tempdir");
    let token = "0123456789abcdef0123456789abcdef";
    fs::write(home.path().join(TOKEN_FILE_NAME), token).expect("write token file");
    fs::write(home.path().join(SHARED_RECORD), "{ corrupt").expect("corrupt record");
    let server = BlockingMockGateway::start_with_behavior(
        MockBehavior::SharedToken,
        Some(token.to_owned()),
        SetupMode::Ready,
        MockFaults::default(),
        true,
    );
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let hello = json!({ "sessionId": SEEDED_SESSION, "text": "hello" });
    let blocked = invoke_raw(&webview, "send_message", hello.clone())
        .expect_err("nothing is sent over a held record");
    assert!(blocked.to_string().contains("previous reply"), "{blocked}");

    assert_eq!(dismiss(&webview), RecoveryView::default());
    assert!(!home.path().join(SHARED_RECORD).exists());
    let sent: SendMessageAck = invoke_ok(&webview, "send_message", hello);
    assert_eq!(sent.status, "streaming");
}
