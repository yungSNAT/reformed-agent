// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::compress_fencing::setup_fencing_gateway;
use super::*;

/// A second chat on the same gateway cannot see, read or stop the first chat's task.
#[tokio::test]
async fn a_background_task_belongs_to_the_conversation_that_started_it() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_pair_behavior();
    dm.authorize_user("user1");
    let gateway = Gateway::new(sessions.clone(), dm, GatewayConfig::default());
    let adapter = Arc::new(TestAdapter {
        messages: sent.clone(),
    });
    gateway.register_adapter("test", adapter).await;
    let finish = Arc::new(tokio::sync::Notify::new());
    let gate = finish.clone();
    gateway
        .set_message_handler(Arc::new(move |_| {
            let gate = gate.clone();
            Box::pin(async move {
                gate.notified().await;
                Ok("fixture result".into())
            })
        }))
        .await;
    let say = async |chat: &str, text: &str| {
        let message = IncomingMessage {
            chat_id: chat.into(),
            ..test_incoming(text)
        };
        gateway.route_message(&message).await.unwrap();
        let sent = std::mem::take(&mut *sent.lock().unwrap());
        sent.into_iter().map(|(_, text)| text).collect::<String>()
    };

    say("chat1", "/background fixture plan").await;
    let owner = sessions.compose_session_key("test", "chat1", "user1");
    let id = gateway.background_tasks.list_tasks(&owner)[0].0.clone();

    assert_eq!(
        say("chat2", "/background list").await,
        "No background tasks."
    );
    for command in ["status", "cancel"] {
        let reply = say("chat2", &format!("/background {command} {id}")).await;
        assert!(reply.contains("not found"), "{command}: {reply}");
    }
    for (chat, running) in [("chat1", 1), ("chat2", 0)] {
        let reply = say(chat, "/status").await;
        let expected = format!("running background tasks: {running}\n");
        assert!(reply.contains(&expected), "{chat}: {reply}");
    }
    say("chat2", "/stop").await;
    let status = say("chat1", &format!("/background status {id}")).await;
    assert_eq!(status, format!("Task {id} is running"));

    finish.notify_one();
    let done = async {
        while gateway.background_tasks.get_status(&owner, &id) != Some(TaskStatus::Completed) {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(2), done)
        .await
        .expect("the task finishes");
    // The finished task also posts its result to the first chat.
    let result = async {
        while sent.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(2), result)
        .await
        .expect("the first chat gets the result");
    let result = std::mem::take(&mut *sent.lock().unwrap());
    assert!(result.iter().all(|(chat, _)| chat == "chat1"), "{result:?}");
    let reply = say("chat2", &format!("/background status {id}")).await;
    assert_eq!(reply, format!("Task {id} not found"));
    assert!(say("chat1", "/background list")
        .await
        .contains("fixture plan"));
}

/// The gateway runs 8 tasks at once. A ninth is refused with a reply, whichever command starts it.
#[tokio::test]
async fn a_task_over_the_limit_is_refused_with_a_reply() {
    let (gateway, sessions, sent) = setup_fencing_gateway("queue").await;
    gateway
        .set_message_handler(Arc::new(|_| {
            Box::pin(std::future::pending::<Result<String, GatewayError>>())
        }))
        .await;
    let say = async |text: &str| {
        gateway.route_message(&test_incoming(text)).await.unwrap();
        std::mem::take(&mut *sent.lock().unwrap())
    };
    let elsewhere: Vec<_> = (1..8)
        .map(|n| {
            let prompt = format!("fixture {n}");
            gateway.background_tasks.submit("other", prompt).unwrap()
        })
        .collect();
    let owner = sessions.compose_session_key("test", "chat1", "user1");

    say("/background eighth").await;
    assert_eq!(gateway.background_tasks.list_tasks(&owner).len(), 1);

    let refusal = "\u{23f3} This background task did not start, because 8 are already running \
                   across all chats, which is the limit. Wait for one to finish, or use \
                   /background list to see this chat's tasks and /background cancel <task-id> \
                   to free a place. Then send your command again.";
    for command in ["/background ninth", "/bg ninth", "/btw ninth"] {
        assert_eq!(
            say(command).await,
            [("chat1".to_owned(), refusal.to_owned())],
            "{command}"
        );
    }
    assert_eq!(gateway.background_tasks.list_tasks(&owner).len(), 1);

    assert!(gateway
        .background_tasks
        .complete(&elsewhere[0], "done".into()));
    say("/btw ninth").await;
    assert_eq!(gateway.background_tasks.list_tasks(&owner).len(), 2);
}

