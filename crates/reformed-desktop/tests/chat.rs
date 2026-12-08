//! Desktop D3b tests: all 16 mandatory Alcuin invariants, explicit ambiguous-submission
//! reconciliation, off-paint Bridge + WebSocket lifecycle, and egui composer/transcript checks.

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
    ChatEffect, ChatMessage, ChatSnapshot, ChatState, GatewayEvent, GatewayEventKind,
    MessageStatus, ReplayBatch, Role, SessionLifecycle, SubmitError, SubmitReceipt, SubmitRejected,
    SubmitState,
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

fn ready_chat() -> (ChatState, String) {
    let mut chat = ChatState::new();
    let Some(ChatEffect::CreateSession {
        run,
        epoch,
        request_id,
    }) = chat.on_connected(1, "ep-1".into())
    else {
        panic!("expected CreateSession");
    };
    assert!(chat.on_session_created(run, &epoch, &request_id, Ok("sess-1".into())));
    (chat, "sess-1".into())
}

fn ev(run: u64, session_id: &str, seq: u64, kind: GatewayEventKind) -> GatewayEvent {
    GatewayEvent {
        run,
        session_id: Some(session_id.to_owned()),
        seq: Some(seq),
        replay_epoch: Some("ep-1".to_owned()),
        kind,
    }
}

// ---------------------------------------------------------------------------
// 1–15 + 17: Pure ChatState invariant tests (Alcuin mandatory matrix)
// ---------------------------------------------------------------------------

/// 1. Initial connect -> exactly one session created.
#[test]
fn initial_connect_creates_exactly_one_session() {
    let mut chat = ChatState::new().with_id_prefix("p".into());
    assert_eq!(chat.lifecycle(), &SessionLifecycle::Disconnected);
    assert!(!chat.can_submit());
    assert_eq!(chat.session_id(), None);
    assert_eq!(chat.replay_epoch(), None);

    // Run 0 is ignored.
    assert_eq!(chat.on_connected(0, "ep-1".into()), None);

    let effect = chat.on_connected(1, "ep-1".into());
    let Some(ChatEffect::CreateSession {
        run: 1,
        epoch,
        request_id,
    }) = effect
    else {
        panic!("expected CreateSession, got {effect:?}");
    };
    assert_eq!(epoch, "ep-1");
    assert!(request_id.len() >= 16);
    assert!(chat.on_session_created(1, &epoch, &request_id, Ok("s-1".into())));
    assert_eq!(chat.session_id(), Some("s-1"));
    assert_eq!(chat.replay_epoch(), Some("ep-1"));
    assert!(chat.can_submit());

    // Error on session.create returns to Disconnected with last_error set.
    let mut failing = ChatState::new();
    let Some(ChatEffect::CreateSession {
        run,
        epoch,
        request_id,
    }) = failing.on_connected(1, "ep-1".into())
    else {
        panic!("expected CreateSession");
    };
    assert!(failing.on_session_created(run, &epoch, &request_id, Err("boom".into())));
    assert_eq!(failing.lifecycle(), &SessionLifecycle::Disconnected);
    assert_eq!(failing.last_error(), Some("boom"));
}

/// 2. Duplicate connect -> no duplicate session.
#[test]
fn duplicate_connect_does_not_create_duplicate_session() {
    let mut chat = ChatState::new();
    let Some(ChatEffect::CreateSession {
        run,
        epoch,
        request_id,
    }) = chat.on_connected(1, "ep-1".into())
    else {
        panic!("expected CreateSession");
    };
    // Duplicate while CreatingSession.
    assert_eq!(chat.on_connected(1, "ep-1".into()), None);
    assert!(chat.on_session_created(run, &epoch, &request_id, Ok("s-1".into())));
    // Duplicate while Ready.
    assert_eq!(chat.on_connected(1, "ep-1".into()), None);
    // Stale lower run also ignored.
    assert_eq!(chat.on_connected(0, "ep-1".into()), None);
}

