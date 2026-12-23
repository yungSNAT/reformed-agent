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

    gateway
        .background_tasks
        .complete(&elsewhere[0], "done".into());
    say("/btw ninth").await;
    assert_eq!(gateway.background_tasks.list_tasks(&owner).len(), 2);
}
