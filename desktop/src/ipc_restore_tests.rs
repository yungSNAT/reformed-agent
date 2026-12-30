// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The chat the app opens on through IPC: a recovered turn's chat first, then the last one chosen.

use std::fs;

use serde_json::json;
use tauri::Manager;
use tempfile::TempDir;

use crate::recovery::TurnLedger;
use crate::rpc::GatewayNotification;
use crate::rpc::TOKEN_FILE_NAME;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::sessions::ConnectOutcome;
use crate::sessions::SendMessageAck;
use crate::sessions::SessionHistory;
use crate::sessions::SessionListPage;
use crate::sessions::parse_session_history;
use crate::state::AppState;

use super::connect::load_latest_session;
use super::recovery_tests::SEEDED_SESSION;
use super::recovery_tests::SHARED_RECORD;
use super::recovery_tests::attached_app;
use super::recovery_tests::notice;
use super::recovery_tests::wait_until_absent;
use super::recovery_tests::write_record;
use super::tests::invoke_ok;
use super::tests::invoke_raw;

#[test]
fn reopening_prefers_the_selected_chat_and_falls_back_when_it_is_gone() {
    let home = TempDir::new().expect("profile directory");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connect to seeded gateway");
    let sent: SendMessageAck = invoke_ok(
        &webview,
        "send_message",
        json!({ "sessionId": null, "text": "remember this chat" }),
    );
    wait_until_absent(&home.path().join(SHARED_RECORD));
    let reopen = |server: &BlockingMockGateway| {
        let app = attached_app(home.path(), server);
        let result: ConnectOutcome = invoke_ok(&app, "connect_gateway", json!({}));
        assert_eq!(result.sessions[0].id, SEEDED_SESSION);
        let chat = result.active_session.expect("reopened chat");
        let restored: Option<SessionHistory> = invoke_ok(&app, "restore_session", json!({}));
        assert_eq!(restored.as_ref(), Some(&chat));
        chat
    };
    let restored = reopen(&server);
    assert_eq!(restored.session_id, sent.session_id);
    assert_eq!(restored.messages.len(), 2);
    assert_eq!(restored.messages[0].content, "remember this chat");

    let select = |id: &str| {
        let _: SessionHistory =
            invoke_ok(&webview, "load_session_history", json!({ "sessionId": id }));
    };
    select(SEEDED_SESSION);
    assert_eq!(reopen(&server).session_id, SEEDED_SESSION);
    select(&sent.session_id);
    let fresh = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    assert_eq!(reopen(&fresh).session_id, SEEDED_SESSION);
    assert_eq!(
        reopen(&server).session_id,
        sent.session_id,
        "fallback must not replace the selection"
    );
}

#[test]
fn a_message_that_waited_does_not_choose_the_chat_that_reopens() {
    let home = TempDir::new().expect("profile directory");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let window = attached_app(home.path(), &server);
    invoke_raw(&window, "connect_gateway", json!({})).expect("connect to seeded gateway");
    let send = |body| -> String {
        let sent: SendMessageAck = invoke_ok(&window, "send_message", body);
        assert_eq!(sent.status, "started");
        wait_until_absent(&home.path().join(SHARED_RECORD));
        sent.session_id
    };
    let earlier = send(json!({ "sessionId": null, "text": "first" }));
    let _: SessionHistory = invoke_ok(
        &window,
        "load_session_history",
        json!({ "sessionId": SEEDED_SESSION }),
    );
    let remembered = || TurnLedger::last_session(Some(home.path()));
    send(json!({ "sessionId": earlier, "text": "next", "waited": true }));
    assert_eq!(remembered().as_deref(), Some(SEEDED_SESSION));
    send(json!({ "sessionId": earlier, "text": "typed" }));
    assert_eq!(remembered(), Some(earlier));
}