/// 3. Submit -> correct session and prompt; empty / not-ready rejected.
#[test]
fn submit_targets_active_session_and_rejects_not_ready_or_empty() {
    let mut disconnected = ChatState::new();
    disconnected.set_composer("hi");
    assert_eq!(disconnected.submit(), Err(SubmitRejected::NotReady));

    let (mut chat, sid) = ready_chat();
    chat.set_composer("   ");
    assert_eq!(chat.submit(), Err(SubmitRejected::Empty));

    chat.set_composer("Hello agent");
    assert_eq!(chat.composer(), "Hello agent");
    let Ok(ChatEffect::SubmitPrompt {
        run,
        session_id,
        epoch,
        op_id,
        text,
    }) = chat.submit()
    else {
        panic!("expected SubmitPrompt");
    };
    assert_eq!(run, 1);
    assert_eq!(session_id, sid);
    assert_eq!(epoch, "ep-1");
    assert_eq!(text, "Hello agent");
    assert!(matches!(
        chat.submit_state(),
        SubmitState::Submitting { .. }
    ));

    // Confirmed receipt clears matching draft and records user message once.
    assert!(chat.on_submit_result(
        1,
        &sid,
        "ep-1",
        &op_id,
        Ok(SubmitReceipt {
            terminal: false,
            failed: false,
            error: None,
        }),
    ));
    assert_eq!(chat.composer(), "");
    assert_eq!(chat.transcript().len(), 1);
    assert_eq!(chat.transcript()[0].role, Role::User);
    assert_eq!(chat.transcript()[0].content, "Hello agent");
}

/// 4. Double submit -> second submission rejected independently of UI.
#[test]
fn double_submit_is_rejected_in_state_model() {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("First");
    let Ok(ChatEffect::SubmitPrompt { op_id, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    chat.set_composer("Second");
    assert_eq!(chat.submit(), Err(SubmitRejected::InFlight));

    // Also rejected while Streaming.
    assert!(chat.on_submit_result(
        1,
        &sid,
        "ep-1",
        &op_id,
        Ok(SubmitReceipt {
            terminal: false,
            failed: false,
            error: None,
        }),
    ));
    assert_eq!(chat.submit(), Err(SubmitRejected::InFlight));
}

/// 5. Same-epoch reconnect -> existing session recovered via replay, not recreated;
///    stale-run Submitting transitions to Uncertain even if Disconnected was skipped.
#[test]
fn same_epoch_reconnect_recovers_existing_session_and_unwedges_stale_submit() {
    let (mut chat, sid) = ready_chat();
    assert_eq!(
        chat.on_event(ev(
            1,
            &sid,
            1,
            GatewayEventKind::MessageStart {
                turn_id: Some("t1".into()),
                admission_id: Some("adm-1".into()),
            },
        )),
        None
    );
    assert_eq!(
        chat.on_event(ev(
            1,
            &sid,
            2,
            GatewayEventKind::MessageDelta {
                turn_id: Some("t1".into()),
                admission_id: Some("adm-1".into()),
                text: "Hello".into(),
            },
        )),
        None
    );
    assert_eq!(chat.last_seq(), 2);

    chat.on_disconnected(1, "socket closed".into());
    assert_eq!(chat.lifecycle(), &SessionLifecycle::Disconnected);
    assert_eq!(chat.transcript().len(), 1);

    let effect = chat.on_connected(2, "ep-1".into());
    let Some(ChatEffect::ReplayEvents {
        run: 2,
        session_id,
        epoch,
        last_seen: 2,
        request_id,
    }) = effect
    else {
        panic!("expected ReplayEvents, got {effect:?}");
    };
    assert_eq!(session_id, sid);
    assert_eq!(epoch, "ep-1");

    // Duplicate connect while Replaying is ignored.
    assert_eq!(chat.on_connected(2, "ep-1".into()), None);

    // Real gateway omits turn_id on message.complete and keys by admission_id.
    let follow_up = chat.on_replay_result(
        2,
        &sid,
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![
                GatewayEvent {
                    run: 0,
                    session_id: None,
                    seq: Some(3),
                    replay_epoch: Some("ep-1".into()),
                    kind: GatewayEventKind::MessageDelta {
                        turn_id: Some("t1".into()),
                        admission_id: Some("adm-1".into()),
                        text: " world".into(),
                    },
                },
                ev(
                    2,
                    &sid,
                    4,
                    GatewayEventKind::MessageComplete {
                        turn_id: None,
                        admission_id: Some("adm-1".into()),
                        text: "Hello world".into(),
                        status: "complete".into(),
                        error: None,
                    },
                ),
            ],
            latest_seq: 4,
            truncated: false,
            epoch: Some("ep-1".into()),
        }),
    );
    assert_eq!(follow_up, None);
    assert_eq!(chat.last_seq(), 4);
    assert_eq!(chat.transcript().len(), 1);
    assert_eq!(chat.transcript()[0].content, "Hello world");
    assert_eq!(chat.transcript()[0].status, MessageStatus::Complete);

    // If a new run connects directly without Disconnected while Submitting, submit moves to Uncertain.
    chat.set_composer("In flight across run switch");
    assert!(chat.submit().is_ok());
    assert!(matches!(
        chat.submit_state(),
        SubmitState::Submitting { .. }
    ));
    let _ = chat.on_connected(3, "ep-1".into());
    assert!(matches!(chat.submit_state(), SubmitState::Uncertain { .. }));
}

