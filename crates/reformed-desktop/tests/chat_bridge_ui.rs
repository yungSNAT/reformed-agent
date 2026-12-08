//! Desktop D3b off-paint Bridge + WebSocket lifecycle, queue shutdown (16), and egui UI tests.

#[allow(dead_code)]
#[path = "support/fake.rs"]
mod fake;

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{Event as EguiEvent, ImeEvent, Key, Modifiers};
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use fake::{Behaviour, Fake, Log, Ws};
use futures::{SinkExt, StreamExt};
use reformed_desktop::app::DesktopApp;
use reformed_desktop::bridge::{Bridge, Status, MAX_NOTIFICATIONS};
use reformed_desktop::chat::{
    ChatMessage, ChatSnapshot, MessageStatus, Role, SessionLifecycle, SubmitState,
};
use reformed_desktop::client::{Client, Options, Token};
use reformed_desktop::engine;
use reformed_desktop::ui::{self, AppState, UiAction};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

fn token() -> Token {
    Token::new("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into()).unwrap()
}

fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {desc}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---------------------------------------------------------------------------
// 16 + End-to-end Bridge + WebSocket tests
// ---------------------------------------------------------------------------

fn ready_with_epoch(epoch: &str) -> Message {
    let params = json!({
        "type": "gateway.ready",
        "payload": {"session_authority": true, "replay_epoch": epoch}
    });
    Message::text(json!({"jsonrpc": "2.0", "method": "event", "params": params}).to_string())
}

fn rpc_reply(id: &Value, result: Value) -> Message {
    Message::text(json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string())
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Message {
    Message::text(
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            .to_string(),
    )
}

/// Scripted gateway:
/// - Connection 0 (epoch "ep-live"): creates "sess-live"; on `prompt.submit`, drops socket BEFORE
///   replying (simulating ambiguous submission where gateway accepted the prompt).
/// - Connection 1 (epoch "ep-live"): answers `session.events.since` with the accepted turn's events
///   using real canonical wire shape (`admission_id` on start/delta/complete, no `turn_id` on complete).
/// - Connection 2 (epoch "ep-live"): answers `session.events.since` with a NEW epoch `"ep-mid"`,
///   triggering follow-up `session.create` -> `"sess-fresh"`, then serves a live streaming turn
///   and an RPC rejection on `"bad"`.
fn ambiguous_and_epoch_script(
    mut ws: Ws,
    log: Log,
    conn_num: usize,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        ws.send(ready_with_epoch("ep-live")).await.unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = &req["id"];
            let method = req["method"].as_str().unwrap();
            log.push(format!("conn={conn_num} method={method}"));
            match method {
                "session.create" => {
                    let sid = if conn_num < 2 {
                        "sess-live"
                    } else {
                        "sess-fresh"
                    };
                    ws.send(rpc_reply(id, json!({"session_id": sid})))
                        .await
                        .unwrap();
                }
                "prompt.submit" if conn_num == 0 => {
                    return;
                }
                "prompt.submit" => {
                    if req["params"]["text"].as_str() == Some("reject-me") {
                        ws.send(rpc_error(id, 4001, "refused")).await.unwrap();
                        continue;
                    }
                    ws.send(rpc_reply(
                        id,
                        json!({"admission_id": "adm-2", "status": "started"}),
                    ))
                    .await
                    .unwrap();
                    let events = [
                        json!({"type": "message.start", "session_id": "sess-fresh", "seq": 1, "replay_epoch": "ep-mid", "admission_id": "adm-2", "payload": {"turn_id": "t2"}}),
                        json!({"type": "session.info", "session_id": "sess-fresh", "seq": 2, "replay_epoch": "ep-mid", "admission_id": "adm-2", "payload": {"running": true}}),
                        json!({"type": "message.delta", "session_id": "sess-fresh", "seq": 3, "replay_epoch": "ep-mid", "admission_id": "adm-2", "payload": {"turn_id": "t2", "text": "Fresh reply"}}),
                        json!({"type": "message.complete", "session_id": "sess-fresh", "seq": 4, "replay_epoch": "ep-mid", "admission_id": "adm-2", "payload": {"content": "Fresh reply", "status": "complete", "admission_id": "adm-2"}}),
                    ];
                    for params in events {
                        ws.send(Message::text(
                            json!({"jsonrpc": "2.0", "method": "event", "params": params})
                                .to_string(),
                        ))
                        .await
                        .unwrap();
                    }
                }
                "session.events.since" if conn_num == 1 => {
                    let events = vec![
                        json!({"type": "message.start", "session_id": "sess-live", "seq": 1, "replay_epoch": "ep-live", "admission_id": "adm-1", "payload": {"turn_id": "t1"}}),
                        json!({"type": "message.delta", "session_id": "sess-live", "seq": 2, "replay_epoch": "ep-live", "admission_id": "adm-1", "payload": {"turn_id": "t1", "text": "Reconciled!"}}),
                        json!({"type": "message.complete", "session_id": "sess-live", "seq": 3, "replay_epoch": "ep-live", "admission_id": "adm-1", "payload": {"text": "Reconciled!", "status": "complete", "admission_id": "adm-1"}}),
                    ];
                    ws.send(rpc_reply(
                        id,
                        json!({
                            "count": 3,
                            "events": events,
                            "latest_seq": 3,
                            "truncated": false,
                            "epoch": "ep-live",
                        }),
                    ))
                    .await
                    .unwrap();
                }
                "session.events.since" => {
                    // Mid-replay epoch change triggers follow-up session.create.
                    ws.send(rpc_reply(
                        id,
                        json!({
                            "count": 0,
                            "events": [],
                            "latest_seq": 0,
                            "truncated": false,
                            "epoch": "ep-mid",
                        }),
                    ))
                    .await
                    .unwrap();
                }
                _ => {}
            }
        }
    })
}

