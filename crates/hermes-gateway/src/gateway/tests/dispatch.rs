// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::super::dispatch::{MessageDispatcher, MAX_CONCURRENT_TURNS};
use super::compress_fencing::{latest_user_text, sent_for, setup_fencing_gateway};
use super::*;
use std::future::Future;
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};

const LIMIT: Duration = Duration::from_secs(20);

fn message(chat_id: &str, text: &str) -> IncomingMessage {
    IncomingMessage {
        chat_id: chat_id.into(),
        message_id: Some(format!("{chat_id}-{text}")),
        ..test_incoming(text)
    }
}

async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, future)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    soon(what, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
}

/// An agent turn that ends when it is interrupted, as the real one does.
#[derive(Default)]
struct StoppableTurn {
    stopped: Notify,
    interrupts: Mutex<Vec<String>>,
}

impl ActiveSessionControl for StoppableTurn {
    fn interrupt(&self, message: &str) {
        self.interrupts.lock().unwrap().push(message.to_string());
        self.stopped.notify_one();
    }
}

/// `long` runs until it is interrupted and then has no reply. Other messages answer at once.
async fn stoppable_agent(gateway: &Gateway) -> (Arc<StoppableTurn>, Arc<Mutex<Vec<String>>>) {
    let turn = Arc::new(StoppableTurn::default());
    let started = Arc::new(Mutex::new(Vec::new()));
    let (control, seen) = (turn.clone(), started.clone());
    gateway
        .set_message_handler_with_context(Arc::new(move |messages, context| {
            let (control, seen) = (control.clone(), seen.clone());
            Box::pin(async move {
                let text = latest_user_text(&messages);
                if text != "long" {
                    seen.lock().unwrap().push(text.clone());
                    return Ok(format!("ok:{text}"));
                }
                let registration = context.busy_control.expect("busy control");
                assert!(registration.attach(control.clone()).await);
                seen.lock().unwrap().push(text);
                control.stopped.notified().await;
                Ok(String::new())
            })
        }))
        .await;
    (turn, started)
}

/// An agent whose turns each wait for a permit before they answer.
async fn gated_agent(gateway: &Gateway) -> (Arc<Semaphore>, Arc<Mutex<Vec<String>>>) {
    let gate = Arc::new(Semaphore::new(0));
    let started = Arc::new(Mutex::new(Vec::new()));
    let (wait, seen) = (gate.clone(), started.clone());
    gateway
        .set_message_handler(Arc::new(move |messages| {
            let (wait, seen) = (wait.clone(), seen.clone());
            Box::pin(async move {
                let text = latest_user_text(&messages);
                seen.lock().unwrap().push(text.clone());
                wait.acquire().await.unwrap().forget();
                Ok(format!("ok:{text}"))
            })
        }))
        .await;
    (gate, started)
}