fn with_recovered_chat(check: impl FnOnce(&tauri::WebviewWindow<tauri::test::MockRuntime>, &str)) {
    let home = TempDir::new().expect("profile directory");
    let faults = MockFaults {
        submitted: Some("started"),
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let app = attached_app(home.path(), &server);
    invoke_raw(&app, "connect_gateway", json!({})).expect("first connection");
    let sent: SendMessageAck = invoke_ok(
        &app,
        "send_message",
        json!({"sessionId": null, "text": "another chat"}),
    );
    wait_until_absent(&home.path().join(SHARED_RECORD));
    let _: SessionHistory = invoke_ok(
        &app,
        "load_session_history",
        json!({"sessionId": SEEDED_SESSION}),
    );
    write_record(home.path(), &sent.session_id);
    let window = attached_app(home.path(), &server);
    let result: ConnectOutcome = invoke_ok(&window, "connect_gateway", json!({}));
    assert_eq!(
        result.active_session.expect("recovered turn").session_id,
        sent.session_id
    );
    let before = notice(&window);
    let restored: SessionHistory = invoke_ok(&window, "restore_session", json!({}));
    assert_eq!(restored.session_id, sent.session_id);
    assert_eq!(notice(&window), before);
    assert_eq!(
        TurnLedger::last_session(Some(home.path())).as_deref(),
        Some(SEEDED_SESSION)
    );
    check(&window, &sent.session_id);
}

fn restored_id(window: &tauri::WebviewWindow<tauri::test::MockRuntime>) -> String {
    let chat: SessionHistory = invoke_ok(window, "restore_session", json!({}));
    chat.session_id
}

#[test]
fn a_recovered_turn_beats_the_saved_chat_until_another_chat_opens() {
    with_recovered_chat(|window, recovered| {
        invoke_raw(
            window,
            "load_session_history",
            json!({"sessionId": "missing"}),
        )
        .expect_err("unavailable chat");
        assert_eq!(restored_id(window), recovered);
        let opened: SessionHistory = invoke_ok(
            window,
            "load_session_history",
            json!({"sessionId": SEEDED_SESSION}),
        );
        assert_eq!(opened.session_id, SEEDED_SESSION);
        assert_eq!(restored_id(window), SEEDED_SESSION);
    });
}

#[test]
fn a_late_success_after_a_failed_selection_keeps_the_recovered_chat() {
    with_recovered_chat(|window, recovered| {
        let state = window.state::<AppState>();
        let ledger = window.state::<TurnLedger>();
        let client = tauri::async_runtime::block_on(state.active_client()).expect("connected");
        let earlier = ledger.start_selection();
        invoke_raw(
            window,
            "load_session_history",
            json!({"sessionId": "missing"}),
        )
        .expect_err("the newer choice failed");
        ledger.confirm_selection(&state, &client, earlier, SEEDED_SESSION);
        assert_eq!(restored_id(window), recovered);
    });
}

#[test]
fn a_confirmed_send_supersedes_the_recovered_chat_on_the_same_connection() {
    with_recovered_chat(|window, recovered| {
        window.state::<TurnLedger>().complete(&GatewayNotification {
            kind: "message.complete".to_owned(),
            session_id: Some(recovered.to_owned()),
            seq: None,
            replay_epoch: None,
            admission_id: Some("adm-1".to_owned()),
            payload: json!({"text": "reply"}),
        });
        invoke_raw(
            window,
            "send_message",
            json!({"sessionId": SEEDED_SESSION, "text": "__fail_submit__"}),
        )
        .expect_err("busy session");
        assert_eq!(restored_id(window), recovered);
        let sent: SendMessageAck = invoke_ok(
            window,
            "send_message",
            json!({"sessionId": null, "text": "fresh chat"}),
        );
        assert_eq!(sent.status, "started");
        assert_ne!(sent.session_id, recovered);
        assert_eq!(restored_id(window), sent.session_id);
    });
}

#[test]
fn restore_session_returns_null_for_an_empty_profile_and_reports_disconnection() {
    let home = TempDir::new().expect("profile directory");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let app = attached_app(home.path(), &server);
    let error = invoke_raw(&app, "restore_session", json!({})).expect_err("closed connection");
    let load = invoke_raw(
        &app,
        "load_session_history",
        json!({"sessionId": SEEDED_SESSION}),
    )
    .expect_err("closed connection");
    assert_eq!(error, load);
    invoke_raw(&app, "connect_gateway", json!({})).expect("connect to empty gateway");
    let restored: Option<SessionHistory> = invoke_ok(&app, "restore_session", json!({}));
    assert!(restored.is_none());
}

#[test]
fn a_chat_that_comes_without_its_messages_is_not_opened() {
    let home = TempDir::new().expect("profile directory");
    let faults = MockFaults {
        no_messages_on_resume: true,
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let app = attached_app(home.path(), &server);
    let opened: ConnectOutcome = invoke_ok(&app, "connect_gateway", json!({}));
    assert_eq!(opened.sessions[0].id, SEEDED_SESSION);
    assert!(opened.active_session.is_none());
}

#[test]
fn an_older_gateway_is_asked_only_for_a_chat_that_it_lists() {
    let home = TempDir::new().expect("profile directory");
    let token = "0123456789abcdef0123456789abcdef";
    fs::write(home.path().join(TOKEN_FILE_NAME), token).expect("write token file");
    let start = |faults, seeded| {
        BlockingMockGateway::start_with_behavior(
            MockBehavior::SharedToken,
            Some(token.to_owned()),
            SetupMode::Ready,
            faults,
            seeded,
        )
    };
    let open = |server: &BlockingMockGateway| {
        let app = attached_app(home.path(), server);
        let opened: ConnectOutcome = invoke_ok(&app, "connect_gateway", json!({}));
        (app, opened.active_session.map(|chat| chat.session_id))
    };
    let server = start(MockFaults::default(), true);
    let (app, newest) = open(&server);
    assert_eq!(newest.as_deref(), Some(SEEDED_SESSION));
    let sent: SendMessageAck = invoke_ok(
        &app,
        "send_message",
        json!({"sessionId": null, "text": "another chat"}),
    );
    wait_until_absent(&home.path().join(SHARED_RECORD));
    let (app, saved) = open(&server);
    assert_eq!(saved.as_ref(), Some(&sent.session_id));
    // It could open the saved chat, but its list has only another one.
    let mut page: SessionListPage = invoke_ok(&app, "list_sessions", json!({}));
    page.sessions.retain(|chat| chat.id != sent.session_id);
    let state = app.state::<AppState>();
    let chat = tauri::async_runtime::block_on(async {
        let client = state.active_client().await?;
        load_latest_session(&state, &client, &page.sessions).await
    });
    let chat = chat.expect("connected").expect("the chat that it lists");
    assert_eq!(chat.session_id, SEEDED_SESSION);

    // This gateway lists no chats, and it closes the connection if it is asked for one.
    let faults = MockFaults {
        drop_on_resume: true,
        ..MockFaults::default()
    };
    assert_eq!(open(&start(faults, false)).1, None);
}

#[test]
fn only_the_started_prompt_with_a_matching_history_row_is_already_visible() {
    let mut snapshot = json!({
        "messages": [{"id": 1, "role": "user", "content": "again"}],
        "pending": [
            {"status": "started", "input_id": "second", "text": "again", "prompt_message_id": 2},
            {"status": "queued", "input_id": "third", "text": "again", "prompt_message_id": 2}
        ]
    });
    let before = parse_session_history("s", snapshot.clone()).expect("pending history");
    assert_eq!(before.messages.len(), 3);
    assert_eq!(before.messages[1].id, "user-second");
    snapshot["messages"]
        .as_array_mut()
        .expect("message list")
        .push(json!({"id": 2, "role": "user", "content": "again"}));
    let after = parse_session_history("s", snapshot).expect("saved history");
    assert_eq!(after.messages.len(), 3);
    assert_eq!(after.messages[1].id, "msg-1");
    assert_eq!(after.messages[2].id, "user-third");
}

#[test]
fn the_history_of_another_chat_is_not_opened() {
    let other = json!({"session_id":"other", "messages":[]});
    assert!(parse_session_history("selected", other).is_err());
}

#[test]
fn opening_a_chat_asks_for_the_start_of_its_reply() {
    let home = TempDir::new().expect("profile directory");
    let faults = MockFaults {
        replying: true,
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    let connected: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    let chosen: SessionHistory = invoke_ok(
        &webview,
        "load_session_history",
        json!({ "sessionId": SEEDED_SESSION }),
    );
    for chat in [connected.active_session.expect("a chat"), chosen] {
        let reply = chat.messages.last().expect("a reply");
        assert_eq!(
            (reply.id.as_str(), reply.content.as_str()),
            ("adm-9", "**One** two")
        );
    }
    let state = webview.state::<AppState>();
    let client = tauri::async_runtime::block_on(state.active_client()).expect("connected");
    let start = client.replies_so_far().finish("adm-9", None);
    assert_eq!(start, "**One** two", "the stream gets it");
}

#[test]
fn a_reply_that_ends_whilst_its_chat_opens_does_not_show_twice() {
    let home = TempDir::new().expect("profile directory");
    let faults = MockFaults {
        replying: true,
        reply_ends: true,
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    let connected: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    let chat = connected.active_session.expect("a chat");
    assert!(chat.running, "the end of the reply is still on its way");
    assert!(chat.messages.iter().all(|row| row.id != "adm-9"));
}
