// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Connecting to a gateway whilst a chat is running.

use std::fs;
use std::future::pending;

use serde_json::json;
use tauri::Manager;
use tempfile::TempDir;
use tokio::sync::mpsc;

use crate::gateway::GatewayStatus;
use crate::ipc::recovery_tests::SEEDED_SESSION;
use crate::ipc::recovery_tests::SHARED_RECORD;
use crate::ipc::recovery_tests::attached_app;
use crate::ipc::recovery_tests::wait_until_absent;
use crate::ipc::recovery_tests::write_record;
use crate::ipc::tests::invoke_ok;
use crate::ipc::tests::invoke_raw;
use crate::ipc::tests::listen_stream;
use crate::ipc::tests::wait_for_events;
use crate::recovery::TurnLedger;
use crate::rpc;
use crate::rpc::RpcEvent;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::sessions::CancelTurnAck;
use crate::sessions::ConnectOutcome;
use crate::sessions::SendMessageAck;
use crate::sessions::SessionHistory;
use crate::sessions::SessionListPage;
use crate::sessions::StreamEvent;
use crate::state::AppState;

use super::connect_gateway_core;
use super::hydrate_with_events;

#[tokio::test]
async fn a_closed_or_overloaded_gateway_cannot_take_over() {
    let (sender, mut events) = mpsc::channel(2);
    let note =
        serde_json::from_value(json!({"type": "message.delta", "payload": {"text": "part"}}))
            .expect("a notification");
    let room = size_of::<RpcEvent>() + serde_json::to_vec(&note).expect("JSON").len();
    let event = RpcEvent::Notification(note);
    sender.send(event.clone()).await.expect("first event");
    sender.send(event).await.expect("second event");
    let overflow = hydrate_with_events(pending(), &mut events, room).await;
    assert!(overflow.is_err_and(|err| err.contains("too many events")));
    assert!(events.is_empty());

    let reason = "lost the gateway".to_owned();
    sender
        .send(RpcEvent::Disconnected {
            reason: reason.clone(),
        })
        .await
        .expect("disconnect");
    let lost = hydrate_with_events(pending(), &mut events, room).await;
    assert!(lost.is_err_and(|err| err == reason));
    drop(sender);
    let closed = hydrate_with_events(pending(), &mut events, room).await;
    assert!(closed.is_err_and(|err| err == rpc::RpcError::Closed.to_string()));
}

#[test]
fn a_disconnect_during_the_prefix_request_keeps_the_previous_gateway() {
    let home = TempDir::new().expect("profile directory");
    let first = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &first);
    let original: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    let captured = listen_stream(&webview);
    let faults = MockFaults {
        replying: true,
        events_before_resume: 1,
        drop_before_prefix: true,
        ..MockFaults::default()
    };
    let candidate = BlockingMockGateway::start(None, SetupMode::Unconfigured, faults, true);

    let switched = invoke_raw(&webview, "connect_gateway", json!({"url": candidate.url}));
    assert!(switched.is_err(), "accepted a disconnected gateway");
    let still_connected: GatewayStatus = invoke_ok(&webview, "gateway_status", json!({}));
    assert_eq!(still_connected, original.status);
    let page: SessionListPage = invoke_ok(&webview, "list_sessions", json!({}));
    assert_eq!(page.sessions, original.sessions);
    assert!(captured.lock().expect("events").is_empty());
}

#[test]
fn opening_a_running_chat_keeps_events_queued_ahead_of_its_reply() {
    let home = TempDir::new().expect("profile directory");
    let count = crate::rpc::RpcConfig::default().event_capacity + 1;
    let faults = MockFaults {
        replying: true,
        events_before_resume: count,
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    let captured = listen_stream(&webview);

    let opened: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    let chat = opened.active_session.expect("the running chat");
    let reply = chat.messages.last().expect("the reply so far");
    assert_eq!(reply.content, "**One** two");

    let events = wait_for_events(&captured, count);
    assert_eq!(events.len(), count);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(
            event,
            &StreamEvent::ApprovalClosed {
                session_id: chat.session_id.clone(),
                request_id: index.to_string(),
            }
        );
    }
}

