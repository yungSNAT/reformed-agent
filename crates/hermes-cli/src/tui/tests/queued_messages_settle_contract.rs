// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// How often the chat said each of the 2 things it says of a redirect.
fn redirect_notices(app: &App) -> [usize; 2] {
    [
        "The reply ended before the agent read your redirect. It is now your next message.",
        "This reply left your redirect out of the conversation. It waits first in line until you press Enter.",
    ]
    .map(|notice| {
        app.ui_messages
            .iter()
            .filter(|entry| entry.message.content.as_deref() == Some(notice))
            .count()
    })
}

#[tokio::test]
async fn a_redirect_waits_again_when_the_reply_that_read_it_fails() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_redirect_waits_again_when_the_reply_that_read_it_fails",
    ) {
        return;
    }
    let answer = serde_json::json!({"role": "assistant", "content": "Answered"});
    for (end, kept) in [
        (interrupt_reply(answer, "stop"), true),
        (wiremock::ResponseTemplate::new(400), false),
    ] {
        let (mut app, _server) = interrupt_app(vec![interrupt_tool_call(), end]).await;
        let mut state = TuiState::default();
        let (events, mut lane) = mpsc::unbounded_channel();
        let task = spawn_tui_direct_agent_turn(&mut app, &mut state, "one", events).unwrap();
        queue_enter(&mut app, &mut state, "two");
        queue_enter(&mut app, &mut state, "/steer use tabs");
        // A process that dies now loses nothing.
        assert_eq!(queue_draft(&app).as_deref(), Some("use tabs\n\ntwo"));
        assert!(queue_shows(&state, "1 waiting: two"));

        task.await.unwrap();
        while state.processing {
            let event = lane.recv().await.expect("the turn reports its end");
            process_stream_lane_event(&mut app, &mut state, event);
        }
        assert_eq!(state.status_message.starts_with("Error: "), !kept);
        assert_eq!(redirect_notices(&app), [0, usize::from(!kept)]);
        let unsent = if kept { "two" } else { "use tabs\n\ntwo" };
        assert_eq!(queue_draft(&app).as_deref(), Some(unsent));
        assert_eq!(queue_send(&mut app, &mut state), kept);
        if !kept {
            queue_enter(&mut app, &mut state, "");
            assert!(queue_send(&mut app, &mut state));
            assert_eq!(conversation(&app).pop().unwrap().1, "use tabs");
            assert_eq!(queue_draft(&app).as_deref(), Some("two"));
        }
    }
}

#[tokio::test]
async fn only_redirects_that_the_conversation_holds_are_forgotten() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::only_redirects_that_the_conversation_holds_are_forgotten",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let output = |text: &str| Message::tool_result("call-1", text);
    let given = |text| output(&format!("Done{}", hermes_agent::format_steer_marker(text)));
    let both = given("use tabs\nthen test");
    for (messages, compressed, unsent, notices) in [
        (vec![both.clone()], vec![], "stop there\n\ntwo", [1, 0]),
        (vec![], vec![vec![both]], "stop there\n\ntwo", [1, 0]),
        (
            vec![given("use tabs")],
            vec![],
            "then test\n\nstop there\n\ntwo",
            [0, 1],
        ),
        // A tool's own words are not the user's.
        (
            vec![output("use tabs then test")],
            vec![],
            "use tabs\n\nthen test\n\nstop there\n\ntwo",
            [0, 1],
        ),
    ] {
        app.interrupt_controller.clear_interrupt();
        app.ui_messages.clear();
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, "two");
        queue_enter(&mut app, &mut state, "/steer use tabs");
        queue_enter(&mut app, &mut state, "/steer then test");
        assert!(app.agent.interrupt.take_steer().is_some());
        queue_enter(&mut app, &mut state, "/steer stop there");

        let end = Event::AgentRunComplete {
            result: Ok(AgentResult {
                messages,
                compressed_transcripts: compressed,
                finished_naturally: true,
                ..AgentResult::default()
            }),
            elapsed_secs: 0.5,
        };
        process_stream_lane_event(&mut app, &mut state, end);
        assert_eq!(queue_draft(&app).as_deref(), Some(unsent));
        assert_eq!(redirect_notices(&app), notices, "{unsent}");
        // What the agent may have read does not go by itself.
        assert_eq!(
            queue_send(&mut app, &mut state),
            notices == [1, 0],
            "{unsent}"
        );
    }
}