/// 6. Changed epoch -> old session invalidated, cursor/transcript reset, fresh session created.
#[test]
fn changed_epoch_invalidates_old_session_and_creates_fresh_session() {
    let (mut chat, sid) = ready_chat();
    chat.on_event(ev(
        1,
        &sid,
        1,
        GatewayEventKind::MessageComplete {
            turn_id: None,
            admission_id: Some("adm-old".into()),
            text: "old".into(),
            status: "complete".into(),
            error: None,
        },
    ));
    assert_eq!(chat.last_seq(), 1);
    assert_eq!(chat.transcript().len(), 1);

    chat.on_disconnected(1, "restarted".into());
    let effect = chat.on_connected(2, "ep-2".into());
    assert!(matches!(
        effect,
        Some(ChatEffect::CreateSession { run: 2, ref epoch, .. }) if epoch == "ep-2"
    ));
    assert_eq!(chat.session_id(), None);
    assert_eq!(chat.last_seq(), 0);
    assert!(chat.transcript().is_empty());
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
}

/// 6b. Changed epoch reported mid-replay also invalidates and requests a fresh session.
#[test]
fn changed_epoch_in_replay_batch_invalidates_and_creates_fresh_session() {
    let (mut chat, sid) = ready_chat();
    chat.on_disconnected(1, "dropped".into());
    let Some(ChatEffect::ReplayEvents { request_id, .. }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    let follow_up = chat.on_replay_result(
        2,
        &sid,
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![],
            latest_seq: 0,
            truncated: false,
            epoch: Some("ep-new".into()),
        }),
    );
    assert!(matches!(
        follow_up,
        Some(ChatEffect::CreateSession { run: 2, ref epoch, .. }) if epoch == "ep-new"
    ));
    assert_eq!(chat.session_id(), None);
    assert_eq!(chat.last_seq(), 0);
}

/// 7. Duplicate event -> applied once, no duplicated content.
#[test]
fn duplicate_event_is_applied_only_once() {
    let (mut chat, sid) = ready_chat();
    let delta = ev(
        1,
        &sid,
        1,
        GatewayEventKind::MessageDelta {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-1".into()),
            text: "chunk".into(),
        },
    );
    assert_eq!(chat.on_event(delta.clone()), None);
    assert_eq!(chat.on_event(delta), None);
    assert_eq!(chat.last_seq(), 1);
    assert_eq!(chat.transcript().len(), 1);
    assert_eq!(chat.transcript()[0].content, "chunk");
}

