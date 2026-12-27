// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test]
async fn a_managed_reply_sends_the_next_message_only_when_it_is_complete() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_managed_reply_sends_the_next_message_only_when_it_is_complete",
    ) {
        return;
    }
    for (finish_reason, finished) in [("length", false), ("stop", true)] {
        let answer = serde_json::json!({"role": "assistant", "content": "Answered"});
        let (mut app, _server) = interrupt_app(vec![interrupt_reply(answer, finish_reason)]).await;
        // The last run says nothing about this one.
        app.last_run_finished = !finished;
        app.submit_user_message("one").await.unwrap();
        assert_eq!(app.last_run_finished, finished, "{finish_reason}");

        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, "two");
        let done = Event::ManagedAppRunComplete {
            result: Ok(Box::new(app.clone())),
            elapsed_secs: 0.5,
        };
        process_stream_lane_event(&mut app, &mut state, done);
        assert_eq!(
            queue_send(&mut app, &mut state),
            finished,
            "{finish_reason}"
        );
        assert_eq!(queue_shows(&state, "1 not sent: two"), !finished);
    }
}

#[tokio::test]
async fn a_failed_managed_turn_keeps_its_prompt_once() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_failed_managed_turn_keeps_its_prompt_once",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(&mut app, &mut state, "two");
    let end = queue_reply(&app, true, false);
    process_stream_lane_event(&mut app, &mut state, end);
    app.quorum_armed_once = true;
    assert!(queue_send(&mut app, &mut state));
    assert_eq!(state.managed_prompt.as_deref(), Some("two"));
    assert_eq!(queue_draft(&app), None);
    queue_enter(&mut app, &mut state, "three");

    let failed = Event::ManagedAppRunComplete {
        result: Err("the voters failed".to_string()),
        elapsed_secs: 0.5,
    };
    process_stream_lane_event(&mut app, &mut state, failed);
    let prompts: Vec<_> = conversation(&app)
        .into_iter()
        .map(|entry| entry.1)
        .collect();
    assert_eq!(prompts, ["one", "two"]);
    assert_eq!(app.input_history, ["two"]);
    assert_eq!(app.history_index, 1);
    assert_eq!(state.managed_prompt, None);
    assert!(!app.quorum_armed_once);
    assert_eq!(state.status_message, "Error: the voters failed");
    let shown: Vec<_> = app
        .ui_messages
        .iter()
        .filter_map(|entry| entry.message.content.as_deref())
        .collect();
    assert_eq!(shown, ["Error: the voters failed"]);
    assert!(!queue_send(&mut app, &mut state));
    assert!(queue_shows(&state, "1 not sent: three"));
}
