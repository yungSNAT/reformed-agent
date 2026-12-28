// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

const PATH_MESSAGE: &str = "/home/ana/error.log what does this mean?";

/// `/ops/image` attaches `/tmp/quick.png`.
fn add_quick_command(app: &mut App, name: &str) {
    let mut config = (*app.config).clone();
    let quick = serde_json::json!({"type": "alias", "target": "/image /tmp/quick.png"});
    let quick = serde_json::from_value(quick).unwrap();
    config.quick_commands.insert(name.to_string(), quick);
    app.config = std::sync::Arc::new(config);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_starts_with_a_path_reaches_the_agent_as_text() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_message_that_starts_with_a_path_reaches_the_agent_as_text",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    for text in [PATH_MESSAGE, "/etc/hosts"] {
        let sent = (hermes_core::MessageRole::User, text.to_string());
        assert_eq!(parse_slash_parts(text), None);
        assert!(!try_handle_tui_slash_command(&mut app, &mut state, text).await);
        let answer = complete_direct_turn(&mut app, &mut state, text).await;
        assert_eq!(answer, "Answered");
        assert!(conversation(&app).contains(&sent), "{text}");

        app.messages.clear();
        app.handle_input(text).await.unwrap();
        assert!(conversation(&app).contains(&sent), "{text}");
        assert_eq!(conversation(&app).pop().unwrap().1, "Answered");
    }
}

#[tokio::test]
async fn commands_still_run_when_only_their_arguments_hold_slashes() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::commands_still_run_when_only_their_arguments_hold_slashes",
    ) {
        return;
    }
    let (mut app, server, _) = queue_app().await;
    let (events, _lane) = mpsc::unbounded_channel::<Event>();
    app.set_stream_handle(Some(events.into()));
    add_quick_command(&mut app, "ops/image");
    for (typed, image) in [
        ("/image /tmp/a.png", "/tmp/a.png"),
        ("/image\n/tmp/b.png", "/tmp/b.png"),
        ("/ops/image", "/tmp/quick.png"),
    ] {
        app.handle_input(typed).await.unwrap();
        assert_eq!(app.pending_image_hint(), Some(image), "{typed}");
    }
    app.handle_input("/nope /tmp/a.png").await.unwrap();
    assert!(queue_said(&app, "Unknown command: /nope."));
    for quit in ["/quit", " /exit "] {
        app.running = true;
        app.handle_input(quit).await.unwrap();
        assert!(!app.running, "{quit}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_image_message_is_a_picture_and_a_question() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::an_image_message_is_a_picture_and_a_question",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let folder = tempfile::tempdir().unwrap();
    let path = |name: &str| folder.path().join(name).to_str().unwrap().to_string();
    let (short, spaced) = (path("heron"), path("heron nest.png"));
    for file in [&short, &spaced] {
        std::fs::write(file, "").unwrap();
    }
    let question = "/tmp what is this?\n    keep: [the,  layout]";
    let sent = format!("[IMAGE_HINT] path={spaced}\n{question}");
    let plain = format!("/image {spaced} {question}");
    for typed in [&plain, &format!(" /image \"{spaced}\"\n{question} ")] {
        app.messages.clear();
        app.set_pending_image_hint("replaced.png".to_string());
        app.handle_input(typed).await.unwrap();
        let sent = (hermes_core::MessageRole::User, sent.clone());
        assert!(conversation(&app).contains(&sent), "{typed}");
        assert_eq!(app.pending_image_hint(), None, "{typed}");
    }

    let (missing, parent) = (path("missing.png"), folder.path().display());
    for typed in [
        format!("/image {spaced}"),
        format!("/image {missing} what is this?"),
        format!("/image {parent} what is this?"),
        format!("/images {short} what is this?"),
        "/image clear".to_string(),
        "/image".to_string(),
    ] {
        assert!(commands::is_slash_command(&typed, Some(&app.config)));
        assert_eq!(app.prepare_user_message(&typed), typed);
    }
    app.handle_input(&format!("/image \"{spaced}\""))
        .await
        .unwrap();
    assert_eq!(app.pending_image_hint(), Some(spaced.as_str()));

    assert!(!commands::is_slash_command(&plain, Some(&app.config)));
    add_quick_command(&mut app, "image");
    assert!(commands::is_slash_command(&plain, Some(&app.config)));
}

#[tokio::test]
async fn an_edited_prompt_may_start_with_a_path() {
    if !crate::isolated_test_profile::enter("tui::tests::an_edited_prompt_may_start_with_a_path") {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    app.messages.push(Message::assistant("Answered"));
    app.messages.push(Message::user("two"));
    app.persist_session_snapshot(None).unwrap();
    let mut state = TuiState::default();
    add_quick_command(&mut app, "ops/image");
    for (typed, prompts_left) in [("/help", 2), ("/ops/image", 2), (PATH_MESSAGE, 1)] {
        let picked = format!("2:{:016x}", backtrack::history_fingerprint(&app));
        state.backtrack_begin_edit(&app, &picked);
        assert_eq!(state.input, "two");
        state.input = typed.to_string();
        assert!(can_submit_input(&mut app, &mut state), "{}", state.status_message);
        let left = conversation(&app);
        let prompts = left.iter().filter(|(role, _)| *role == hermes_core::MessageRole::User);
        assert_eq!(prompts.count(), prompts_left, "{typed}");
        assert_eq!(state.input, typed);
    }
}

#[tokio::test]
async fn the_command_menu_ignores_a_path() {
    if !crate::isolated_test_profile::enter("tui::tests::the_command_menu_ignores_a_path") {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    for (typed, is_command) in [("/", true), ("/branch", true), ("/branch/fork", false)] {
        let mut state = TuiState {
            input: typed.to_string(),
            completions: vec!["/branch".to_string(), "/new".to_string()],
            ..TuiState::default()
        };
        assert_eq!(should_render_completions_popup(&state), is_command, "{typed}");
        state.handle_key(KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::NONE), &mut app);
        assert_eq!(state.completion_index.is_some(), is_command, "{typed}");
        state.input = typed.to_string();
        state.refresh_completions();
        assert_eq!(state.completions.is_empty(), !is_command, "{typed}");
    }
}
