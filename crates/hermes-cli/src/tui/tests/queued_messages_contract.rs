// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Presses Enter with `text` in the composer. Nothing may be sent straight away.
fn queue_enter(app: &mut App, state: &mut TuiState, text: &str) {
    state.input = text.to_string();
    assert!(!can_submit_input(app, state), "{text}");
}

fn queue_ctrl(app: &mut App, state: &mut TuiState, letter: char) {
    let key = KeyEvent::new(
        KeyCode::Char(letter),
        crossterm::event::KeyModifiers::CONTROL,
    );
    assert!(!state.handle_key(key, app));
}

/// Sends the next message, if one may go, on a lane that nobody reads.
fn queue_send(app: &mut App, state: &mut TuiState) -> bool {
    let (events, _lane) = mpsc::unbounded_channel();
    queued_messages::send_next(app, state, events)
        .map(|task| task.abort())
        .is_some()
}

fn queue_shows(state: &TuiState, text: &str) -> bool {
    queued_messages::summary(state).is_some_and(|summary| summary.contains(text))
}

fn queue_draft(app: &App) -> Option<String> {
    app.load_current_composer_draft().unwrap()
}

fn queue_said(app: &App, text: &str) -> bool {
    app.ui_messages.iter().any(|entry| {
        entry
            .message
            .content
            .as_deref()
            .is_some_and(|said| said.contains(text))
    })
}

/// The end of a reply to the first prompt, as the agent reports it.
fn queue_reply(app: &App, finished_naturally: bool, interrupted: bool) -> Event {
    Event::AgentRunComplete {
        result: Ok(AgentResult {
            messages: app.messages.clone(),
            finished_naturally,
            interrupted,
            ..AgentResult::default()
        }),
        elapsed_secs: 0.5,
    }
}

/// An app whose first prompt, `one`, is being answered.
async fn queue_app() -> (App, wiremock::MockServer, TuiState) {
    let answer = serde_json::json!({"role": "assistant", "content": "Answered"});
    let (mut app, server) = interrupt_app(vec![interrupt_reply(answer, "stop")]).await;
    app.messages.push(Message::user("one"));
    let mut state = TuiState::default();
    state.begin_processing_cycle("fixture");
    (app, server, state)
}

#[tokio::test(flavor = "multi_thread")]
async fn messages_typed_during_a_reply_are_sent_one_at_a_time_after_it() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::messages_typed_during_a_reply_are_sent_one_at_a_time_after_it",
    ) {
        return;
    }
    let answer = serde_json::json!({"role": "assistant", "content": "Answered"});
    let (mut app, _server) = interrupt_app(vec![interrupt_reply(answer, "stop")]).await;
    let mut state = TuiState::default();
    let (events, mut lane) = mpsc::unbounded_channel();
    let mut task = spawn_tui_direct_agent_turn(&mut app, &mut state, "one", events.clone());
    queue_enter(&mut app, &mut state, " two\nlines ");
    assert!(state.input.is_empty() && state.status_message.contains("waits"));
    queue_enter(&mut app, &mut state, "three");
    assert!(queue_shows(&state, "2 waiting: two lines"));
    assert!(
        queued_messages::send_next(&mut app, &mut state, events.clone()).is_none(),
        "the reply still runs"
    );

    for (sent, left) in [("two\nlines", Some("1 waiting: three")), ("three", None)] {
        task.take().expect("a turn runs").await.unwrap();
        while state.processing {
            let event = lane.recv().await.expect("the turn reports its end");
            process_stream_lane_event(&mut app, &mut state, event);
        }
        task = queued_messages::send_next(&mut app, &mut state, events.clone());
        assert!(task.is_some() && state.processing, "{sent}");
        assert_eq!(conversation(&app).pop().unwrap().1, sent);
        match left {
            Some(left) => assert!(queue_shows(&state, left)),
            None => assert_eq!(queued_messages::summary(&state), None),
        }
    }
    assert_eq!(queue_draft(&app), None);
}