/// 8. Out-of-order event -> no transcript corruption.
#[test]
fn out_of_order_event_does_not_corrupt_transcript() {
    let (mut chat, sid) = ready_chat();
    assert_eq!(
        chat.on_event(ev(
            1,
            &sid,
            1,
            GatewayEventKind::MessageDelta {
                turn_id: Some("t1".into()),
                admission_id: Some("adm-1".into()),
                text: "A".into(),
            },
        )),
        None
    );
    assert_eq!(
        chat.on_event(ev(
            1,
            &sid,
            2,
            GatewayEventKind::MessageDelta {
                turn_id: Some("t1".into()),
                admission_id: Some("adm-1".into()),
                text: "B".into(),
            },
        )),
        None
    );
    // Past out-of-order event is dropped.
    assert_eq!(
        chat.on_event(ev(
            1,
            &sid,
            1,
            GatewayEventKind::MessageDelta {
                turn_id: Some("t1".into()),
                admission_id: Some("adm-1".into()),
                text: "CORRUPT".into(),
            },
        )),
        None
    );
    // Non-transcript event still advances cursor.
    assert_eq!(chat.on_event(ev(1, &sid, 3, GatewayEventKind::Other)), None);
    assert_eq!(chat.last_seq(), 3);
    assert_eq!(chat.transcript()[0].content, "AB");
}

/// 9. Sequence gap -> replay requested from last contiguous cursor; unresolved replay gap fails
///    closed instead of silently skipping events.
#[test]
fn sequence_gap_requests_replay_and_unresolved_replay_gap_fails_closed() {
    let (mut chat, sid) = ready_chat();
    assert_eq!(chat.on_event(ev(1, &sid, 1, GatewayEventKind::Other)), None);
    assert_eq!(chat.on_event(ev(1, &sid, 2, GatewayEventKind::Other)), None);

    // Jump to seq 5 -> gap! Must NOT advance cursor or apply seq 5.
    let effect = chat.on_event(ev(
        1,
        &sid,
        5,
        GatewayEventKind::MessageDelta {
            turn_id: Some("t1".into()),
            admission_id: None,
            text: "skipped".into(),
        },
    ));
    let Some(ChatEffect::ReplayEvents {
        run: 1,
        session_id,
        epoch,
        last_seen: 2,
        request_id,
    }) = effect
    else {
        panic!("expected ReplayEvents from last_seen=2, got {effect:?}");
    };
    assert_eq!(session_id, sid);
    assert_eq!(epoch, "ep-1");
    assert_eq!(chat.last_seq(), 2);
    assert!(chat.transcript().is_empty());

    // Another gap event while already replaying does not emit a second replay.
    assert_eq!(chat.on_event(ev(1, &sid, 6, GatewayEventKind::Other)), None);

    // Replay returns unsorted/truncated batch -> sorted and applied cleanly.
    let _ = chat.on_replay_result(
        1,
        &sid,
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![
                ev(
                    1,
                    &sid,
                    5,
                    GatewayEventKind::MessageDelta {
                        turn_id: Some("t1".into()),
                        admission_id: None,
                        text: "ok".into(),
                    },
                ),
                ev(1, &sid, 4, GatewayEventKind::Other),
            ],
            latest_seq: 5,
            truncated: true,
            epoch: Some("ep-1".into()),
        }),
    );
    assert_eq!(chat.last_seq(), 5);
    assert_eq!(chat.transcript()[0].role, Role::System);
    assert_eq!(chat.transcript()[1].content, "ok");

    // Non-truncated replay batch with an internal gap must NOT mark Ready or advance past gap.
    chat.on_disconnected(1, "drop".into());
    let Some(ChatEffect::ReplayEvents {
        request_id: r_gap, ..
    }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    assert_eq!(
        chat.on_replay_result(
            2,
            &sid,
            "ep-1",
            &r_gap,
            Ok(ReplayBatch {
                events: vec![
                    ev(2, &sid, 6, GatewayEventKind::Other),
                    ev(2, &sid, 8, GatewayEventKind::Other),
                ],
                latest_seq: 8,
                truncated: false,
                epoch: Some("ep-1".into()),
            }),
        ),
        None
    );
    assert_eq!(chat.last_seq(), 6);
    assert_eq!(chat.lifecycle(), &SessionLifecycle::Disconnected);
    assert!(chat
        .last_error()
        .is_some_and(|e| e.contains("Replay gap: expected event 7, got 8")));

    // Replay error transitions to Disconnected with last_error; empty truncated replay advances cursor.
    let (mut chat2, sid2) = ready_chat();
    chat2.on_disconnected(1, "drop".into());
    let Some(ChatEffect::ReplayEvents { request_id: r1, .. }) =
        chat2.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    assert_eq!(
        chat2.on_replay_result(2, &sid2, "ep-1", &r1, Err("rpc fail".into())),
        None
    );
    assert_eq!(chat2.lifecycle(), &SessionLifecycle::Disconnected);
    assert_eq!(chat2.last_error(), Some("rpc fail"));

    let Some(ChatEffect::ReplayEvents { request_id: r2, .. }) =
        chat2.on_connected(3, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    assert_eq!(
        chat2.on_replay_result(
            3,
            &sid2,
            "ep-1",
            &r2,
            Ok(ReplayBatch {
                events: vec![],
                latest_seq: 9,
                truncated: true,
                epoch: Some("ep-1".into()),
            }),
        ),
        None
    );
    assert_eq!(chat2.last_seq(), 9);
}

/// 10. Stale run event -> discarded.
#[test]
fn stale_run_event_and_disconnect_are_discarded() {
    let (mut chat, sid) = ready_chat();
    chat.on_disconnected(1, "drop".into());
    let Some(ChatEffect::ReplayEvents { request_id, .. }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    chat.on_replay_result(
        2,
        &sid,
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![],
            latest_seq: 0,
            truncated: false,
            epoch: Some("ep-1".into()),
        }),
    );

    // Stale run 1 event and disconnect are ignored.
    assert_eq!(
        chat.on_event(ev(
            1,
            &sid,
            1,
            GatewayEventKind::MessageDelta {
                turn_id: Some("t1".into()),
                admission_id: None,
                text: "stale".into(),
            },
        )),
        None
    );
    chat.on_disconnected(1, "stale drop".into());
    assert_eq!(chat.last_seq(), 0);
    assert!(chat.transcript().is_empty());
    assert!(matches!(
        chat.lifecycle(),
        SessionLifecycle::Ready { run: 2, .. }
    ));
}

