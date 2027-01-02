// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test]
async fn gateway_reads_the_next_message_whilst_a_turn_runs() {
    if !crate::isolated_test_profile::enter(
        "tests::gateway_reads_the_next_message_whilst_a_turn_runs",
    ) {
        return;
    }
    let mut dm = DmManager::with_ignore_behavior();
    dm.authorize_user_for_platform("ntfy", "fixture-sender");
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        dm,
        hermes_gateway::gateway::GatewayConfig::default(),
    ));
    let second_ran = Arc::new(tokio::sync::Notify::new());
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (signal, seen) = (second_ran.clone(), order.clone());
    gateway
        .set_message_handler_with_context(Arc::new(move |_, context| {
            let (signal, seen) = (signal.clone(), seen.clone());
            Box::pin(async move {
                if context.chat_id == "first" {
                    signal.notified().await;
                } else {
                    signal.notify_one();
                }
                seen.lock().unwrap().push(context.chat_id);
                Ok("done".to_string())
            })
        }))
        .await;
    let (send, recv) = mpsc::channel(2);
    for chat_id in ["first", "second"] {
        send.send(GatewayIncomingMessage {
            platform: "ntfy".into(),
            chat_id: chat_id.into(),
            user_id: "fixture-sender".into(),
            text: "hello".into(),
            message_id: Some(chat_id.into()),
            thread_id: None,
            is_dm: true,
        })
        .await
        .unwrap();
    }
    drop(send);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_gateway_incoming_loop(gateway, recv),
    )
    .await
    .expect("the second message must not wait for the first turn");
    assert_eq!(*order.lock().unwrap(), ["second", "first"]);
}

#[test]
fn an_interrupted_turn_does_not_repeat_the_reply_of_an_earlier_one() {
    let mut result = hermes_core::AgentResult {
        messages: vec![
            hermes_core::Message::user("one"),
            hermes_core::Message::assistant("first reply"),
            hermes_core::Message::user("two"),
        ],
        interrupted: true,
        ..Default::default()
    };
    assert_eq!(gateway_turn_reply(&result), "");
    result
        .messages
        .extend([
            hermes_core::Message::assistant("half an answer"),
            hermes_core::Message::system("note"),
        ]);
    assert_eq!(gateway_turn_reply(&result), "half an answer");
    result.messages.truncate(3);
    result.interrupted = false;
    assert_eq!(gateway_turn_reply(&result), "first reply");
}

#[cfg(feature = "gateway-homeassistant")]
#[tokio::test]
async fn homeassistant_events_run_one_at_a_time() {
    if !crate::isolated_test_profile::enter("tests::homeassistant_events_run_one_at_a_time") {
        return;
    }
    let mut dm = DmManager::with_ignore_behavior();
    dm.authorize_user_for_platform("homeassistant", "fixture-sender");
    let gateway = Arc::new(Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        dm,
        hermes_gateway::gateway::GatewayConfig::default(),
    ));
    let steps = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = steps.clone();
    gateway
        .set_message_handler(Arc::new(move |messages| {
            let seen = seen.clone();
            let text = messages.last().and_then(|message| message.content.clone());
            Box::pin(async move {
                seen.lock().unwrap().push(format!("start {}", text.as_deref().unwrap()));
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                seen.lock().unwrap().push(format!("end {}", text.as_deref().unwrap()));
                Ok("done".to_string())
            })
        }))
        .await;
    let (send, recv) = mpsc::channel(2);
    for text in ["door", "light"] {
        send.send(GatewayIncomingMessage {
            platform: "homeassistant".into(),
            chat_id: "ha_events".into(),
            user_id: "fixture-sender".into(),
            text: text.into(),
            message_id: Some(text.into()),
            thread_id: None,
            is_dm: true,
        })
        .await
        .unwrap();
    }
    drop(send);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_homeassistant_inbound_loop(gateway.clone(), recv),
    )
    .await
    .expect("the loop drains its closed channel");
    assert_eq!(
        *steps.lock().unwrap(),
        ["start door", "end door", "start light", "end light"]
    );
}