#[test]
fn a_failed_reconnect_keeps_the_turn_running_on_the_original_gateway() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    let first = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let webview = attached_app(home.path(), &first);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let held: SendMessageAck = invoke_ok(&webview, "send_message", json!({"text": "__hold__"}));
    let ledger = webview.state::<TurnLedger>();
    let target = || ledger.stop_target(&held.session_id);
    assert_eq!(target().as_ref(), Some(&held.submission_id));

    let stale = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let ignored = tauri::async_runtime::block_on(connect_gateway_core(
        webview.app_handle().clone(),
        Some(stale.url.clone()),
        None,
        Some(u64::MAX),
    ));
    assert!(matches!(ignored, Ok(None)));
    assert_eq!(target().as_ref(), Some(&held.submission_id));

    for drop_on_resume in [false, true] {
        let faults = MockFaults {
            drop_on_resume,
            replying: true,
            drop_before_prefix: true,
            ..MockFaults::default()
        };
        let second = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
        let switched = invoke_raw(&webview, "connect_gateway", json!({"url": second.url}));
        assert!(switched.is_err(), "accepted a disconnected gateway");
        assert_eq!(target().as_ref(), Some(&held.submission_id));
    }

    let chat = json!({"sessionId": held.session_id});
    let stopped: CancelTurnAck = invoke_ok(&webview, "cancel_turn", chat);
    assert!(stopped.cancelled);
    wait_until_absent(&path);
    let message = json!({"sessionId": held.session_id, "text": "next"});
    let next: SendMessageAck = invoke_ok(&webview, "send_message", message);
    assert_eq!(next.status, "started");
    wait_until_absent(&path);
}

#[test]
fn reconnecting_after_another_window_clears_a_record_allows_the_next_message() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    fs::write(&path, "damaged").expect("fake record");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let webview = attached_app(home.path(), &server);

    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let message = json!({"text": "next"});
    let error = invoke_raw(&webview, "send_message", message.clone()).expect_err("record held");
    assert!(error.to_string().contains("previous reply"));

    fs::remove_file(&path).expect("another window dismissed the record");
    invoke_raw(&webview, "connect_gateway", json!({})).expect("reconnects");
    let next: SendMessageAck = invoke_ok(&webview, "send_message", message);
    assert_eq!(next.status, "started");
    wait_until_absent(&path);
}

#[test]
fn a_new_turn_survives_checks_made_before_its_record_was_written() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let ledger = webview.state::<TurnLedger>();
    let state = webview.state::<AppState>();
    let client = tauri::async_runtime::block_on(state.active_client()).expect("connected");
    let check = || {
        tauri::async_runtime::block_on(ledger.check_recovery(&state, &client))
            .expect("a profile to check")
    };

    let missing = check();
    fs::write(&path, "damaged").expect("fake record");
    let damaged = check();
    fs::remove_file(&path).expect("remove the fake record");
    let held: SendMessageAck = invoke_ok(&webview, "send_message", json!({"text": "__hold__"}));
    let recorded = fs::read(&path).expect("turn recorded");

    for stale in [missing, damaged] {
        assert!(ledger.apply_recovery(stale).is_none());
        assert_eq!(
            ledger.stop_target(&held.session_id).as_ref(),
            Some(&held.submission_id)
        );
        assert_eq!(fs::read(&path).expect("still present"), recorded);
    }
    let chat = json!({"sessionId": held.session_id});
    let stopped: CancelTurnAck = invoke_ok(&webview, "cancel_turn", chat);
    assert!(stopped.cancelled);
    wait_until_absent(&path);
}