#[tokio::test]
async fn messages_wait_for_enter_after_a_reply_that_did_not_end_normally() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::messages_wait_for_enter_after_a_reply_that_did_not_end_normally",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let mut managed = Box::new(app.clone());
    managed.last_run_interrupted = true;
    let ends = [
        queue_reply(&app, false, false),
        queue_reply(&app, true, true),
        Event::AgentRunComplete {
            result: Err("the provider failed".to_string()),
            elapsed_secs: 0.5,
        },
        Event::ManagedAppRunComplete {
            result: Ok(managed),
            elapsed_secs: 0.5,
        },
    ];
    for (label, end) in ends.into_iter().enumerate() {
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, "two");
        process_stream_lane_event(&mut app, &mut state, end);
        assert!(!queue_send(&mut app, &mut state), "{label}");
        assert!(
            queue_shows(&state, "1 not sent: two • Enter sends"),
            "{label}"
        );
        assert_eq!(queue_draft(&app).as_deref(), Some("two"), "{label}");

        // Enter submits typed text, and the waiting message stays where it is.
        state.input = "something else".to_string();
        assert!(can_submit_input(&mut app, &mut state), "{label}");
        assert!(!queue_send(&mut app, &mut state), "{label}");

        queue_enter(&mut app, &mut state, "  ");
        assert!(queue_send(&mut app, &mut state), "{label}");
        assert_eq!(conversation(&app).pop().unwrap().1, "two", "{label}");
    }
}

#[tokio::test]
async fn ctrl_c_holds_messages_even_when_the_reply_had_just_ended() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::ctrl_c_holds_messages_even_when_the_reply_had_just_ended",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    let (events, mut lane) = mpsc::unbounded_channel();
    queue_enter(&mut app, &mut state, "two");
    queue_enter(&mut app, &mut state, "/steer use tabs");
    assert!(events.send(queue_reply(&app, true, false)).is_ok());
    let mut task = Some(tokio::spawn(std::future::ready(())));

    handle_ctrl_c(&mut app, &mut state, &mut task, &mut lane, Instant::now()).await;
    assert!(app.running && !state.processing);
    assert!(!queue_send(&mut app, &mut state));
    // An interrupt would drop the redirect that the agent never read.
    assert!(queue_shows(&state, "2 not sent: use tabs"));
    assert!(queue_said(&app, "before the agent read your redirect"));
    assert_eq!(queue_draft(&app).as_deref(), Some("use tabs\n\ntwo"));
}

#[tokio::test]
async fn a_message_keeps_its_place_when_its_turn_cannot_start() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_message_keeps_its_place_when_its_turn_cannot_start",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(&mut app, &mut state, "two");
    let end = queue_reply(&app, true, false);
    process_stream_lane_event(&mut app, &mut state, end);
    app.force_model_rebuild_failure_for_test(&app.current_model.clone());
    assert!(app.refresh_agent_tool_snapshot().rebuild_error.is_some());
    assert!(!queue_send(&mut app, &mut state));
    assert!(queue_shows(&state, "1 not sent: two"));
    assert_eq!(queue_draft(&app).as_deref(), Some("two"));
}

#[tokio::test]
async fn waiting_messages_can_be_taken_back_newest_first() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::waiting_messages_can_be_taken_back_newest_first",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(&mut app, &mut state, "two");
    queue_enter(&mut app, &mut state, "three");

    // Text in the composer is never replaced.
    state.input = "typing".to_string();
    queue_ctrl(&mut app, &mut state, 'x');
    assert_eq!(state.input, "typing");
    assert!(queue_shows(&state, "2 waiting"));
    persist_tui_composer_draft(&app, &mut state);
    assert_eq!(queue_draft(&app).as_deref(), Some("two\n\nthree\n\ntyping"));

    // Typing alone is saved later, but no later than a stop.
    state.input = "typing on".to_string();
    persist_typed_composer_draft(&app, &mut state);
    assert_eq!(queue_draft(&app).as_deref(), Some("two\n\nthree\n\ntyping"));
    queued_messages::interrupt(&app, &mut state);
    assert_eq!(
        queue_draft(&app).as_deref(),
        Some("two\n\nthree\n\ntyping on")
    );
    app.interrupt_controller.clear_interrupt();
    state.input = "typing".to_string();

    // A search through earlier prompts takes nothing back either.
    state.input.clear();
    queue_ctrl(&mut app, &mut state, 'r');
    queue_ctrl(&mut app, &mut state, 'x');
    assert!(state.input.is_empty());
    assert!(queue_shows(&state, "2 waiting"));
    queue_ctrl(&mut app, &mut state, 'r');

    // Nor does the key in normal mode.
    state.mode = InputMode::Normal;
    queue_ctrl(&mut app, &mut state, 'x');
    assert!(state.input.is_empty());
    assert!(queue_shows(&state, "2 waiting"));
    state.mode = InputMode::Insert;

    queue_ctrl(&mut app, &mut state, 'x');
    assert_eq!((state.input.as_str(), state.cursor_position), ("three", 5));
    assert!(queue_shows(&state, "1 waiting: two"));

    // Clearing a line, as in a shell, throws no message away.
    state.input.clear();
    queue_ctrl(&mut app, &mut state, 'u');
    assert!(queue_shows(&state, "1 waiting: two"));
    queue_ctrl(&mut app, &mut state, 'x');
    assert_eq!(state.input, "two");
    assert_eq!(queued_messages::summary(&state), None);
    assert_eq!(queue_draft(&app).as_deref(), Some("two"));

    // With nothing waiting, the composer stays as it is.
    state.input.clear();
    queue_ctrl(&mut app, &mut state, 'x');
    assert!(state.input.is_empty());
}

