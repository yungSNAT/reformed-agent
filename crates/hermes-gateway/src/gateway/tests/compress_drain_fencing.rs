use super::compress_fencing::{chat_msg, latest_user_text, sent_for, setup_fencing_gateway};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

struct SteerMockControl {
    steered: Mutex<Option<String>>,
}

impl ActiveSessionControl for SteerMockControl {
    fn steer(&self, message: &str) -> bool {
        *self.steered.lock().unwrap() = Some(message.to_string());
        true
    }

    fn take_steer(&self) -> Option<String> {
        self.steered.lock().unwrap().take()
    }
}

async fn install_cancellable_steer_handler(
    gw: &Arc<Gateway>,
    calls: Arc<Mutex<Vec<String>>>,
    entered: Arc<Notify>,
) {
    let gw_ref = gw.clone();
    gw.set_message_handler(Arc::new(move |msgs| {
        let (calls, entered, gw_ref) = (calls.clone(), entered.clone(), gw_ref.clone());
        Box::pin(async move {
            let text = latest_user_text(&msgs);
            calls.lock().unwrap().push(text.clone());
            if text.starts_with("cancel-") {
                let ctrl = Arc::new(SteerMockControl {
                    steered: Mutex::new(None),
                });
                gw_ref
                    .busy_sessions
                    .write()
                    .await
                    .attach_control("test:chat1", ctrl);
                entered.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(format!("ok:{text}"))
        })
    }))
    .await;
}

#[tokio::test]
async fn cancellation_preserves_steer_before_fifo_for_subsequent_turn() {
    let (gw, _, _) = setup_fencing_gateway("steer").await;
    let key = "test:chat1";
    let calls = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(Notify::new());
    install_cancellable_steer_handler(&gw, calls.clone(), entered.clone()).await;

    let gw_t1 = gw.clone();
    let t1 = tokio::spawn(async move {
        gw_t1
            .route_message(&chat_msg("chat1", "cancel-me", true))
            .await
    });
    entered.notified().await;
    gw.route_message(&chat_msg("chat1", "steered-first", true))
        .await
        .unwrap();
    gw.busy_sessions.write().await.queue_message(
        key,
        Gateway::incoming_to_busy_event(&chat_msg("chat1", "fifo-second", true), "fifo-second"),
    );
    t1.abort();
    assert!(t1.await.is_err());
    assert!(!gw.busy_sessions.read().await.is_active(key));
    assert_eq!(gw.busy_sessions.read().await.pending_len(key), 2);

    gw.route_message(&chat_msg("chat1", "fresh-third", true))
        .await
        .unwrap();
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        ["cancel-me", "steered-first", "fifo-second", "fresh-third"]
    );
}

#[tokio::test]
async fn cancellation_under_contended_busy_lock_releases_active_and_permit() {
    let (gw, _, _) = setup_fencing_gateway("steer").await;
    let key = "test:chat1";
    let calls = Arc::new(Mutex::new(Vec::new()));
    let entered = Arc::new(Notify::new());
    install_cancellable_steer_handler(&gw, calls, entered.clone()).await;

    let gw_t = gw.clone();
    let task = tokio::spawn(async move {
        gw_t.route_message(&chat_msg("chat1", "cancel-contended", true))
            .await
    });
    entered.notified().await;
    let busy_read = gw.busy_sessions.read().await;
    task.abort();
    assert!(task.await.is_err());
    drop(busy_read);
    while gw.busy_sessions.read().await.is_active(key) {
        tokio::task::yield_now().await;
    }
    assert!(gw
        .busy_sessions
        .write()
        .await
        .try_claim_compress(key)
        .is_some());
}