#[test]
fn a_chat_whose_reply_ends_during_the_switch_still_opens() {
    let home = TempDir::new().expect("tempdir");
    write_record(home.path(), SEEDED_SESSION);
    let faults = MockFaults {
        submitted: Some("started"),
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    let state = webview.state::<AppState>();
    let app = webview.app_handle();
    let opened = tauri::async_runtime::block_on(async {
        let (url, client, _events, _) = super::dial_candidate(&state, None, None)
            .await
            .expect("dials");
        let mut hydrated = super::hydrate_candidate(app, &client).await.expect("asks");
        // The previous connection sees the reply end and clears the record.
        fs::remove_file(home.path().join(SHARED_RECORD)).expect("retired");
        super::commit_connected_client(app, &state, client, url, None, &mut hydrated)
            .await
            .expect("switches");
        hydrated.active_session
    });
    let chat = opened.expect("the window opens without a chat");
    assert_eq!(chat.session_id, SEEDED_SESSION);
    assert_eq!(chat.recovered_admission_id, None);
    assert!(webview.state::<TurnLedger>().view(true).lines.is_empty());
    assert!(!home.path().join(SHARED_RECORD).exists());
}

#[test]
fn a_missing_record_cannot_displace_a_reply_still_held_by_the_window() {
    let home = TempDir::new().expect("tempdir");
    write_record(home.path(), SEEDED_SESSION);
    let faults = MockFaults {
        submitted: Some("started"),
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connects");
    let state = webview.state::<AppState>();
    let ledger = webview.state::<TurnLedger>();
    let check = tauri::async_runtime::block_on(async {
        let client = state.active_client().await.expect("connected");
        ledger
            .check_recovery(&state, &client)
            .await
            .expect("record")
    });
    assert!(check.history.is_some());
    let target = ledger.stop_target(SEEDED_SESSION).expect("still running");
    fs::remove_file(home.path().join(SHARED_RECORD)).expect("record removed");
    assert!(ledger.apply_recovery(check).is_none());
    assert_eq!(ledger.stop_target(SEEDED_SESSION), Some(target));
}

#[test]
fn a_stale_damaged_record_is_not_held_after_removal_or_replacement() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    fs::write(&path, "not valid json").expect("damaged record");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);
    let state = webview.state::<AppState>();
    let ledger = webview.state::<TurnLedger>();

    let check = tauri::async_runtime::block_on(async {
        let (_, client, _, _) = super::dial_candidate(&state, None, None)
            .await
            .expect("dials");
        let pending = ledger
            .check_recovery(&state, &client)
            .await
            .expect("damaged");
        client.close();
        pending
    });
    fs::remove_file(&path).expect("cleared elsewhere");
    assert!(ledger.apply_recovery(check).is_none());
    assert!(ledger.view(true).lines.is_empty());

    fs::write(&path, "first damaged").expect("damaged again");
    let replaced = tauri::async_runtime::block_on(async {
        let (_, client, _, _) = super::dial_candidate(&state, None, None)
            .await
            .expect("dials");
        let pending = ledger
            .check_recovery(&state, &client)
            .await
            .expect("damaged");
        client.close();
        pending
    });
    fs::write(&path, "newer record").expect("replaced elsewhere");
    assert!(ledger.apply_recovery(replaced).is_none());
    assert!(ledger.view(true).lines.iter().any(|l| l.contains("cannot")));
}

#[test]
fn a_replaced_turn_during_the_switch_keeps_a_fallback_chat() {
    let home = TempDir::new().expect("tempdir");
    write_record(home.path(), SEEDED_SESSION);
    let faults = MockFaults {
        submitted: Some("started"),
        ..MockFaults::default()
    };
    let server = BlockingMockGateway::start(None, SetupMode::Ready, faults, true);
    let webview = attached_app(home.path(), &server);
    let state = webview.state::<AppState>();
    let app = webview.app_handle();
    let opened = tauri::async_runtime::block_on(async {
        let (url, client, _events, _) = super::dial_candidate(&state, None, None)
            .await
            .expect("dials");
        let mut hydrated = super::hydrate_candidate(app, &client).await.expect("asks");
        assert!(hydrated.active_session.is_none());
        let fallback = client.clone();
        // Without a rejected recovery, fallback leaves active_session untouched.
        super::fallback_active_session(&state, &fallback, &mut hydrated)
            .await
            .expect("no-op fallback");
        assert!(hydrated.active_session.is_none());
        // Previous connection finishes turn A and starts turn B before commit.
        let newer = json!({
            "sessionId": SEEDED_SESSION,
            "submissionId": "sub-newer",
            "prompt": "newer turn",
            "startedAt": 2
        });
        fs::write(home.path().join(SHARED_RECORD), newer.to_string()).expect("replaced");
        super::commit_connected_client(app, &state, client, url, None, &mut hydrated)
            .await
            .expect("switches");
        assert!(hydrated.needs_fallback);
        assert!(hydrated.active_session.is_none());
        super::fallback_active_session(&state, &fallback, &mut hydrated)
            .await
            .expect("fallback loads");
        hydrated.active_session
    });
    let chat = opened.expect("fallback chat retained when stale recovery is rejected");
    assert_eq!(chat.session_id, SEEDED_SESSION);
    assert!(
        fs::read_to_string(home.path().join(SHARED_RECORD))
            .expect("newer record preserved")
            .contains("sub-newer")
    );
}