/// 11. Stale session response -> discarded (create, replay, submit, wrong session/epoch events).
#[test]
fn stale_session_responses_and_foreign_session_events_are_discarded() {
    let mut chat = ChatState::new();
    let Some(ChatEffect::CreateSession {
        run,
        epoch,
        request_id,
    }) = chat.on_connected(1, "ep-1".into())
    else {
        panic!("expected CreateSession");
    };
    // Wrong request_id / run / epoch discarded.
    assert!(!chat.on_session_created(1, "ep-1", "wrong-req", Ok("bad".into())));
    assert!(!chat.on_session_created(2, "ep-1", &request_id, Ok("bad".into())));
    assert!(!chat.on_session_created(1, "ep-2", &request_id, Ok("bad".into())));
    assert!(chat.on_session_created(run, &epoch, &request_id, Ok("sess-1".into())));

    // Event for another session or another epoch is discarded.
    assert_eq!(
        chat.on_event(ev(
            1,
            "sess-other",
            1,
            GatewayEventKind::MessageDelta {
                turn_id: Some("t".into()),
                admission_id: None,
                text: "nope".into(),
            },
        )),
        None
    );
    assert_eq!(
        chat.on_event(GatewayEvent {
            run: 1,
            session_id: Some("sess-1".into()),
            seq: Some(1),
            replay_epoch: Some("ep-other".into()),
            kind: GatewayEventKind::MessageDelta {
                turn_id: Some("t".into()),
                admission_id: None,
                text: "nope".into(),
            },
        }),
        None
    );
    assert!(chat.transcript().is_empty());

    // Stale replay and submit responses discarded.
    assert_eq!(
        chat.on_replay_result(1, "sess-1", "ep-1", "stale-rpl", Err("err".into())),
        None
    );
    assert!(!chat.on_submit_result(
        1,
        "sess-1",
        "ep-1",
        "stale-op",
        Err(SubmitError::Rejected("nope".into())),
    ));
}