#[tokio::test]
async fn a_stop_gives_back_every_redirect_once() {
    if !crate::isolated_test_profile::enter("tui::tests::a_stop_gives_back_every_redirect_once") {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(&mut app, &mut state, "two");
    queue_enter(&mut app, &mut state, "/steer use tabs");
    assert!(app.agent.interrupt.take_steer().is_some());
    queue_enter(&mut app, &mut state, "/steer then test");
    queue_enter(&mut app, &mut state, "/steer stop there");
    let (_events, mut lane) = mpsc::unbounded_channel();
    let mut task = Some(tokio::spawn(std::future::pending()));

    handle_ctrl_c(&mut app, &mut state, &mut task, &mut lane, Instant::now()).await;
    assert!(app.running && !state.processing);
    assert_eq!(
        queue_draft(&app).as_deref(),
        Some("use tabs\n\nthen test\nstop there\n\ntwo")
    );
    assert!(queue_shows(&state, "3 not sent: use tabs"));
    assert_eq!(redirect_notices(&app), [0, 1]);
    assert!(!queue_send(&mut app, &mut state));
}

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
    app.pending_image_hint = Some("heron.png".to_string());

    let failed = Event::ManagedAppRunComplete {
        result: Err("the voters failed".to_string()),
        elapsed_secs: 0.5,
    };
    process_stream_lane_event(&mut app, &mut state, failed);
    let prompts: Vec<_> = conversation(&app)
        .into_iter()
        .map(|entry| entry.1)
        .collect();
    assert_eq!(prompts, ["one", "[IMAGE_HINT] path=heron.png\ntwo"]);
    assert_eq!(app.pending_image_hint, None);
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

/// Stops a reply to `one` with `two` waiting, then runs `command` as the interface does.
async fn settle_command(app: &mut App, command: &str, now: Instant) -> TuiState {
    app.messages = vec![Message::user("one")];
    let mut state = TuiState::default();
    state.begin_processing_cycle("fixture");
    queue_enter(app, &mut state, "two");
    state.finish_processing_cycle("⏹ interrupted after");
    let draft_saved = persist_tui_composer_draft(app, &mut state);
    let earlier = queued_messages::Conversation::of(app);
    let result = app.handle_input(command).await;
    finish_slash_command(app, &mut state, result, &earlier, draft_saved, now);
    state
}

/// Whether the interface acts on `code` when it comes at `now`.
fn key_passes(state: &mut TuiState, code: KeyCode, now: Instant) -> bool {
    let key = KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
    approval_prompt::intercept(TerminalEvent::Key(key), state, now).is_some()
}

#[tokio::test]
async fn enter_rests_after_a_command_returns_messages_to_the_composer() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::enter_rests_after_a_command_returns_messages_to_the_composer",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let rest = Duration::from_millis(500);
    let soon = rest - Duration::from_millis(1);
    let mut now = Instant::now();
    let mut state = settle_command(&mut app, "/reset", now).await;
    assert_eq!((state.input.as_str(), state.cursor_position), ("two", 3));
    assert_eq!(
        state.status_message,
        "The conversation changed. The messages that waited are in the composer; nothing was sent."
    );
    assert_eq!(queued_messages::summary(&state), None);

    // A second or a held Enter would send them, and Esc would clear them.
    for code in [KeyCode::Enter, KeyCode::Esc, KeyCode::Enter] {
        now += soon;
        assert!(!key_passes(&mut state, code, now));
    }
    // So would the Enter that ends a line typed straight after the command.
    for _ in 0..3 {
        now += soon;
        assert!(key_passes(&mut state, KeyCode::Char('a'), now));
    }
    now += soon;
    let paste = TerminalEvent::Paste("text".to_string());
    assert!(approval_prompt::intercept(paste, &mut state, now).is_some());
    now += soon;
    assert!(!key_passes(&mut state, KeyCode::Enter, now));
    now += rest;
    assert!(key_passes(&mut state, KeyCode::Char('a'), now));
    assert!(key_passes(&mut state, KeyCode::Enter, now));

    // Nothing changed, so nothing rests.
    let mut state = settle_command(&mut app, "/status", now).await;
    assert!(key_passes(&mut state, KeyCode::Enter, now));
    assert_eq!(state.status_message, "");
    assert!(queue_shows(&state, "1 not sent: two"));
}