fn saved_records(home: &std::path::Path) -> usize {
    std::fs::read_dir(crate::reply_recovery::records_dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_reaches_a_running_turn_and_the_stopped_turn_sends_nothing() {
    let (gateway, sessions, sent) = setup_fencing_gateway("interrupt").await;
    let (turn, started) = stoppable_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    dispatcher
        .dispatch(message("chat1", "long"), IncomingSender::human())
        .await;
    until("the turn starts", || !started.lock().unwrap().is_empty()).await;

    for command in ["/status", "/stop"] {
        dispatcher
            .dispatch(message("chat1", command), IncomingSender::human())
            .await;
    }
    soon("the stopped turn ends", dispatcher.finish()).await;

    assert_eq!(turn.interrupts.lock().unwrap().len(), 1);
    let replies = sent_for(&sent, "chat1");
    assert_eq!(replies.len(), 2, "{replies:?}");
    assert!(replies[0].contains("busy active: yes"), "{}", replies[0]);
    assert!(replies[1].contains("stopped"), "{}", replies[1]);
    let history = sessions.get_messages("test:chat1").await;
    assert_eq!(history.len(), 1, "no empty reply is kept: {history:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_reply_of_a_turn_nobody_stopped_is_still_sent() {
    let (gateway, sessions, sent) = setup_fencing_gateway("interrupt").await;
    gateway
        .set_message_handler(Arc::new(|_| Box::pin(async { Ok(String::new()) })))
        .await;
    gateway
        .route_message(&message("chat1", "hi"))
        .await
        .unwrap();
    assert_eq!(sent_for(&sent, "chat1"), [""]);
    assert_eq!(sessions.get_messages("test:chat1").await.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reply_that_a_stopped_turn_had_is_sent() {
    let (gateway, _, sent) = setup_fencing_gateway("interrupt").await;
    let busy = gateway.busy_sessions.clone();
    gateway
        .set_message_handler(Arc::new(move |_| {
            let busy = busy.clone();
            Box::pin(async move {
                busy.write().await.interrupt_active("test:chat1", "stop");
                Ok("half an answer".to_string())
            })
        }))
        .await;
    gateway
        .route_message(&message("chat1", "hi"))
        .await
        .unwrap();
    assert_eq!(sent_for(&sent, "chat1"), ["half an answer"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follow_up_interrupts_the_running_turn_and_runs_next() {
    let (gateway, _, sent) = setup_fencing_gateway("interrupt").await;
    let (turn, started) = stoppable_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway);
    dispatcher
        .dispatch(message("chat1", "long"), IncomingSender::human())
        .await;
    until("the turn starts", || !started.lock().unwrap().is_empty()).await;
    dispatcher
        .dispatch(message("chat1", "other"), IncomingSender::human())
        .await;
    soon("both turns end", dispatcher.finish()).await;
    assert_eq!(*turn.interrupts.lock().unwrap(), ["other"]);
    assert_eq!(*started.lock().unwrap(), ["long", "other"]);
    assert_eq!(sent_for(&sent, "chat1").last().unwrap(), "ok:other");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn messages_of_one_session_keep_their_order_and_other_chats_do_not_wait() {
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    let (gate, started) = gated_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway);
    let texts: Vec<_> = (0..20).map(|number| format!("m{number:02}")).collect();
    for text in &texts {
        dispatcher
            .dispatch(message("chat1", text), IncomingSender::human())
            .await;
    }
    dispatcher
        .dispatch(message("chat2", "elsewhere"), IncomingSender::human())
        .await;
    until("the other chat's turn starts", || {
        started
            .lock()
            .unwrap()
            .iter()
            .any(|text| text == "elsewhere")
    })
    .await;
    gate.add_permits(texts.len() + 1);
    soon("all turns end", dispatcher.finish()).await;
    let mut order = started.lock().unwrap().clone();
    order.retain(|text| text != "elsewhere");
    assert_eq!(order, texts);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turns_above_the_limit_wait_and_can_still_be_stopped() {
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    let (gate, started) = gated_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    for number in 0..MAX_CONCURRENT_TURNS {
        dispatcher
            .dispatch(
                message(&format!("c{number}"), "go"),
                IncomingSender::human(),
            )
            .await;
    }
    until("every place is taken", || {
        started.lock().unwrap().len() == MAX_CONCURRENT_TURNS
    })
    .await;

    dispatcher
        .dispatch(message("late", "late"), IncomingSender::human())
        .await;
    dispatcher
        .dispatch(message("late", "/stop"), IncomingSender::human())
        .await;
    soon("the waiting turn is stopped", async {
        while !gateway
            .busy_sessions
            .read()
            .await
            .was_interrupted("test:late")
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert_eq!(started.lock().unwrap().len(), MAX_CONCURRENT_TURNS);

    gate.add_permits(MAX_CONCURRENT_TURNS + 1);
    soon("all turns end", dispatcher.finish()).await;
    assert_eq!(started.lock().unwrap().last().unwrap(), "late");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_receive_loop_waits_once_too_many_messages_are_in_hand() {
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    let (gate, started) = gated_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::with_max_routes(gateway, 2);
    for chat in ["a", "b"] {
        soon(
            "a message below the limit",
            dispatcher.dispatch(message(chat, chat), IncomingSender::human()),
        )
        .await;
    }
    {
        let third = dispatcher.dispatch(message("c", "c"), IncomingSender::human());
        tokio::pin!(third);
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut third)
            .await
            .is_err());
        gate.add_permits(1);
        soon("a place is free", third).await;
    }
    gate.add_permits(2);
    soon("all turns end", dispatcher.finish()).await;
    assert_eq!(started.lock().unwrap().len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_that_still_waits_at_shutdown_leaves_a_notice_for_the_restart() {
    let home = tempfile::tempdir().unwrap();
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    gateway.enable_reply_recovery(home.path(), |_| false);
    let (_gate, started) = gated_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    for text in ["running", "waiting", "/queue later", "/status"] {
        dispatcher
            .dispatch(message("chat1", text), IncomingSender::human())
            .await;
    }
    // One for the turn, one for each follow-up, and none for a command that acts at once.
    until("one record per unanswered message", || {
        !started.lock().unwrap().is_empty() && saved_records(home.path()) == 3
    })
    .await;
    soon("the follow-ups are queued", async {
        while gateway.busy_sessions.read().await.pending_len("test:chat1") < 2 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    drop(dispatcher);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(saved_records(home.path()), 3);
    assert_eq!(*started.lock().unwrap(), ["running"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handled_message_leaves_no_record() {
    let home = tempfile::tempdir().unwrap();
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    gateway.enable_reply_recovery(home.path(), |_| false);
    let (gate, started) = gated_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    // The second one is a redelivery, which never gets a turn.
    for text in ["one", "one", "two"] {
        dispatcher
            .dispatch(message("chat1", text), IncomingSender::human())
            .await;
    }
    gate.add_permits(2);
    soon("all turns end", dispatcher.finish()).await;
    assert_eq!(*started.lock().unwrap(), ["one", "two"]);
    assert_eq!(saved_records(home.path()), 0);
    assert!(gateway.waiting_messages.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_turn_takes_only_its_own_waiting_record() {
    let home = tempfile::tempdir().unwrap();
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    gateway.enable_reply_recovery(home.path(), |_| false);
    let (_gate, started) = gated_agent(&gateway).await;
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    for text in ["first", "second"] {
        dispatcher
            .dispatch(message("chat1", text), IncomingSender::human())
            .await;
    }
    until("the first turn starts", || {
        !started.lock().unwrap().is_empty()
    })
    .await;
    let waiting = |gateway: &Gateway| -> Vec<Option<String>> {
        let waiting = gateway.waiting_messages.lock().unwrap();
        let session = &waiting["test:chat1"];
        session.record_ids()
    };
    assert_eq!(waiting(&gateway), [Some("chat1-second".to_string())]);
    gateway.stop_waiting("test:chat1", Some("unknown")).await;
    assert_eq!(waiting(&gateway).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_gets_no_record() {
    let home = tempfile::tempdir().unwrap();
    let mut dm = DmManager::with_ignore_behavior();
    dm.authorize_user_for_platform("test", "user1");
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        dm,
        GatewayConfig::default(),
    ));
    gateway.enable_reply_recovery(home.path(), |_| false);
    let sender = IncomingSender::human();
    let known = message("chat1", "hi");
    let stranger = IncomingMessage {
        user_id: "stranger".into(),
        ..known.clone()
    };
    assert!(gateway.is_kept_waiting(&known, sender).await);
    assert!(!gateway.is_kept_waiting(&stranger, sender).await);
    for (text, kept) in [
        ("/steer that way", true),
        ("/queue more", true),
        ("/compress", false),
    ] {
        let command = message("chat1", text);
        assert_eq!(
            gateway.is_kept_waiting(&command, sender).await,
            kept,
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_stop_before_the_turn_has_its_control_is_delivered_with_the_control() {
    let mut busy = BusySessionCoordinator::default();
    assert!(!busy.was_interrupted("s"));
    busy.mark_active("s", None);
    assert!(!busy.was_interrupted("s"));
    busy.interrupt_active("s", "stop now");
    assert!(busy.was_interrupted("s"));
    let control = Arc::new(BusyControlProbe::default());
    assert!(busy.attach_control("s", control.clone()));
    assert_eq!(*control.interrupts.lock().unwrap(), ["stop now"]);

    for (mode, interrupted) in [
        (BusyInputMode::Interrupt, true),
        (BusyInputMode::Queue, false),
        (BusyInputMode::Steer, false),
    ] {
        busy.mark_active("s", None);
        let event = Gateway::incoming_to_busy_event(&message("s", "follow-up"), "follow-up");
        assert!(busy.handle_busy_message("s", event, mode).queued);
        assert_eq!(busy.was_interrupted("s"), interrupted, "{mode:?}");
        let control = Arc::new(BusyControlProbe::default());
        busy.attach_control("s", control.clone());
        let expected: &[&str] = if interrupted { &["follow-up"] } else { &[] };
        assert_eq!(*control.interrupts.lock().unwrap(), expected, "{mode:?}");
    }
}

#[tokio::test]
async fn a_waiter_goes_on_once_another_turn_of_its_session_starts() {
    let mut busy = BusySessionCoordinator::default();
    let held = busy.try_claim_exclusive_turn("s").unwrap();
    let waiter = |busy: &mut BusySessionCoordinator| {
        soon(
            "the waiter",
            busy.try_claim_exclusive_turn("s")
                .unwrap_err()
                .wait_or_active(),
        )
    };
    let (first, second) = (waiter(&mut busy), waiter(&mut busy));
    busy.mark_active("other", None);
    tokio::pin!(first);
    assert!(futures::poll!(&mut first).is_pending());
    busy.mark_active("s", None);
    assert!(first.await.is_none());
    assert!(second.await.is_none());

    let third = waiter(&mut busy);
    drop(held);
    assert_eq!(third.await.unwrap().session_key(), "s");
}

/// The first of two queued follow-ups is running. A third message that waited for the
/// session in between must be read, so that it can interrupt or be queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_message_between_two_turns_does_not_wait_for_the_whole_next_turn() {
    let (gateway, _, sent) = setup_fencing_gateway("queue").await;
    let (gate, started) = gated_agent(&gateway).await;
    let held = gateway
        .busy_sessions
        .write()
        .await
        .try_claim_compress("test:chat1")
        .unwrap();
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    dispatcher
        .dispatch(message("chat1", "third"), IncomingSender::human())
        .await;
    dispatcher
        .dispatch(message("chat1", "/status"), IncomingSender::human())
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(sent_for(&sent, "chat1").is_empty(), "the order is kept");
    gateway
        .busy_sessions
        .write()
        .await
        .mark_active("test:chat1", None);
    until("the command is answered", || {
        sent_for(&sent, "chat1")
            .iter()
            .any(|text| text.contains("busy queued: 1"))
    })
    .await;
    assert!(started.lock().unwrap().is_empty());
    gateway
        .busy_sessions
        .write()
        .await
        .complete_active("test:chat1", ProcessingOutcome::Success);
    drop(held);
    gate.add_permits(2);
    dispatcher
        .dispatch(message("chat1", "fourth"), IncomingSender::human())
        .await;
    soon("the queue runs", dispatcher.finish()).await;
    assert_eq!(*started.lock().unwrap(), ["third", "fourth"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_that_waits_for_the_running_turn_does_not_hold_up_stop() {
    use hermes_tools::gateway_approval::{self, GatewayApprovalBinding};

    let (gateway, sessions, sent) = setup_fencing_gateway("interrupt").await;
    let (_, started) = stoppable_agent(&gateway).await;
    let admission = sessions
        .admit_session("test", "approval-chat", "user1", None)
        .await
        .unwrap();
    let key = "test:approval-chat";
    let mut dispatcher = MessageDispatcher::new(gateway);
    dispatcher
        .dispatch(message("approval-chat", "long"), IncomingSender::human())
        .await;
    until("the turn starts", || !started.lock().unwrap().is_empty()).await;
    let binding = GatewayApprovalBinding {
        session_key: key.to_string(),
        user_id: "user1".to_string(),
        generation: admission.generation,
        notify: gateway_approval::notify_with(|_| async { true }),
    };
    let params = serde_json::json!({"command": "echo fixture"});
    gateway_approval::authorise(&binding, "echo fixture", &params)
        .await
        .expect_err("the command waits for approval");
    for text in ["/approve", "/stop"] {
        dispatcher
            .dispatch(message("approval-chat", text), IncomingSender::human())
            .await;
    }
    soon("the stopped turn ends", dispatcher.finish()).await;
    gateway_approval::clear(key);
    assert!(sent_for(&sent, "approval-chat")
        .iter()
        .any(|text| text.contains("stopped")));
}

#[test]
fn a_reset_keeps_the_lock_of_a_session_that_is_still_held() {
    let mut busy = BusySessionCoordinator::default();
    let held = busy.try_claim_compress("s").unwrap();
    busy.reset_session("s");
    assert!(busy.try_claim_compress("s").is_none());
    drop(held);
    busy.reset_session("s");
    assert!(busy.try_claim_compress("s").is_some());
}
