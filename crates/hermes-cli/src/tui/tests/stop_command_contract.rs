// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test(flavor = "multi_thread")]
async fn the_stop_command_ends_a_running_tool_and_keeps_the_chat_and_unsent_text() {
    use hermes_core::MessageRole::{Tool, User};
    if !crate::isolated_test_profile::enter(
        "tui::tests::the_stop_command_ends_a_running_tool_and_keeps_the_chat_and_unsent_text",
    ) {
        return;
    }
    let answer = serde_json::json!({"role": "assistant", "content": "Next answer"});
    let (mut app, _server) =
        interrupt_app(vec![interrupt_tool_call(), interrupt_reply(answer, "stop")]).await;
    let (mut starts, ends) = install_endless_tool(&app);
    let mut state = TuiState::default();
    let (events, mut lane) = mpsc::unbounded_channel();
    let mut task = spawn_tui_direct_agent_turn(&mut app, &mut state, "use the tool", events);
    starts.recv().await.expect("the tool started");

    for typed in ["/stop now", "stop", "/retry", ""] {
        state.input = typed.to_string();
        assert!(!queued_messages::submit_stop(&mut app, &mut state, &mut task, &mut lane).await);
        assert_eq!(state.input, typed);
        assert!(task.is_some() && state.processing, "{typed}");
    }
    queue_enter(&mut app, &mut state, "two");
    state.input = "half typed".to_string();
    state.put_before_message(" /STOP ".to_string());

    assert!(queued_messages::submit_stop(&mut app, &mut state, &mut task, &mut lane).await);
    assert_eq!(ends.try_recv(), Ok(false), "the tool has ended");
    assert!(app.running && task.is_none() && !state.processing);
    assert_eq!(stop_notices(&app), 1);
    let kept = conversation(&app);
    assert!(kept.contains(&(User, "use the tool".to_string())), "{kept:?}");
    assert!(
        kept.iter().any(|(role, text)| *role == Tool && text.contains("stopped by the user")),
        "{kept:?}"
    );
    assert_eq!(state.input, "half typed");
    assert_eq!(queue_draft(&app).as_deref(), Some("two\n\nhalf typed"));
    assert!(!queue_send(&mut app, &mut state), "waiting messages are held");
    // The rest counts from the end of the stop, which can take a second.
    let rested = state.stopped_at.unwrap() + Duration::from_millis(500);
    let resting = rested - Duration::from_millis(1);
    assert!(!key_passes(&mut state, KeyCode::Enter, resting));

    // A Ctrl+C that was meant for the same turn does not close the chat.
    handle_ctrl_c(&mut app, &mut state, &mut task, &mut lane, Instant::now()).await;
    assert!(app.running);

    // With nothing running, the command goes the usual way.
    state.input = "/stop".to_string();
    assert!(!queued_messages::submit_stop(&mut app, &mut state, &mut task, &mut lane).await);
    assert_eq!(state.input, "/stop");
    assert_eq!(stop_notices(&app), 1);

    assert_eq!(
        complete_direct_turn(&mut app, &mut state, "carry on").await,
        "Next answer"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_enter_after_the_stop_command_does_not_send_a_waiting_message() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_second_enter_after_the_stop_command_does_not_send_a_waiting_message",
    ) {
        return;
    }
    let (mut app, _server) = interrupt_app(vec![interrupt_tool_call()]).await;
    let (mut starts, _ends) = install_endless_tool(&app);
    let mut state = TuiState::default();
    let (events, mut lane) = mpsc::unbounded_channel();
    let mut task = spawn_tui_direct_agent_turn(&mut app, &mut state, "use the tool", events);
    starts.recv().await.expect("the tool started");
    queue_enter(&mut app, &mut state, "two");
    state.input = "/stop".to_string();

    assert!(queued_messages::submit_stop(&mut app, &mut state, &mut task, &mut lane).await);
    assert_eq!(state.input, "");
    let rested = state.stopped_at.unwrap() + Duration::from_millis(500);
    // New text does not start the rest again.
    let typed = rested - Duration::from_millis(1);
    assert!(key_passes(&mut state, KeyCode::Char('a'), typed));
    assert!(key_passes(&mut state, KeyCode::Enter, rested));
    let stopped = state.stopped_at.unwrap();
    assert!(!key_passes(&mut state, KeyCode::Enter, stopped));
    assert!(queue_shows(&state, "1 not sent: two"));
}