#[tokio::test]
async fn waiting_messages_survive_a_new_session_when_the_draft_cannot_be_saved() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::waiting_messages_survive_a_new_session_when_the_draft_cannot_be_saved",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let now = Instant::now();
    let first_session = app.session_id.clone();
    let mut state = settle_command(&mut app, "/new", now).await;
    assert_ne!(app.session_id, first_session);
    assert_eq!(state.input, "");
    assert_eq!(
        state.status_message,
        "The messages that waited were not sent. They are the unsent draft of the earlier conversation."
    );
    assert_eq!(queue_draft(&app), None);
    assert!(key_passes(&mut state, KeyCode::Enter, now));

    let drafts = app.state_root.join("composer-drafts.json");
    std::fs::write(&drafts, "{").unwrap();
    let mut state = settle_command(&mut app, "/new", now).await;
    assert_eq!((state.input.as_str(), state.cursor_position), ("two", 3));
    assert_eq!(
        state.status_message,
        "The messages that waited could not be saved. They are in the composer; nothing was sent."
    );
    assert_eq!(queued_messages::summary(&state), None);
    assert!(!key_passes(&mut state, KeyCode::Enter, now));
    assert_eq!(std::fs::read_to_string(&drafts).unwrap(), "{");

    // Text that was only typed becomes the new session's draft.
    std::fs::remove_file(&drafts).unwrap();
    let earlier = queued_messages::Conversation::of(&app);
    let result = app.handle_input("/new").await;
    let mut state = TuiState {
        input: "typed".to_string(),
        ..TuiState::default()
    };
    finish_slash_command(&mut app, &mut state, result, &earlier, false, now);
    assert_eq!(state.input, "typed");
    assert_eq!(queue_draft(&app).as_deref(), Some("typed"));
}

#[tokio::test]
async fn an_undone_prompt_returns_to_the_composer_alone() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::an_undone_prompt_returns_to_the_composer_alone",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let now = Instant::now();
    let mut state = settle_command(&mut app, "/undo", now).await;
    assert!(app.messages.is_empty());
    assert!(!key_passes(&mut state, KeyCode::Enter, now));
    assert_eq!((state.input.as_str(), state.cursor_position), ("one", 3));
    assert_eq!(
        state.status_message,
        "Prompt restored for editing. Press Enter to send."
    );
    assert!(queue_shows(&state, "1 not sent: two"));
    assert_eq!(queue_draft(&app).as_deref(), Some("two\n\none"));

    // Loading a conversation over the empty one gives the waiting message back.
    let earlier = queued_messages::Conversation::of(&app);
    let mut loaded = TuiState::default();
    loaded.begin_processing_cycle("fixture");
    queue_enter(&mut app, &mut loaded, "two");
    app.messages = vec![Message::user("elsewhere")];
    finish_slash_command(&mut app, &mut loaded, Ok(()), &earlier, true, now);
    assert_eq!(loaded.input, "two");
    assert_eq!(queued_messages::summary(&loaded), None);

    // In another session, the waiting messages stay behind all the same.
    let mut earlier = queued_messages::Conversation::of(&app);
    earlier.session_id = "earlier".to_string();
    app.messages = vec![Message::user("one")];
    app.undo_last();
    finish_slash_command(&mut app, &mut state, Ok(()), &earlier, true, Instant::now());
    assert_eq!(state.input, "one");
    assert_eq!(queued_messages::summary(&state), None);
    assert!(state.status_message.contains("the earlier conversation"));
}

#[tokio::test]
async fn a_command_that_changes_no_prompt_keeps_the_queue() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_command_that_changes_no_prompt_keeps_the_queue",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(&mut app, &mut state, "two");
    app.messages.clear();
    let earlier = queued_messages::Conversation::of(&app);
    let failed = Err(AgentError::Config("no such thing".to_string()));
    finish_slash_command(&mut app, &mut state, failed, &earlier, true, Instant::now());
    assert!(queue_shows(&state, "1 not sent: two"));
    assert_eq!(state.input, "");
    let error = "Error: Configuration error: no such thing";
    assert_eq!(state.status_message, error);
    assert!(queue_said(&app, error));
    assert!(state.recent_activity.join("\n").contains("✖ failed after"));
}

#[tokio::test]
async fn a_draft_returns_only_when_a_command_changed_the_session() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_draft_returns_only_when_a_command_changed_the_session",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    app.persist_current_composer_draft("half a thought")
        .unwrap();
    let mut earlier = queued_messages::Conversation::of(&app);
    let now = Instant::now();
    for (session, input, status) in [
        (app.session_id.clone(), "", ""),
        (
            "earlier".to_string(),
            "half a thought",
            "Restored unsent composer draft for this session.",
        ),
    ] {
        earlier.session_id = session;
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        state.status_message = "Running /resume…".to_string();
        finish_slash_command(&mut app, &mut state, Ok(()), &earlier, true, now);
        assert!(!state.processing);
        assert_eq!(
            (state.input.as_str(), state.status_message.as_str()),
            (input, status)
        );
        let rests = !key_passes(&mut state, KeyCode::Enter, now);
        assert_eq!(rests, !input.is_empty());
    }
}