#[test]
fn bridge_end_to_end_ambiguous_submit_replay_reconnect_and_epoch_change() {
    let fake = Fake::start(Behaviour::default(), ambiguous_and_epoch_script);
    let lost = Arc::new(Mutex::new(Vec::new()));
    let lost_cb = Arc::clone(&lost);
    let (client, events) = Client::with_options(Options::default(), || {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(move |run| lost_cb.lock().unwrap().push(run)),
        Arc::new(|| {}),
    );

    // Stopped/unstarted bridge controls return false.
    let stopped = Bridge::stopped("no engine".into());
    assert!(!stopped.reconnect());
    assert!(!stopped.restart_engine());
    assert!(!bridge.reconnect());
    assert!(!bridge.restart_engine());

    // Connect run 1 -> creates sess-live.
    bridge.select_run(1);
    bridge.set_reconnect_target(fake.addr, engine::Token::generate().unwrap());
    bridge.connect(fake.addr, token(), 1);
    wait_until("sess-live ready", || {
        matches!(
            bridge.chat_snapshot().lifecycle,
            SessionLifecycle::Ready { ref session_id, .. } if session_id == "sess-live"
        )
    });
    // reconnect() refuses while already Connected.
    assert!(!bridge.reconnect());

    // Submit prompt -> gateway drops connection before reply -> Uncertain.
    assert_eq!(bridge.submit_prompt("Ambiguous prompt"), Ok(()));
    wait_until("uncertain after drop", || {
        matches!(bridge.chat_snapshot().submit, SubmitState::Uncertain { .. })
    });

    // Reconnect via Bridge::reconnect() (same run, same epoch) -> replays sess-live without create!
    assert!(bridge.reconnect());
    wait_until("reconciled via replay", || {
        let snap = bridge.chat_snapshot();
        snap.submit == SubmitState::Idle
            && snap.transcript.len() == 2
            && snap.transcript[1].content == "Reconciled!"
    });
    assert!(
        !fake
            .log
            .lines()
            .iter()
            .any(|l| l == "conn=1 method=session.create"),
        "same-epoch reconnect must not call session.create: {:?}",
        fake.log.lines()
    );

    // Run 2 reconnect -> replay reports new epoch "ep-mid" -> follow-up session.create("sess-fresh").
    bridge.select_run(2);
    bridge.connect(fake.addr, token(), 2);
    wait_until("sess-fresh ready after mid-replay epoch change", || {
        matches!(
            bridge.chat_snapshot().lifecycle,
            SessionLifecycle::Ready { ref session_id, .. } if session_id == "sess-fresh"
        )
    });
    assert!(bridge.chat_snapshot().transcript.is_empty());

    // Rejected prompt.submit RPC error transitions to Failed.
    assert_eq!(bridge.submit_prompt("reject-me"), Ok(()));
    wait_until(
        "rpc rejection",
        || matches!(bridge.chat_snapshot().submit, SubmitState::Failed { ref reason } if reason == "refused"),
    );

    // Live streaming turn on sess-fresh (with session.info `Other` event advancing seq).
    assert_eq!(bridge.submit_prompt("Hello fresh"), Ok(()));
    wait_until("fresh reply complete", || {
        let snap = bridge.chat_snapshot();
        snap.submit == SubmitState::Idle
            && snap.last_seq == 4
            && snap.transcript.len() == 2
            && snap.transcript[1].content == "Fresh reply"
    });

    // Distinct restart_engine notifies on_lost(2).
    assert!(bridge.restart_engine());
    wait_until("restart_engine called on_lost(2)", || {
        lost.lock().unwrap().contains(&2)
    });
}

/// 16. Queue shutdown -> dropping Bridge whilst requests/events are in flight leaves no stale
///     UI mutations and joins cleanly.
#[test]
fn queue_shutdown_produces_no_stale_ui_mutation_after_drop() {
    let fake = Fake::start(Behaviour::default(), fake::deaf);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let (client, events) = Client::with_options(Options::default(), || {});
    let bridge = Bridge::from_client(
        client,
        events,
        16,
        Arc::new(|_| {}),
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        }),
    );
    bridge.select_run(1);
    bridge.connect(fake.addr, token(), 1);
    wait_until("connected with in-flight session.create", || {
        matches!(bridge.status(), Status::Connected { run: 1, .. })
    });

    // Drop while session.create is still pending against deaf gateway.
    let started = Instant::now();
    drop(bridge);
    assert!(started.elapsed() < Duration::from_secs(5));
    let wakes_after_drop = wakes.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        wakes_after_drop,
        "no wake/UI mutation may occur after Bridge drop"
    );
}