/// `/background cancel` and `/stop` interrupt the run itself. Whatever it still returns is
/// dropped, and its place is free only once it has ended.
#[tokio::test]
async fn a_cancelled_run_is_interrupted_posts_nothing_and_then_frees_its_place() {
    for (stop, fails) in [(false, false), (false, true), (true, false), (true, true)] {
        let (gateway, sessions, sent) = setup_fencing_gateway("queue").await;
        let control = Arc::new(BusyControlProbe::default());
        let finish = Arc::new(tokio::sync::Notify::new());
        let (attached_tx, mut attached) = tokio::sync::mpsc::unbounded_channel();
        let (probe, gate) = (control.clone(), finish.clone());
        gateway
            .set_message_handler_with_context(Arc::new(move |_, context| {
                let (probe, gate, attached) = (probe.clone(), gate.clone(), attached_tx.clone());
                Box::pin(async move {
                    let registration = context.busy_control.unwrap();
                    attached.send(registration.attach(probe).await).unwrap();
                    gate.notified().await;
                    if fails {
                        Err(GatewayError::Platform("late failure".into()))
                    } else {
                        Ok("late answer".into())
                    }
                })
            }))
            .await;
        let say = async |chat: &str, text: &str| {
            let message = IncomingMessage {
                chat_id: chat.into(),
                ..test_incoming(text)
            };
            gateway.route_message(&message).await.unwrap();
            std::mem::take(&mut *sent.lock().unwrap())
        };
        let owner = sessions.compose_session_key("test", "chat1", "user1");
        // The conversation's own turn keeps its own control.
        let turn = Arc::new(BusyControlProbe::default());
        gateway
            .busy_sessions
            .write()
            .await
            .mark_active(&owner, Some(turn.clone()));

        say("chat1", "/background fixture plan").await;
        let started = tokio::time::timeout(Duration::from_secs(5), attached.recv()).await;
        assert_eq!(started, Ok(Some(true)));
        let id = gateway.background_tasks.list_tasks(&owner)[0].0.clone();
        for n in 1..8 {
            let prompt = format!("fixture {n}");
            gateway.background_tasks.submit("other", prompt).unwrap();
        }

        say("chat2", &format!("/background cancel {id}")).await;
        say("chat2", "/stop").await;
        assert!(control.interrupts.lock().unwrap().is_empty());

        let (command, reply) = if stop {
            ("/stop".to_owned(), "\u{23f9} Agent stopped.".to_owned())
        } else {
            (
                format!("/background cancel {id}"),
                format!("Cancelled background task {id}"),
            )
        };
        assert_eq!(say("chat1", &command).await, [("chat1".to_owned(), reply)]);
        assert_eq!(
            *control.interrupts.lock().unwrap(),
            ["User cancelled this background task."]
        );
        assert_eq!(turn.interrupts.lock().unwrap().len(), usize::from(stop));

        let next = || gateway.background_tasks.submit("other", "next".into());
        assert!(next().is_err(), "the run has not ended");
        finish.notify_one();
        let freed = async {
            while next().is_err() {
                tokio::task::yield_now().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), freed)
            .await
            .expect("the ended run frees its place");
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(
            gateway.background_tasks.get_status(&owner, &id),
            Some(TaskStatus::Cancelled)
        );
        assert_eq!(gateway.background_tasks.get_result(&owner, &id), None);
    }
}

#[test]
fn a_control_attached_after_the_cancel_interrupts_at_once() {
    let tasks = BackgroundTaskManager::new(1);
    let id = tasks.submit("chat", "fixture".into()).unwrap();
    let control = Arc::new(BusyControlProbe::default());
    assert!(tasks.cancel("chat", &id));
    assert!(tasks.attach_control(&id, control.clone()));
    assert_eq!(
        *control.interrupts.lock().unwrap(),
        ["User cancelled this background task."]
    );
    assert!(!tasks.attach_control("missing", control));
    assert!(!tasks.complete("missing", "answer".into()));
}

#[tokio::test]
async fn a_run_that_panics_reports_a_failure_and_frees_its_place() {
    let (gateway, sessions, sent) = setup_fencing_gateway("queue").await;
    gateway
        .set_message_handler(Arc::new(|_| panic!("fixture run panics")))
        .await;
    gateway
        .route_message(&test_incoming("/background fixture plan"))
        .await
        .unwrap();
    let owner = sessions.compose_session_key("test", "chat1", "user1");
    let id = gateway.background_tasks.list_tasks(&owner)[0].0.clone();
    let reported = async {
        while sent.lock().unwrap().len() < 2 {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), reported)
        .await
        .expect("the failure is reported");
    assert_eq!(
        sent.lock().unwrap()[1].1,
        format!(
            "\u{274c} Background task {id} failed: Platform error: The task stopped unexpectedly."
        )
    );
    for _ in 0..8 {
        let place = gateway.background_tasks.submit("other", "next".into());
        place.expect("the ended run holds no place");
    }
}

#[tokio::test]
async fn stop_all_drops_finished_tasks_and_keeps_running_ones() {
    let (gateway, _, _) = setup_fencing_gateway("queue").await;
    let tasks = &gateway.background_tasks;
    let done = tasks.submit("chat", "finished work".into()).unwrap();
    let live = tasks.submit("chat", "running work".into()).unwrap();
    assert!(tasks.complete(&done, "all good".into()));
    assert_eq!(tasks.get_result("chat", &done).as_deref(), Some("all good"));

    // The shutdown clean-up drops what finished before it, by the clock.
    let finished = jiff::Timestamp::now();
    while jiff::Timestamp::now() <= finished {
        std::hint::spin_loop();
    }
    gateway.stop_all().await.unwrap();
    assert_eq!(tasks.get_status("chat", &done), None);
    assert_eq!(tasks.get_status("chat", &live), Some(TaskStatus::Running));
}
