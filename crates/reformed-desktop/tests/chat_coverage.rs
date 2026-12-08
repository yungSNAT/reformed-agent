//! Targeted coverage tests for Desktop D3b chat state transitions, replay edge cases,
//! and bridge shutdown/timeout/reconnect guard paths.

#[allow(dead_code)]
#[path = "support/fake.rs"]
mod fake;

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use fake::{Behaviour, Fake, Log, Ws};
use futures::{SinkExt, StreamExt};
use reformed_desktop::bridge::{Bridge, Status, MAX_NOTIFICATIONS};
use reformed_desktop::chat::{
    ChatEffect, ChatState, GatewayEvent, GatewayEventKind, MessageStatus, ReplayBatch, Role,
    SessionLifecycle, SubmitReceipt, SubmitState,
};
use reformed_desktop::client::{Client, Options, Token};
use reformed_desktop::engine;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

fn token() -> Token {
    Token::new("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into()).unwrap()
}

fn engine_token() -> engine::Token {
    engine::Token::new("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into())
        .unwrap()
}

fn wait_until(desc: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {desc}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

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

fn ready_chat() -> ChatState {
    let mut chat = ChatState::new().with_id_prefix("cov".into());
    let Some(ChatEffect::CreateSession { request_id, .. }) = chat.on_connected(1, "ep-1".into())
    else {
        panic!("expected CreateSession effect");
    };
    assert!(chat.on_session_created(1, "ep-1", &request_id, Ok("sess-1".into())));
    chat
}

#[test]
fn chat_submit_guards_early_promotion_and_streaming_receipt() {
    let mut chat = ready_chat();
    chat.set_composer("Hello");
    let ChatEffect::SubmitPrompt { op_id, .. } = chat.submit().unwrap() else {
        panic!("expected SubmitPrompt");
    };

    // Wrong run (0 and stale) and wrong session/epoch are rejected before matching submit state.
    let ok = || {
        Ok(SubmitReceipt {
            terminal: false,
            failed: false,
            error: None,
        })
    };
    assert!(!chat.on_submit_result(0, "sess-1", "ep-1", &op_id, ok()));
    assert!(!chat.on_submit_result(2, "sess-1", "ep-1", &op_id, ok()));
    assert!(!chat.on_submit_result(1, "sess-other", "ep-1", &op_id, ok()));
    assert!(!chat.on_submit_result(1, "sess-1", "ep-other", &op_id, ok()));

    // Event arrives whilst still in Submitting -> promotes via Submitting arm to Streaming,
    // exercising matching replay_epoch and seq: None paths as well.
    let effect = chat.on_event(GatewayEvent {
        run: 1,
        session_id: Some("sess-1".into()),
        seq: None,
        replay_epoch: Some("ep-1".into()),
        kind: GatewayEventKind::MessageStart {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-1".into()),
        },
    });
    assert!(effect.is_none());
    assert!(matches!(
        chat.snapshot().submit,
        SubmitState::Streaming { .. }
    ));

    // Late RPC receipt arrives whilst already Streaming -> hits Streaming arm in on_submit_result.
    assert!(chat.on_submit_result(1, "sess-1", "ep-1", &op_id, ok()));
    assert!(matches!(
        chat.snapshot().submit,
        SubmitState::Streaming { .. }
    ));
}

#[test]
fn chat_replay_same_epoch_unsequenced_failed_orphan_and_admission_eviction() {
    let mut chat = ready_chat();

    // Trigger replay via a sequence gap.
    let Some(ChatEffect::ReplayEvents { request_id, .. }) = chat.on_event(GatewayEvent {
        run: 1,
        session_id: Some("sess-1".into()),
        seq: Some(3),
        replay_epoch: Some("ep-1".into()),
        kind: GatewayEventKind::Other,
    }) else {
        panic!("expected ReplayEvents");
    };

    // Replay returns matching epoch and an event with seq: None alongside a contiguous event.
    let next = chat.on_replay_result(
        1,
        "sess-1",
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![
                GatewayEvent {
                    run: 1,
                    session_id: Some("sess-1".into()),
                    seq: None,
                    replay_epoch: Some("ep-1".into()),
                    kind: GatewayEventKind::Other,
                },
                GatewayEvent {
                    run: 1,
                    session_id: Some("sess-1".into()),
                    seq: Some(1),
                    replay_epoch: Some("ep-1".into()),
                    kind: GatewayEventKind::Other,
                },
            ],
            latest_seq: 1,
            truncated: false,
            epoch: Some("ep-1".into()),
        }),
    );
    assert!(next.is_none());
    assert!(matches!(
        chat.snapshot().lifecycle,
        SessionLifecycle::Ready { .. }
    ));

    // Failed MessageComplete for an admission with no existing assistant message in transcript.
    chat.on_event(GatewayEvent {
        run: 1,
        session_id: Some("sess-1".into()),
        seq: Some(2),
        replay_epoch: Some("ep-1".into()),
        kind: GatewayEventKind::MessageComplete {
            turn_id: None,
            admission_id: Some("adm-orphan".into()),
            text: String::new(),
            status: "failed".into(),
            error: Some("boom".into()),
        },
    });
    assert!(chat
        .snapshot()
        .transcript
        .iter()
        .any(|m| m.role == Role::Error
            && m.content == "boom"
            && m.status == MessageStatus::Failed));

    // Complete > MAX_COMPLETED_ADMISSIONS (32) distinct admissions to exercise eviction.
    for i in 0..34u64 {
        chat.on_event(GatewayEvent {
            run: 1,
            session_id: Some("sess-1".into()),
            seq: Some(3 + i),
            replay_epoch: Some("ep-1".into()),
            kind: GatewayEventKind::MessageComplete {
                turn_id: None,
                admission_id: Some(format!("adm-evict-{i}")),
                text: format!("ok-{i}"),
                status: "complete".into(),
                error: None,
            },
        });
    }
    assert_eq!(chat.snapshot().last_seq, 36);
}

#[test]
fn bridge_reconnect_and_restart_guard_paths() {
    let (client, events) = Client::new(|| {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    // active_run != 0 and not Connected, but last_endpoint is None -> false.
    assert!(!bridge.reconnect());

    let stopped = Bridge::stopped("unavailable".into());
    stopped.select_run(1);
    let addr: SocketAddr = "127.0.0.1:40000".parse().unwrap();
    stopped.set_reconnect_target(addr, engine_token());
    // client is None -> reconnect returns false; on_lost is None -> restart_engine returns false.
    assert!(!stopped.reconnect());
    assert!(!stopped.restart_engine());
}

#[test]
fn bridge_drop_whilst_replay_and_submit_inflight_exits_cleanly() {
    // 1. In-flight replay waiter observes shutting_down = true when Bridge is dropped.
    let (replay_seen_tx, replay_seen_rx) = mpsc::channel::<()>();
    let replay_seen = Arc::new(std::sync::Mutex::new(Some(replay_seen_tx)));
    let replay_script = {
        let replay_seen = Arc::clone(&replay_seen);
        move |mut ws: Ws, _log: Log, _conn: usize| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let replay_seen = Arc::clone(&replay_seen);
            Box::pin(async move {
                ws.send(ready_with_epoch("ep-drop")).await.unwrap();
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let req: Value = serde_json::from_str(text.as_str()).unwrap();
                    let id = &req["id"];
                    match req["method"].as_str().unwrap() {
                        "session.create" => {
                            ws.send(rpc_reply(id, json!({"session_id": "sess-drop"})))
                                .await
                                .unwrap();
                            let gap = json!({
                                "type": "session.info",
                                "session_id": "sess-drop",
                                "seq": 5,
                                "replay_epoch": "ep-drop",
                                "payload": {}
                            });
                            ws.send(Message::text(
                                json!({"jsonrpc": "2.0", "method": "event", "params": gap})
                                    .to_string(),
                            ))
                            .await
                            .unwrap();
                        }
                        "session.events.since" => {
                            if let Some(tx) = replay_seen.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            // Hold until client closes on Bridge::drop.
                            while ws.next().await.is_some() {}
                            return;
                        }
                        _ => {}
                    }
                }
            })
        }
    };
    let fake_replay = Fake::start(Behaviour::default(), replay_script);
    let (client, events) = Client::new(|| {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(fake_replay.addr, token(), 1);
    replay_seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("gateway received session.events.since");
    drop(bridge);

    // 2. In-flight submit waiter observes shutting_down = true when Bridge is dropped.
    let (submit_seen_tx, submit_seen_rx) = mpsc::channel::<()>();
    let submit_seen = Arc::new(std::sync::Mutex::new(Some(submit_seen_tx)));
    let submit_script = {
        let submit_seen = Arc::clone(&submit_seen);
        move |mut ws: Ws, _log: Log, _conn: usize| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let submit_seen = Arc::clone(&submit_seen);
            Box::pin(async move {
                ws.send(ready_with_epoch("ep-sub")).await.unwrap();
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let req: Value = serde_json::from_str(text.as_str()).unwrap();
                    let id = &req["id"];
                    match req["method"].as_str().unwrap() {
                        "session.create" => {
                            ws.send(rpc_reply(id, json!({"session_id": "sess-sub"})))
                                .await
                                .unwrap();
                        }
                        "prompt.submit" => {
                            if let Some(tx) = submit_seen.lock().unwrap().take() {
                                let _ = tx.send(());
                            }
                            while ws.next().await.is_some() {}
                            return;
                        }
                        _ => {}
                    }
                }
            })
        }
    };
    let fake_submit = Fake::start(Behaviour::default(), submit_script);
    let (client, events) = Client::new(|| {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(fake_submit.addr, token(), 1);
    wait_until("session ready for submit drop", || {
        matches!(
            bridge.chat_snapshot().lifecycle,
            SessionLifecycle::Ready { .. }
        )
    });
    bridge.submit_prompt("hold me").unwrap();
    submit_seen_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("gateway received prompt.submit");
    drop(bridge);
}

#[test]
fn bridge_submit_write_timeout_marks_uncertain_with_timeout_reason() {
    let stop_reading = Arc::new(AtomicBool::new(false));
    let script = {
        let stop_reading = Arc::clone(&stop_reading);
        move |mut ws: Ws, _log: Log, _conn: usize| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let stop_reading = Arc::clone(&stop_reading);
            Box::pin(async move {
                ws.send(ready_with_epoch("ep-to")).await.unwrap();
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let req: Value = serde_json::from_str(text.as_str()).unwrap();
                    let id = &req["id"];
                    if req["method"].as_str() == Some("session.create") {
                        ws.send(rpc_reply(id, json!({"session_id": "sess-to"})))
                            .await
                            .unwrap();
                        stop_reading.store(true, Ordering::SeqCst);
                        // Stop reading the socket so client writes back up and hit write timeout.
                        futures::future::pending::<()>().await;
                    }
                }
            })
        }
    };
    let fake = Fake::start(Behaviour::default(), script);
    let opts = Options {
        write: Duration::from_millis(50),
        close: Duration::from_millis(50),
        max_pending: 64,
        ..Options::default()
    };
    let (client, events) = Client::with_options(opts, || {});
    let bridge = Bridge::from_client(
        client,
        events,
        MAX_NOTIFICATIONS,
        Arc::new(|_| {}),
        Arc::new(|| {}),
    );
    bridge.select_run(1);
    bridge.connect(fake.addr, token(), 1);
    wait_until("session ready before write stall", || {
        stop_reading.load(Ordering::SeqCst)
            && matches!(
                bridge.chat_snapshot().lifecycle,
                SessionLifecycle::Ready { .. }
            )
    });

    bridge.submit_prompt("will time out").unwrap();
    // Fill the loopback send buffer so a write stalls past `opts.write` and settles pending replies
    // with `client::Error::Timeout`.
    let pad = "x".repeat(512 * 1024);
    let mut replies = Vec::new();
    for _ in 0..32 {
        if !matches!(bridge.status(), Status::Connected { .. }) {
            break;
        }
        if let Some(r) = bridge.request::<Value>("pad", json!({ "d": pad })) {
            replies.push(r);
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    wait_until("submit transitions to Uncertain on write timeout", || {
        matches!(
            bridge.chat_snapshot().submit,
            SubmitState::Uncertain { ref reason, .. } if reason.contains("too long")
        )
    });
    drop(replies);
}