// ---------------------------------------------------------------------------
// egui D3b UI invariants + real DesktopApp integration
// ---------------------------------------------------------------------------

#[test]
fn ui_composer_respects_ready_state_ime_and_enter_vs_shift_enter() {
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, AppState::default());
    harness.run();

    // Without a ready session, Send is disabled and no Submit action is emitted.
    harness.state_mut().composer = "Draft".into();
    harness.run();
    assert!(harness.state().actions.is_empty());

    // Stopped engine hides Reconnect / Restart engine buttons.
    harness.state_mut().engine_status = Some(Status::Stopped {
        reason: "offline".into(),
    });
    harness.run();
    assert!(harness.query_by_label("Reconnect").is_none());
    assert!(harness.query_by_label("Restart engine").is_none());

    // Restarting engine shows distinct Reconnect and Restart engine buttons; transcript renders all roles/statuses.
    harness.state_mut().engine_status = Some(Status::Restarting {
        retry_in: Duration::from_secs(2),
        reason: "lost".into(),
    });
    harness.state_mut().chat = Some(ChatSnapshot {
        lifecycle: SessionLifecycle::Ready {
            run: 1,
            session_id: "s1".into(),
            epoch: "ep-1".into(),
        },
        submit: SubmitState::Idle,
        transcript: vec![
            ChatMessage {
                id: "u1".into(),
                role: Role::User,
                content: "Hi".into(),
                status: MessageStatus::Complete,
            },
            ChatMessage {
                id: "a1".into(),
                role: Role::Assistant,
                content: "Working".into(),
                status: MessageStatus::Streaming,
            },
            ChatMessage {
                id: "s1".into(),
                role: Role::System,
                content: "Reconnected".into(),
                status: MessageStatus::Complete,
            },
            ChatMessage {
                id: "e1".into(),
                role: Role::Error,
                content: "Failed turn".into(),
                status: MessageStatus::Failed,
            },
        ],
        last_seq: 2,
        last_error: None,
        confirmed_seq: 0,
        confirmed_prompt: None,
    });
    harness.run();
    harness.get_by_label("You: Hi");
    harness.get_by_label("Assistant: Working ...");
    harness.get_by_label("System: Reconnected");
    harness.get_by_label("Error: Failed turn (failed)");

    // Reconnect and Restart engine are separate buttons emitting distinct actions.
    harness.get_by_label("Reconnect").click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::Reconnect]
    );
    harness.get_by_label("Restart engine").click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::RestartEngine]
    );

    // Focus composer, start IME composition -> Enter must NOT submit.
    harness
        .get_by_role(eframe::egui::accesskit::Role::MultilineTextInput)
        .click();
    harness.run();
    harness.event(EguiEvent::Ime(ImeEvent::Preedit {
        text: "ni".into(),
        active_range_chars: None,
    }));
    harness.key_press(Key::Enter);
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());

    // Same-frame IME Commit + Enter must NOT submit.
    harness
        .input_mut()
        .events
        .push(EguiEvent::Ime(ImeEvent::Commit("".into())));
    harness.input_mut().events.push(EguiEvent::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.step();
    assert!(harness.state_mut().take_actions().is_empty());

    // Deprecated Disabled clears composition; Shift+Enter inserts newline and does NOT submit.
    #[allow(deprecated)]
    harness.event(EguiEvent::Ime(ImeEvent::Disabled));
    harness.key_press_modifiers(Modifiers::SHIFT, Key::Enter);
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());

    // Plain Enter on a non-IME frame submits!
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::Submit(harness.state().composer.clone())]
    );

    // Send button click also submits.
    harness.get_by_label("Send").click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::Submit(harness.state().composer.clone())]
    );
}