#[tokio::test]
async fn a_redirect_reaches_the_running_reply_or_waits_first_in_line() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_redirect_reaches_the_running_reply_or_waits_first_in_line",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(&mut app, &mut state, "two");
    queue_enter(&mut app, &mut state, "/steer use tabs");
    assert!(state.input.is_empty() && state.status_message.contains("next tool call"));
    assert!(queue_shows(&state, "1 waiting: two"));
    // As the agent does after a tool call.
    assert_eq!(
        app.agent.interrupt.take_steer().as_deref(),
        Some("use tabs")
    );
    let output = format!("Done{}", hermes_agent::format_steer_marker("use tabs"));
    app.messages.push(Message::tool_result("call-1", output));

    // The reply ends before the agent reads this one.
    queue_enter(&mut app, &mut state, "/STEER clear the cache");
    let end = queue_reply(&app, true, false);
    process_stream_lane_event(&mut app, &mut state, end);
    assert!(queue_said(&app, "before the agent read your redirect"));
    assert!(queue_send(&mut app, &mut state));
    assert_eq!(conversation(&app).pop().unwrap().1, "clear the cache");
    assert!(queue_shows(&state, "1 waiting: two"));

    // A stopped reply takes no redirect, and a quorum could give it to 1 voter only.
    for managed in [false, true] {
        app.interrupt_controller.clear_interrupt();
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        if managed {
            state.managed_prompt = Some("ask the quorum".to_string());
        } else {
            app.interrupt_controller.interrupt(None);
        }
        queue_enter(&mut app, &mut state, "/steer use tabs");
        assert!(state.status_message.contains("cannot be redirected"));
        assert!(queue_shows(&state, "1 waiting: use tabs"));
        assert_eq!(app.interrupt_controller.take_steer(), None);
    }
}

#[tokio::test]
async fn commands_are_refused_during_a_reply_and_never_queued() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::commands_are_refused_during_a_reply_and_never_queued",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    for typed in [
        "/new",
        "/steer",
        "/steer clear",
        "/steer /quit",
        " /undo 2",
        "",
    ] {
        queue_enter(&mut app, &mut state, typed);
        assert_eq!(state.input, typed);
        assert!(state.status_message.contains("Still processing"), "{typed}");
        assert_eq!(queued_messages::summary(&state), None, "{typed}");
        assert_eq!(app.interrupt_controller.take_steer(), None, "{typed}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_path_typed_during_a_reply_waits_and_is_then_sent_as_text() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_path_typed_during_a_reply_waits_and_is_then_sent_as_text",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    let path = "/home/ana/error.log why?";
    add_quick_command(&mut app, "ops/image");
    queue_enter(&mut app, &mut state, path);
    for command in ["/quit", "/ops/image"] {
        queue_enter(&mut app, &mut state, command);
        assert!(state.status_message.contains("Still processing"), "{command}");
    }
    assert!(queue_shows(&state, "1 waiting: /home/ana"));

    // A managed turn reads its prompt as typed input, where a command would run.
    for managed in [false, true] {
        app.quorum_armed_once = managed;
        let end = queue_reply(&app, true, false);
        process_stream_lane_event(&mut app, &mut state, end);
        let (events, mut lane) = mpsc::unbounded_channel();
        let task = queued_messages::send_next(&mut app, &mut state, events);
        assert_eq!(state.managed_prompt.is_some(), managed);
        task.expect("a turn runs").await.unwrap();
        while state.processing {
            let event = lane.recv().await.expect("the turn reports its end");
            process_stream_lane_event(&mut app, &mut state, event);
        }
        assert!(app.running && !queue_said(&app, "Unknown command"));
        let sent = (hermes_core::MessageRole::User, path.to_string());
        assert!(conversation(&app).contains(&sent), "managed: {managed}");

        app.messages = vec![Message::user("one")];
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, path);
    }
}