#[tokio::test]
async fn drain_continues_after_processing_error_and_early_exit_returning_first_error() {
    let (gw, _, sent) = setup_fencing_gateway("queue").await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (c_ref, e_tx, r_rx) = (calls.clone(), entered.clone(), release.clone());
    gw.set_message_handler(Arc::new(move |msgs| {
        let (c_ref, e_tx, r_rx) = (c_ref.clone(), e_tx.clone(), r_rx.clone());
        Box::pin(async move {
            let text = latest_user_text(&msgs);
            c_ref.lock().unwrap().push(text.clone());
            match text.as_str() {
                "fail-1" => {
                    e_tx.notify_one();
                    r_rx.notified().await;
                    Err(GatewayError::Platform("err-1".into()))
                }
                "fail-4" => Err(GatewayError::Platform("err-4".into())),
                _ => Ok(format!("ok:{text}")),
            }
        })
    }))
    .await;

    let gw_t1 = gw.clone();
    let t1 = tokio::spawn(async move {
        gw_t1
            .route_message(&chat_msg("chat1", "fail-1", true))
            .await
    });
    entered.notified().await;
    for text in ["/status", "ok-3", "fail-4"] {
        let ev = Gateway::incoming_to_busy_event(&chat_msg("chat1", text, true), text);
        gw.busy_sessions
            .write()
            .await
            .queue_message("test:chat1", ev);
    }
    release.notify_one();
    let err = t1.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("err-1"), "{err}");
    assert_eq!(*calls.lock().unwrap(), ["fail-1", "ok-3", "fail-4"]);
    assert!(sent_for(&sent, "chat1").iter().any(|m| m == "ok:ok-3"));
}

#[tokio::test]
async fn drain_yields_at_32_and_completes_all_33_turns() {
    let (gw, _, _) = setup_fencing_gateway("queue").await;
    let count = Arc::new(AtomicUsize::new(0));
    let (gw_ref, cnt) = (gw.clone(), count.clone());
    gw.set_message_handler(Arc::new(move |_| {
        let (gw_ref, cnt) = (gw_ref.clone(), cnt.clone());
        Box::pin(async move {
            if cnt.fetch_add(1, Ordering::SeqCst) == 0 {
                let mut busy = gw_ref.busy_sessions.write().await;
                for i in 1..33 {
                    let t = format!("turn-{i}");
                    busy.queue_message(
                        "test:chat1",
                        Gateway::incoming_to_busy_event(&chat_msg("chat1", &t, true), t),
                    );
                }
            }
            Ok("step".into())
        })
    }))
    .await;
    gw.route_message(&chat_msg("chat1", "turn-0", true))
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 33);
}

#[tokio::test]
async fn reset_preserves_live_permit_and_external_active_is_not_overwritten() {
    let mut coord = BusySessionCoordinator::default();
    let ev = |t: &str| MessageEvent::text(t, SessionSource::new("test", "c1", "dm"));
    let live = coord.try_claim_compress("s1").unwrap();
    assert_eq!(live.session_key(), "s1");
    let _ = coord.reset_session("s1");
    assert!(coord.try_claim_compress("s1").is_none());
    drop(live);
    let _ = coord.reset_session("s1");

    let p1 = coord.try_claim_compress("s1").unwrap();
    coord.mark_active("s1", None);
    assert!(matches!(
        coord.enter_turn_with_permit(p1, ev("a"), BusyInputMode::Queue),
        TurnAdmission::Handled(_)
    ));
    let p2 = coord.try_claim_compress("s2").unwrap();
    coord.mark_active("s2", None);
    assert!(matches!(
        coord.enter_owned_turn_with_permit(p2, ev("b"), BusyInputMode::Queue),
        TurnAdmission::Handled(_)
    ));
}

#[tokio::test]
async fn stale_generation_releases_turn_guard_and_compress_outcomes_format() {
    let (gw, sessions, _) = setup_fencing_gateway("queue").await;
    let key = "test:chat1";
    let rt_hold = gw.runtime_state.write().await;
    let gw_stale = gw.clone();
    let stale_task = tokio::spawn(async move {
        gw_stale
            .route_message(&chat_msg("chat1", "stale", true))
            .await
    });
    while !gw.busy_sessions.read().await.is_active(key) {
        tokio::task::yield_now().await;
    }
    sessions.reset_session(key).await;
    drop(rt_hold);
    stale_task.await.unwrap().unwrap();
    assert!(!gw.busy_sessions.read().await.is_active(key));

    assert!(gw
        .apply_command_result(
            &chat_msg("chat1", "/compress", true),
            key,
            GatewayCommandResult::CompressContext(String::new()),
            None,
            None,
        )
        .await
        .unwrap());
    assert!(
        Gateway::format_compression_outcome(CompressionOutcome::HistoryChanged).contains("changed")
    );
    assert!(
        Gateway::format_compression_outcome(CompressionOutcome::Unchanged).contains("Removed 0")
    );
    assert!(
        Gateway::format_compression_outcome(CompressionOutcome::Compressed {
            removed_messages: 3,
            summary_warning: Some("warn".into()),
        })
        .contains("warn")
    );
}