#[test]
fn ui_chat_banners_and_uncertain_dismiss() {
    let mut harness = Harness::builder().allow_missing_glyphs().build_ui_state(
        ui::show,
        AppState {
            chat: Some(ChatSnapshot {
                lifecycle: SessionLifecycle::Disconnected,
                submit: SubmitState::Idle,
                transcript: Vec::new(),
                last_seq: 0,
                last_error: Some("offline".into()),
                confirmed_seq: 0,
                confirmed_prompt: None,
            }),
            ..AppState::default()
        },
    );

    // Exercise banner states (Disconnected, CreatingSession, Replaying, Failed, Uncertain, last_error).
    for (lifecycle, submit, last_error) in [
        (
            SessionLifecycle::Disconnected,
            SubmitState::Idle,
            Some("offline".to_owned()),
        ),
        (
            SessionLifecycle::CreatingSession {
                run: 1,
                epoch: "ep-1".into(),
                request_id: "r1".into(),
            },
            SubmitState::Idle,
            None,
        ),
        (
            SessionLifecycle::Replaying {
                run: 1,
                session_id: "s1".into(),
                epoch: "ep-1".into(),
                request_id: "r2".into(),
            },
            SubmitState::Failed {
                reason: "rejected".into(),
            },
            None,
        ),
    ] {
        let chat = harness.state_mut().chat.as_mut().unwrap();
        chat.lifecycle = lifecycle;
        chat.submit = submit;
        chat.last_error = last_error;
        harness.run();
    }

    // Uncertain state renders Dismiss button and disables Send.
    harness.state_mut().chat.as_mut().unwrap().submit = SubmitState::Uncertain {
        op_id: "op-1".into(),
        session_id: "s1".into(),
        epoch: "ep-1".into(),
        prompt: "Draft".into(),
        reason: "timeout".into(),
    };
    harness.run();
    harness.get_by_label("Dismiss").click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::ResolveUncertainty]
    );
}