#[test]
fn a_disconnected_fallback_fails_instead_of_returning_connected() {
    let home = TempDir::new().expect("tempdir");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);
    let state = webview.state::<AppState>();
    let app = webview.app_handle();
    tauri::async_runtime::block_on(async {
        let (_, client, _events, _) = super::dial_candidate(&state, None, None)
            .await
            .expect("dials");
        let mut hydrated = super::hydrate_candidate(app, &client).await.expect("asks");
        hydrated.needs_fallback = true;
        client.close();
        assert!(
            super::fallback_active_session(&state, &client, &mut hydrated)
                .await
                .is_err()
        );
        hydrated.page.sessions.clear();
        assert_eq!(
            super::fallback_active_session(&state, &client, &mut hydrated)
                .await
                .expect_err("closed client"),
            rpc::RpcError::Closed.to_string()
        );
    });
}

#[test]
fn a_rejected_damaged_record_keeps_its_loaded_chat_without_fallback() {
    let home = TempDir::new().expect("tempdir");
    let path = home.path().join(SHARED_RECORD);
    fs::write(&path, "not valid json").expect("damaged record");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);
    let state = webview.state::<AppState>();
    let app = webview.app_handle();
    let (needs_fallback, opened) = tauri::async_runtime::block_on(async {
        let (url, client, _events, _) = super::dial_candidate(&state, None, None)
            .await
            .expect("dials");
        let mut hydrated = super::hydrate_candidate(app, &client).await.expect("asks");
        assert!(hydrated.active_session.is_some());
        fs::remove_file(&path).expect("cleared elsewhere");
        super::commit_connected_client(app, &state, client, url, None, &mut hydrated)
            .await
            .expect("switches");
        (hydrated.needs_fallback, hydrated.active_session)
    });
    assert!(!needs_fallback);
    assert_eq!(opened.expect("loaded chat").session_id, SEEDED_SESSION);
}

#[test]
fn every_way_to_open_a_chat_names_this_windows_reply_until_it_ends() {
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
    let ledger = webview.state::<TurnLedger>();
    let chat = json!({"sessionId": SEEDED_SESSION});
    let opened = || {
        ["restore_session", "load_session_history"].map(|command| {
            let chat: Option<SessionHistory> = invoke_ok(&webview, command, chat.clone());
            chat.expect("the chat").recovered_admission_id
        })
    };

    let ours = Some("adm-1".to_owned());
    let recovered = connected.active_session.expect("the recovered chat");
    assert_eq!(recovered.recovered_admission_id, ours);
    assert_eq!(opened(), [ours.clone(), ours]);
    assert_eq!(ledger.own_reply("another chat"), None);
    // The window keeps a record that it cannot remove, but the reply is over all the same.
    fs::write(home.path().join(SHARED_RECORD), "{ corrupt").expect("damaged");
    let ended = json!({
        "type": "message.complete", "session_id": SEEDED_SESSION, "admission_id": "adm-1",
        "payload": {}
    });
    ledger.complete(&serde_json::from_value(ended).expect("a notification"));
    assert_eq!(opened(), [None, None]);
}