/// 12. Streaming assistant -> single message updated across start, deltas and complete (keyed by
///     admission_id when turn_id is absent on message.complete), plus error & prior-admission guard.
#[test]
fn streaming_assistant_updates_single_message_and_guards_completed_admissions() {
    let (mut chat, sid) = ready_chat();
    chat.on_event(ev(
        1,
        &sid,
        1,
        GatewayEventKind::MessageStart {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-1".into()),
        },
    ));
    chat.on_event(ev(
        1,
        &sid,
        2,
        GatewayEventKind::MessageDelta {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-1".into()),
            text: "Hel".into(),
        },
    ));
    chat.on_event(ev(
        1,
        &sid,
        3,
        GatewayEventKind::MessageDelta {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-1".into()),
            text: "lo!".into(),
        },
    ));
    assert_eq!(chat.transcript().len(), 1);
    assert_eq!(chat.transcript()[0].status, MessageStatus::Streaming);

    // Real gateway omits turn_id on message.complete and sends admission_id.
    chat.on_event(ev(
        1,
        &sid,
        4,
        GatewayEventKind::MessageComplete {
            turn_id: None,
            admission_id: Some("adm-1".into()),
            text: "Hello!".into(),
            status: "complete".into(),
            error: None,
        },
    ));
    assert_eq!(chat.transcript().len(), 1);
    assert_eq!(chat.transcript()[0].content, "Hello!");
    assert_eq!(chat.transcript()[0].status, MessageStatus::Complete);
    assert_eq!(chat.submit_state(), &SubmitState::Idle);

    // Trailing event carrying already-completed admission_id must NOT falsely confirm an Uncertain submit.
    chat.set_composer("New uncertain prompt");
    let Ok(ChatEffect::SubmitPrompt { op_id, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    chat.on_submit_result(
        1,
        &sid,
        "ep-1",
        &op_id,
        Err(SubmitError::Timeout("timeout".into())),
    );
    assert!(matches!(chat.submit_state(), SubmitState::Uncertain { .. }));
    chat.on_event(ev(
        1,
        &sid,
        5,
        GatewayEventKind::MessageComplete {
            turn_id: None,
            admission_id: Some("adm-1".into()),
            text: "Hello!".into(),
            status: "complete".into(),
            error: None,
        },
    ));
    assert!(matches!(chat.submit_state(), SubmitState::Uncertain { .. }));
    assert_eq!(chat.composer(), "New uncertain prompt");
    chat.resolve_uncertainty();

    // Failed turn marks assistant message Failed and adds Error entry (including fallback message).
    chat.on_event(ev(
        1,
        &sid,
        6,
        GatewayEventKind::MessageStart {
            turn_id: None,
            admission_id: None,
        },
    ));
    chat.on_event(ev(
        1,
        &sid,
        7,
        GatewayEventKind::MessageComplete {
            turn_id: None,
            admission_id: None,
            text: "partial".into(),
            status: "error".into(),
            error: None,
        },
    ));
    assert_eq!(chat.transcript()[1].status, MessageStatus::Failed);
    assert_eq!(chat.transcript()[1].content, "partial");
    assert_eq!(chat.transcript()[2].role, Role::Error);
    assert!(chat.transcript()[2].content.contains("error"));
    assert!(matches!(chat.submit_state(), SubmitState::Failed { .. }));
}

/// 13. Submission timeout -> draft and uncertainty preserved; fresh submit blocked until resolved.
#[test]
fn submission_timeout_preserves_draft_and_uncertainty() {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("Keep my draft");
    let Ok(ChatEffect::SubmitPrompt { op_id, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    assert!(chat.on_submit_result(
        1,
        &sid,
        "ep-1",
        &op_id,
        Err(SubmitError::Timeout("timed out".into())),
    ));
    assert!(matches!(chat.submit_state(), SubmitState::Uncertain { .. }));
    assert_eq!(chat.composer(), "Keep my draft");
    assert_eq!(chat.last_error(), Some("timed out"));
    assert_eq!(chat.submit(), Err(SubmitRejected::UncertainOutcome));

    // Explicit resolution allows resubmission whilst keeping draft.
    chat.resolve_uncertainty();
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert_eq!(chat.composer(), "Keep my draft");
    assert!(chat.submit().is_ok());

    // Rejected submission also preserves draft.
    let (mut chat2, sid2) = ready_chat();
    chat2.set_composer("Draft stays");
    let Ok(ChatEffect::SubmitPrompt { op_id: op2, .. }) = chat2.submit() else {
        panic!("expected SubmitPrompt");
    };
    assert!(chat2.on_submit_result(
        1,
        &sid2,
        "ep-1",
        &op2,
        Err(SubmitError::Rejected("invalid".into())),
    ));
    assert_eq!(chat2.composer(), "Draft stays");
    assert!(matches!(chat2.submit_state(), SubmitState::Failed { .. }));

    // Terminal submit receipts (both completed and failed) and transport errors.
    let (mut chat3, sid3) = ready_chat();
    chat3.set_composer("Already done");
    let Ok(ChatEffect::SubmitPrompt { op_id: op3, .. }) = chat3.submit() else {
        panic!("expected SubmitPrompt");
    };
    assert!(chat3.on_submit_result(
        1,
        &sid3,
        "ep-1",
        &op3,
        Ok(SubmitReceipt {
            terminal: true,
            failed: false,
            error: None,
        }),
    ));
    assert_eq!(chat3.submit_state(), &SubmitState::Idle);

    chat3.set_composer("Terminal fail");
    let Ok(ChatEffect::SubmitPrompt { op_id: op4, .. }) = chat3.submit() else {
        panic!("expected SubmitPrompt");
    };
    assert!(chat3.on_submit_result(
        1,
        &sid3,
        "ep-1",
        &op4,
        Ok(SubmitReceipt {
            terminal: true,
            failed: true,
            error: None,
        }),
    ));
    assert!(matches!(chat3.submit_state(), SubmitState::Failed { .. }));

    chat3.set_composer("Transport fail");
    let Ok(ChatEffect::SubmitPrompt { op_id: op5, .. }) = chat3.submit() else {
        panic!("expected SubmitPrompt");
    };
    assert!(chat3.on_submit_result(
        1,
        &sid3,
        "ep-1",
        &op5,
        Err(SubmitError::Transport("closed".into())),
    ));
    assert!(matches!(
        chat3.submit_state(),
        SubmitState::Uncertain { .. }
    ));
}

/// 14. Transcript eviction -> oldest messages evicted whilst replay cursor remains exact.
#[test]
fn transcript_eviction_does_not_affect_replay_cursor() {
    let mut chat = ChatState::with_max_messages(2);
    let Some(ChatEffect::CreateSession {
        run,
        epoch,
        request_id,
    }) = chat.on_connected(1, "ep-1".into())
    else {
        panic!("expected CreateSession");
    };
    assert!(chat.on_session_created(run, &epoch, &request_id, Ok("s1".into())));

    for seq in 1..=5 {
        chat.on_event(ev(
            1,
            "s1",
            seq,
            GatewayEventKind::MessageComplete {
                turn_id: None,
                admission_id: Some(format!("adm-{seq}")),
                text: format!("msg {seq}"),
                status: "complete".into(),
                error: None,
            },
        ));
    }
    assert_eq!(chat.transcript().len(), 2);
    assert_eq!(chat.transcript()[0].content, "msg 4");
    assert_eq!(chat.transcript()[1].content, "msg 5");
    assert_eq!(chat.last_seq(), 5);
}

/// 15. Disconnect during streaming -> recoverable state on same-epoch reconnect.
#[test]
fn disconnect_during_streaming_recovers_on_same_epoch_reconnect() {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("Stream me");
    let Ok(ChatEffect::SubmitPrompt { op_id, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    chat.on_submit_result(
        1,
        &sid,
        "ep-1",
        &op_id,
        Ok(SubmitReceipt {
            terminal: false,
            failed: false,
            error: None,
        }),
    );
    chat.on_event(ev(
        1,
        &sid,
        1,
        GatewayEventKind::MessageStart {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-s".into()),
        },
    ));
    chat.on_event(ev(
        1,
        &sid,
        2,
        GatewayEventKind::MessageDelta {
            turn_id: Some("t1".into()),
            admission_id: Some("adm-s".into()),
            text: "Part 1".into(),
        },
    ));

    // Disconnect mid-stream.
    chat.on_disconnected(1, "network drop".into());
    assert!(matches!(chat.submit_state(), SubmitState::Uncertain { .. }));
    assert_eq!(chat.transcript().len(), 2);
    assert_eq!(chat.transcript()[1].content, "Part 1");

    // Same-epoch reconnect replays seq 3..=4 and completes the assistant message.
    let Some(ChatEffect::ReplayEvents {
        last_seen: 2,
        request_id,
        ..
    }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    chat.on_replay_result(
        2,
        &sid,
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![
                ev(
                    2,
                    &sid,
                    3,
                    GatewayEventKind::MessageDelta {
                        turn_id: Some("t1".into()),
                        admission_id: Some("adm-s".into()),
                        text: " + Part 2".into(),
                    },
                ),
                ev(
                    2,
                    &sid,
                    4,
                    GatewayEventKind::MessageComplete {
                        turn_id: None,
                        admission_id: Some("adm-s".into()),
                        text: "Part 1 + Part 2".into(),
                        status: "complete".into(),
                        error: None,
                    },
                ),
            ],
            latest_seq: 4,
            truncated: false,
            epoch: Some("ep-1".into()),
        }),
    );
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert_eq!(chat.transcript().len(), 2);
    assert_eq!(chat.transcript()[1].content, "Part 1 + Part 2");
    assert_eq!(chat.transcript()[1].status, MessageStatus::Complete);
}

/// 17 (explicit Alcuin requirement). Ambiguous submission: gateway accepts prompt, transport drops
/// before reply reaches client, reconnect reconciles via `session.events.since` without double send.
#[test]
fn ambiguous_submission_reconciles_via_replay_after_transport_drop() {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("Important transfer");
    let Ok(ChatEffect::SubmitPrompt { .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };

    // Transport drops BEFORE prompt.submit reply arrives!
    chat.on_disconnected(1, "connection reset".into());
    assert!(matches!(chat.submit_state(), SubmitState::Uncertain { .. }));
    assert_eq!(chat.composer(), "Important transfer");

    // Reconnect on same epoch -> replay returns the accepted turn's events.
    let Some(ChatEffect::ReplayEvents {
        last_seen: 0,
        request_id,
        ..
    }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    // Blind submit while replaying / uncertain is rejected.
    assert_eq!(chat.submit(), Err(SubmitRejected::NotReady));

    chat.on_replay_result(
        2,
        &sid,
        "ep-1",
        &request_id,
        Ok(ReplayBatch {
            events: vec![
                ev(
                    2,
                    &sid,
                    1,
                    GatewayEventKind::MessageStart {
                        turn_id: Some("t-ambig".into()),
                        admission_id: Some("adm-1".into()),
                    },
                ),
                ev(
                    2,
                    &sid,
                    2,
                    GatewayEventKind::MessageDelta {
                        turn_id: Some("t-ambig".into()),
                        admission_id: Some("adm-1".into()),
                        text: "Accepted and done.".into(),
                    },
                ),
                ev(
                    2,
                    &sid,
                    3,
                    GatewayEventKind::MessageComplete {
                        turn_id: None,
                        admission_id: Some("adm-1".into()),
                        text: "Accepted and done.".into(),
                        status: "complete".into(),
                        error: None,
                    },
                ),
            ],
            latest_seq: 3,
            truncated: false,
            epoch: Some("ep-1".into()),
        }),
    );

    // Reconciled cleanly: user prompt + assistant answer present, draft cleared, submit Idle.
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert_eq!(chat.composer(), "");
    assert_eq!(chat.last_seq(), 3);
    assert_eq!(chat.transcript().len(), 2);
    assert_eq!(chat.transcript()[0].role, Role::User);
    assert_eq!(chat.transcript()[0].content, "Important transfer");
    assert_eq!(chat.transcript()[1].role, Role::Assistant);
    assert_eq!(chat.transcript()[1].content, "Accepted and done.");
    assert_eq!(chat.transcript()[1].status, MessageStatus::Complete);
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
    let mut harness = Harness::builder().build_state(
        |ui, state: &mut ui::AppState| ui::show(ui, state),
        ui::AppState {
            chat: Some(ChatSnapshot {
                lifecycle: SessionLifecycle::Disconnected,
                session_id: Some("s1".into()),
                epoch: Some("ep-1".into()),
                last_seq: 0,
                messages: Vec::new(),
                submit: SubmitState::Idle,
                last_error: Some("offline".into()),
                confirmed_seq: 0,
                confirmed_prompt: None,
            }),
            ..ui::AppState::default()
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