fn live_turn_script(mut ws: Ws, _log: Log, _n: usize) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        ws.send(ready_with_epoch("ep-app")).await.unwrap();
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(text.as_str()).unwrap();
            let id = &req["id"];
            match req["method"].as_str().unwrap() {
                "session.create" => {
                    ws.send(rpc_reply(id, json!({"session_id": "sess-app"})))
                        .await
                        .unwrap();
                }
                "prompt.submit" => {
                    ws.send(rpc_reply(
                        id,
                        json!({"admission_id": "adm-app", "status": "started"}),
                    ))
                    .await
                    .unwrap();
                    let events = [
                        json!({"type": "message.start", "session_id": "sess-app", "seq": 1, "replay_epoch": "ep-app", "admission_id": "adm-app", "payload": {"turn_id": "t-app"}}),
                        json!({"type": "message.delta", "session_id": "sess-app", "seq": 2, "replay_epoch": "ep-app", "admission_id": "adm-app", "payload": {"turn_id": "t-app", "text": "Confirmed reply"}}),
                        json!({"type": "message.complete", "session_id": "sess-app", "seq": 3, "replay_epoch": "ep-app", "admission_id": "adm-app", "payload": {"text": "Confirmed reply", "status": "complete", "admission_id": "adm-app"}}),
                    ];
                    for params in events {
                        ws.send(Message::text(
                            json!({"jsonrpc": "2.0", "method": "event", "params": params})
                                .to_string(),
                        ))
                        .await
                        .unwrap();
                    }
                }
                _ => {}
            }
        }
    })
}

#[test]
fn desktop_app_dispatches_actions_and_clears_composer_after_confirmation() {
    let fake = Fake::start(Behaviour::default(), live_turn_script);
    let lost = Arc::new(Mutex::new(Vec::new()));
    let lost_cb = Arc::clone(&lost);
    let (client, events) = Client::with_options(Options::default(), || {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(move |run| lost_cb.lock().unwrap().push(run)),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(fake.addr, token(), 1);
    wait_until("sess-app ready", || {
        matches!(
            bridge.chat_snapshot().lifecycle,
            SessionLifecycle::Ready { .. }
        )
    });

    let bridge_cell = std::cell::RefCell::new(Some(bridge));
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::new(ui::setup(&cc.egui_ctx, None), false)
                .with_bridge(bridge_cell.borrow_mut().take().unwrap())
        });
    harness.step();
    harness.get_by_label("No messages yet.");

    // Submit a prompt via UI Send button -> DesktopApp dispatches to Bridge -> composer clears on confirm.
    harness.state_mut().state_mut().composer = "Hello app".into();
    harness.step();
    harness.get_by_label("Send").click();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        harness.step();
        if harness.state_mut().state_mut().composer.is_empty()
            && harness
                .query_by_label("Assistant: Confirmed reply")
                .is_some()
        {
            break;
        }
        assert!(Instant::now() < deadline, "app never confirmed submission");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Exercise remaining dispatch_actions arms (ResolveUncertainty, Reconnect, RestartEngine).
    harness.state_mut().state_mut().actions.extend([
        UiAction::ResolveUncertainty,
        UiAction::Reconnect,
        UiAction::RestartEngine,
    ]);
    harness.step();
    wait_until("restart dispatched", || lost.lock().unwrap().contains(&1));
}