#[tokio::test]
async fn plain_text_redirects_only_when_the_setting_is_steer() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::plain_text_redirects_only_when_the_setting_is_steer",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    for mode in [
        None,
        Some("queue"),
        Some("interrupt"),
        Some("wild"),
        Some("steer"),
    ] {
        std::sync::Arc::make_mut(&mut app.config)
            .display
            .busy_input_mode = mode.map(str::to_string);
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, "two");
        let redirected = app.interrupt_controller.take_steer().is_some();
        assert_eq!(redirected, mode == Some("steer"), "{mode:?}");
        assert_eq!(
            queued_messages::summary(&state).is_none(),
            redirected,
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn a_waiting_message_never_follows_the_user_to_another_conversation() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_waiting_message_never_follows_the_user_to_another_conversation",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    for command in ["/status", "/reset", "/new"] {
        app.messages = vec![Message::user("one"), Message::assistant("Answered")];
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, "two");
        state.finish_processing_cycle("✖ failed after");

        let first_session = app.session_id.clone();
        let earlier = queued_messages::Conversation::of(&app);
        commands::handle_slash_command(&mut app, command, &[])
            .await
            .unwrap();
        queued_messages::settle_conversation(&app, &mut state, &earlier, true);

        let stays = command == "/status";
        assert_eq!(queue_shows(&state, "1 not sent: two"), stays, "{command}");
        // A reset keeps the session, so its draft is the composer's again.
        assert_eq!(state.input == "two", command == "/reset", "{command}");
        assert_eq!(
            app.session_id != first_session,
            command == "/new",
            "{command}"
        );
        if !stays {
            assert!(
                state.status_message.contains("messages that waited"),
                "{command}"
            );
            assert!(!state.queued.send_oldest(), "{command}");
        }
        if command == "/new" {
            assert_eq!(queue_draft(&app), None);
            app.session_id = first_session;
        }
        assert_eq!(queue_draft(&app).as_deref(), Some("two"), "{command}");
    }

    // The same opening prompt does not make it the same conversation, but turns undone or added do.
    let of = |app: &mut App, prompts: &[&str]| {
        app.messages = prompts
            .iter()
            .map(|prompt| Message::user(*prompt))
            .collect();
        queued_messages::Conversation::of(app)
    };
    let earlier = of(&mut app, &["one", "two"]);
    for (prompts, stays) in [
        (vec!["one"], true),
        (vec!["one", "two", "three"], true),
        (vec!["one", "other"], false),
        (vec![], false),
    ] {
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        queue_enter(&mut app, &mut state, "waits");
        of(&mut app, &prompts);
        queued_messages::settle_conversation(&app, &mut state, &earlier, true);
        assert_eq!(queue_shows(&state, "waits"), stays, "{prompts:?}");
    }
}

#[tokio::test]
async fn the_composer_shows_how_many_messages_wait_and_the_next_one() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::the_composer_shows_how_many_messages_wait_and_the_next_one",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    queue_enter(
        &mut app,
        &mut state,
        "a message that is longer than its preview",
    );
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    for (processing, expected) in [
        (true, "1 waiting: a message that is"),
        (false, "• Enter sends • Ctrl+X edit last "),
    ] {
        state.processing = processing;
        terminal
            .draw(|frame| render(frame, &app, &mut state, &Theme::default_theme()))
            .unwrap();
        let screen: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains(expected), "{screen}");
    }
}
