// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn sent_prompts_are_there_after_a_restart() {
    if !crate::isolated_test_profile::enter("tui::tests::sent_prompts_are_there_after_a_restart") {
        return;
    }
    let mut app = app_after(&[]);
    let path = app.state_root.join(crate::input_history::FILE_NAME);

    // Without the full screen, prompts are not saved.
    app.remember_input("scripted");
    assert!(!path.exists());
    let (sender, _events) = mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(sender)));
    for prompt in ["typed\nprompt", "typed\nprompt"] {
        app.remember_input(prompt);
        assert_eq!(app.input_history, ["scripted", "typed\nprompt"]);
    }

    app.input_history = vec!["this session".to_string()];
    app.load_input_history();
    assert_eq!(app.input_history, ["typed\nprompt", "this session"]);
    assert_eq!(app.history_index, 2);

    // A history that cannot be read or saved stops nothing.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    app.load_input_history();
    app.remember_input("still sent");
    assert_eq!(app.input_history.last().unwrap(), "still sent");
    assert_eq!(app.history_index, 3);
}

#[test]
fn the_editor_opens_for_the_prompt_command_and_its_text_is_sent_or_kept() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::the_editor_opens_for_the_prompt_command_and_its_text_is_sent_or_kept",
    ) {
        return;
    }
    let mut app = app_after(&[]);
    for (input, draft) in [
        ("/prompt", Some("")),
        (" /compose one\n  two", Some("one\n  two")),
        ("/help", None),
        ("prompt", None),
        ("", None),
    ] {
        assert_eq!(editor_draft(&app, input).as_deref(), draft, "{input:?}");
    }

    // Quick commands go first. An alias of /prompt opens the editor too.
    let mut config = (*app.config).clone();
    for (name, quick) in [
        ("prompt", serde_json::json!({"type": "exec", "target": "/prompt"})),
        ("e", serde_json::json!({"type": "alias", "target": "/prompt Review"})),
        ("my_edit", serde_json::json!({"type": " Alias ", "target": " /compose "})),
        ("h", serde_json::json!({"type": "alias", "target": "/help"})),
        ("blank", serde_json::json!({"type": "alias", "target": " "})),
        ("none", serde_json::json!({"type": "alias"})),
    ] {
        let quick = serde_json::from_value(quick).unwrap();
        config.quick_commands.insert(name.to_string(), quick);
    }
    app.config = std::sync::Arc::new(config);
    for (input, draft) in [
        ("/prompt", None),
        ("/compose", Some("")),
        ("/E one\ntwo", Some("Review one\ntwo")),
        ("/my-edit", Some("")),
        ("/h", None),
        ("/blank", None),
        ("/none", None),
        ("e one", None),
    ] {
        assert_eq!(editor_draft(&app, input).as_deref(), draft, "{input:?}");
    }

    let text = |text: &str| Ok(Some(text.to_string()));
    let failed = Err(AgentError::Config("no editor".to_string()));
    for (edited, sent, shown, notice) in [
        (text("a\nb"), "a\nb", "unsent", ""),
        (text("/undo"), "", "/undo", "Press Enter to run"),
        (Ok(None), "", "unsent", "Empty prompt; nothing sent."),
        (failed, "", "/prompt x", "no editor"),
    ] {
        let mut state = box_with("unsent", 6);
        assert_eq!(state.edited_prompt(&app, "/prompt x", edited), sent);
        assert_eq!(state.input, shown);
        assert!(state.status_message.contains(notice));
        assert_eq!(state.status_message.is_empty(), notice.is_empty());
        // An Enter meant for the editor does not send what waits, and the unsent text returns.
        assert!(!key_passes(&mut state, KeyCode::Enter, Instant::now()));
        state.take_message(&mut app);
        assert_eq!(state.input == "unsent", shown != "unsent");
    }
}

#[test]
fn ctrl_c_in_the_editor_is_not_for_the_chat() {
    let closed = Instant::now();
    let earlier = closed.checked_sub(Duration::from_millis(1)).unwrap();
    assert!(was_for_editor(Some(closed), earlier));
    assert!(was_for_editor(Some(closed), closed + STOP_COOLDOWN / 2));
    assert!(!was_for_editor(Some(closed), closed + STOP_COOLDOWN));
    assert!(!was_for_editor(None, closed));
}

#[tokio::test]
async fn ctrl_c_held_in_the_editor_does_not_close_the_chat() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::ctrl_c_held_in_the_editor_does_not_close_the_chat",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let mut state = TuiState::default();
    let (_events, mut lane) = mpsc::unbounded_channel();
    state.edited_prompt(&app, "/prompt", Ok(None));
    let closed = Instant::now();
    for (read_at, open) in [(closed, true), (closed + 2 * STOP_COOLDOWN, false)] {
        handle_ctrl_c(&mut app, &mut state, &mut None, &mut lane, read_at).await;
        assert_eq!(app.running, open);
    }
}

#[tokio::test]
async fn enter_rests_when_a_command_leaves_text_in_the_box() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::enter_rests_when_a_command_leaves_text_in_the_box",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let mut state = TuiState::default();
    press_keys(&mut app, &mut state, "half").await;

    // One that the interface runs, a picked answer, and one that takes 2 seconds.
    let read_at = Instant::now();
    assert!(key_passes(&mut state, KeyCode::Enter, read_at));
    assert!(try_handle_tui_slash_command(&mut app, &mut state, "/timestamps status").await);
    assert!(!key_passes(&mut state, KeyCode::Enter, read_at));
    let mut asked = TuiState::default();
    assert!(try_handle_tui_slash_command(&mut app, &mut asked, "/ask Which? | a | b").await);
    press_keys(&mut app, &mut asked, "⏎").await;
    assert_eq!(asked.input, "Which?\nAnswer: a");
    assert!(!key_passes(&mut asked, KeyCode::Enter, read_at));
    // A picker that leaves the box as it was.
    for leave in ["⎋", "⏎"] {
        let mut picking = TuiState::default();
        press_keys(&mut app, &mut picking, "half").await;
        open_skin_modal(&mut picking);
        press_keys(&mut app, &mut picking, leave).await;
        assert!(!picking.modal_active());
        assert!(!key_passes(&mut picking, KeyCode::Enter, read_at), "{leave}");
    }

    let first = app.session_id.clone();
    let store = app.state_root.join("composer-drafts.json");
    let mut now = Instant::now();
    for (command, saved, shown) in [("/status", true, "half"), ("/new", false, "half")] {
        now += Duration::from_secs(2);
        std::fs::write(&store, "{").unwrap();
        let earlier = queued_messages::Conversation::of(&app);
        let result = app.handle_input(command).await;
        finish_slash_command(&mut app, &mut state, result, &earlier, saved, now);
        assert_eq!(state.input, shown, "{command}");
        let soon = now + Duration::from_millis(499);
        assert!(!key_passes(&mut state, KeyCode::Enter, soon), "{command}");
    }
    assert_ne!(app.session_id, first);
}
