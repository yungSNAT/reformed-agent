// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// An app whose user sent `prompts` before.
fn app_after(prompts: &[&str]) -> App {
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.input_history = prompts.iter().map(|prompt| prompt.to_string()).collect();
    app
}

#[test]
fn one_esc_or_up_never_loses_the_unsent_text() {
    if !crate::isolated_test_profile::enter("tui::tests::one_esc_or_up_never_loses_the_unsent_text")
    {
        return;
    }
    let mut app = app_after(&["old", "/\nb"]);
    let mut state = TuiState::default();
    let mut press =
        |state: &mut TuiState, code, modifiers| box_press(state, &mut app, code, modifiers);

    state.insert_paste_at_cursor("one\ntwo");
    let draft = at_end("one\ntwo");
    // Inside the text Up and Down move by line. At its edges they browse.
    assert_eq!(press(&mut state, KeyCode::Down, NO_KEY), draft);
    assert_eq!(press(&mut state, KeyCode::Up, NO_KEY).1, 3);
    assert_eq!(press(&mut state, KeyCode::Down, NO_KEY).1, 7);
    press(&mut state, KeyCode::Up, NO_KEY);
    assert_eq!(press(&mut state, KeyCode::Up, NO_KEY), at_end("/\nb"));
    assert!(state.completions.is_empty());
    press(&mut state, KeyCode::Up, NO_KEY);
    assert_eq!(press(&mut state, KeyCode::Up, NO_KEY), at_end("old"));
    assert_eq!(press(&mut state, KeyCode::Up, NO_KEY), at_end("old"));
    assert_eq!(press(&mut state, KeyCode::Down, NO_KEY), at_end("/\nb"));
    assert_eq!(press(&mut state, KeyCode::Down, NO_KEY), draft);
    assert_eq!(press(&mut state, KeyCode::Down, NO_KEY), draft);

    // Esc keeps the text until a second Esc in a row, and Ctrl+Z restores it.
    assert_eq!(press(&mut state, KeyCode::Esc, NO_KEY), draft);
    assert_eq!(state.status_message, CLEAR_HINT);
    press(&mut state, KeyCode::Left, NO_KEY);
    assert!(state.status_message.is_empty());
    press(&mut state, KeyCode::Right, NO_KEY);
    press(&mut state, KeyCode::Esc, NO_KEY);
    // Only the hint goes, not a message that has come up since.
    state.status_message = "Reply finished".to_string();
    press(&mut state, KeyCode::Right, NO_KEY);
    assert_eq!(state.status_message, "Reply finished");
    press(&mut state, KeyCode::Esc, NO_KEY);
    state.insert_paste_at_cursor("!");
    let longer = at_end("one\ntwo!");
    assert_eq!(press(&mut state, KeyCode::Esc, NO_KEY), longer);
    assert_eq!(press(&mut state, KeyCode::Esc, NO_KEY), at_end(""));
    assert_eq!(state.status_message, CLEARED_NOTICE);
    assert_eq!(press(&mut state, KeyCode::Char('z'), CTRL), longer);
}

#[test]
fn sending_an_earlier_prompt_gives_the_unsent_text_back() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::sending_an_earlier_prompt_gives_the_unsent_text_back",
    ) {
        return;
    }
    let mut app = app_after(&["older", "old"]);
    let mut state = TuiState::default();
    state.insert_paste_at_cursor("half");
    let up = box_press(&mut state, &mut app, KeyCode::Up, NO_KEY);
    assert_eq!(up, at_end("old"));
    assert_eq!(state.take_message(&mut app), "old");
    assert_eq!(app.history_index, 2);
    assert_eq!((state.input.as_str(), state.cursor_position), ("half", 4));
    // A second press of the same Enter does not send it.
    assert!(!key_passes(&mut state, KeyCode::Enter, Instant::now()));

    // Without unsent text the box is empty. An undo finds what was in it.
    assert_eq!(state.take_message(&mut app), "half");
    assert!(state.input.is_empty());
    let undone = box_press(&mut state, &mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(undone, at_end("half"));

    // Once undo brings the unsent text back, nothing else is set aside.
    for (code, modifiers, expected) in [
        (KeyCode::Up, NO_KEY, "old"),
        (KeyCode::Up, NO_KEY, "older"),
        (KeyCode::Char('z'), CTRL, "old"),
        (KeyCode::Char('z'), CTRL, "half"),
        (KeyCode::Up, NO_KEY, "old"),
        (KeyCode::Down, NO_KEY, "half"),
    ] {
        let after = box_press(&mut state, &mut app, code, modifiers);
        assert_eq!(after, at_end(expected));
    }
    assert_eq!(state.take_message(&mut app), "half");
    assert!(state.input.is_empty());

    // Without earlier prompts, Up sets nothing aside.
    app.input_history.clear();
    state.insert_paste_at_cursor("hello");
    box_press(&mut state, &mut app, KeyCode::Up, NO_KEY);
    assert_eq!(state.take_message(&mut app), "hello");
    assert!(state.input.is_empty());
}

/// Presses `keys` as the interface does and gives the messages that were sent. A command runs.
/// `^` holds Ctrl for the next key, and `↑ ↓ ⎋ ⏎` are the keys they show.
async fn press_keys(app: &mut App, state: &mut TuiState, keys: &str) -> Vec<String> {
    let mut sent = Vec::new();
    let mut keys = keys.chars();
    while let Some(ch) = keys.next() {
        let key = match ch {
            '^' => KeyEvent::new(KeyCode::Char(keys.next().unwrap()), CTRL),
            '↑' => KeyEvent::from(KeyCode::Up),
            '↓' => KeyEvent::from(KeyCode::Down),
            '⎋' => KeyEvent::from(KeyCode::Esc),
            '⏎' => KeyEvent::from(KeyCode::Enter),
            ch => KeyEvent::from(KeyCode::Char(ch)),
        };
        if state.modal_active() {
            let action = state.handle_modal_key(key);
            dispatch_modal_action(action, app, state).await.unwrap();
            continue;
        }
        assert!(!state.handle_key(key, app));
        if !is_submit_shortcut(&key, &state.input) {
            persist_typed_composer_draft(app, state);
            continue;
        }
        if !can_submit_input(app, state) {
            continue;
        }
        let message = state.take_message(app);
        let saved = persist_tui_composer_draft(app, state);
        if commands::is_slash_command(&message, Some(&app.config)) {
            let earlier = queued_messages::Conversation::of(app);
            let result = app.handle_input(&message).await;
            finish_slash_command(app, state, result, &earlier, saved, Instant::now());
        }
        sent.push(message);
    }
    state.draft_saver.save_typed();
    sent
}

#[tokio::test]
async fn text_that_a_sent_prompt_replaces_is_never_lost() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::text_that_a_sent_prompt_replaces_is_never_lost",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    for (keys, shown, sent, draft) in [
        // Up keeps text typed after an earlier prompt, and an edit of one.
        ("↑^ubrand new↑↓↓", "brand new", "", "brand new"),
        ("↑er↓", "older", "", "older"),
        ("half↑er↓", "half", "", "older\n\nhalf"),
        ("half↑er↓⏎", "older", "half", "older"),
        ("half↑er↑↓⏎", "older", "old", "half\n\nolder"),
        // An untouched prompt is not a draft.
        ("↑", "old", "", ""),
        ("↑↓", "", "", ""),
        // A search sets text aside too. Esc and Ctrl+R keep what it found.
        ("half^rol", "old", "", "half"),
        ("half^rol⏎", "half", "old", "half"),
        ("half^rol⏎⏎", "", "old half", ""),
        ("half^rol⎋", "old", "", "half"),
        ("half^rol⎋↓", "half", "", "half"),
        ("half^rol^r", "old", "", "half"),
        ("half^rol^r↑↓↓", "half", "", "half"),
        ("↑↑^rol⎋↓", "", "", ""),
        // Undo and redo keep what is set aside.
        ("half↑^z^y⏎", "half", "old", "half"),
        ("half↑⏎^z⏎", "half", "old old", "half"),
        ("half↑↑^z↓", "half", "", "half"),
    ] {
        app.input_history = ["older", "old"].map(String::from).to_vec();
        let mut state = TuiState::default();
        let messages = press_keys(&mut app, &mut state, keys).await;
        assert_eq!(state.input, shown, "{keys}");
        assert_eq!(messages.join(" "), sent, "{keys}");
        assert_eq!(queue_draft(&app).unwrap_or_default(), draft, "{keys}");
    }

    // The prompt that `/undo` restores is unsent, edited or not.
    for (edit, restored) in [("", "one"), ("^z", "one"), ("!", "one!")] {
        app.messages = vec![Message::user("one")];
        app.input_history = vec!["/undo".to_string()];
        let mut state = TuiState::default();
        assert_eq!(press_keys(&mut app, &mut state, "half↑⏎").await, ["/undo"]);
        press_keys(&mut app, &mut state, &format!("{edit}↓")).await;
        assert_eq!(state.input, "half");
        assert_eq!(queue_draft(&app), Some(format!("{restored}\n\nhalf")));
        press_keys(&mut app, &mut state, "↓").await;
        assert_eq!(state.input, restored);
    }
}

#[tokio::test]
async fn leaving_a_picked_prompt_ends_its_edit() {
    if !crate::isolated_test_profile::enter("tui::tests::leaving_a_picked_prompt_ends_its_edit") {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    app.input_history = vec!["old".to_string()];
    for (leave, sent, left) in [("↓", "half", None), ("↑", "old", Some("half"))] {
        let mut state = TuiState::default();
        press_keys(&mut app, &mut state, "half↑⎋⎋⎋⎋⏎").await;
        assert_eq!(state.input, "one");
        assert!(state.backtrack_edit.is_some());
        assert_eq!(queue_draft(&app).as_deref(), Some("half"));

        press_keys(&mut app, &mut state, leave).await;
        assert_eq!(state.status_message, super::backtrack::BACKTRACK_EDIT_CANCELLED);
        assert_eq!(press_keys(&mut app, &mut state, "⏎").await, [sent]);
        assert_eq!(app.messages.len(), 1);
        assert_eq!(queue_draft(&app).as_deref(), left);
    }

    // With nothing set aside, Down keeps the edit.
    let mut state = TuiState::default();
    press_keys(&mut app, &mut state, "⎋⎋⏎↓").await;
    assert_eq!(state.input, "one");
    assert!(state.backtrack_edit.is_some());
}

#[tokio::test]
async fn unsent_text_stays_in_the_session_it_was_typed_in() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::unsent_text_stays_in_the_session_it_was_typed_in",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    let first = app.session_id.clone();
    let draft_of = |app: &App, session: &str| {
        let root = app.state_root.clone();
        let draft = crate::app::ComposerDraft::new(root, session, String::new());
        draft.saved().unwrap().unwrap_or_default()
    };
    let mut state = TuiState::default();
    // No undo or redo may cross a change of session or empty a draft that has just returned.
    let undo = "^z^z^z^y^y^y";
    // `/resume` looks for this file.
    app.persist_session_snapshot(None).unwrap();
    app.input_history = vec!["/new".to_string()];
    press_keys(&mut app, &mut state, "half↑⏎").await;
    let second = app.session_id.clone();
    for keys in ["^z", undo, "↓"] {
        press_keys(&mut app, &mut state, keys).await;
        assert_eq!(state.input, "", "{keys}");
        assert_eq!([&first, &second].map(|id| draft_of(&app, id)), ["half", ""]);
    }

    // The other session shows its own draft, or nothing once it has none.
    app.input_history = vec![format!("/resume {first}")];
    press_keys(&mut app, &mut state, &format!("late↑⏎{undo}↓")).await;
    assert_eq!((app.session_id.as_str(), state.input.as_str()), (first.as_str(), "half"));
    assert_eq!([&first, &second].map(|id| draft_of(&app, id)), ["half", "late"]);
    // The restored draft is where undo starts, here and after a restart.
    press_keys(&mut app, &mut state, "!^z^z").await;
    assert_eq!(draft_of(&app, &first), "half");
    let mut restarted = TuiState::default();
    assert!(restore_tui_composer_draft(&app, &mut restarted));
    press_keys(&mut app, &mut restarted, &format!("{undo}!")).await;
    assert_eq!([&first, &second].map(|id| draft_of(&app, id)), ["half!", "late"]);
    press_keys(&mut app, &mut restarted, "^z").await;
    let root = app.state_root.clone();
    assert!(crate::app::ComposerDraft::new(root, &second, String::new()).save());
    app.input_history = vec![format!("/resume {second}")];
    press_keys(&mut app, &mut state, "↑⏎^z").await;
    assert_eq!((app.session_id.as_str(), state.input.as_str()), (second.as_str(), ""));
    assert_eq!([&first, &second].map(|id| draft_of(&app, id)), ["half", ""]);

    // A draft that only returns to the box is not saved again.
    let stamp = "2026-01-01T00:00:00Z";
    let drafts = serde_json::json!({"version": 1, "drafts": [
        {"session_id": first, "text": "PaperLanternDraft", "updated_at": stamp},
        {"session_id": "different-session", "text": "OtherDraft", "updated_at": stamp},
    ]});
    let store = app.state_root.join("composer-drafts.json");
    std::fs::write(&store, drafts.to_string()).unwrap();
    app.input_history = vec![format!("/resume {first}")];
    press_keys(&mut app, &mut state, "↑⏎").await;
    assert_eq!(state.input, "PaperLanternDraft");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&store).unwrap()).unwrap();
    assert_eq!(saved, drafts);

    // Text that could not be saved stays in the box.
    std::fs::write(&store, "{").unwrap();
    app.input_history = vec!["/new".to_string()];
    let mut state = TuiState::default();
    press_keys(&mut app, &mut state, "half↑⏎").await;
    assert!(![first, second].contains(&app.session_id));
    assert_eq!(state.input, "half");
}

#[tokio::test]
async fn unsent_text_survives_a_queued_prompt_a_command_and_a_restart() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::unsent_text_survives_a_queued_prompt_a_command_and_a_restart",
    ) {
        return;
    }
    let (mut app, _server, mut state) = queue_app().await;
    app.input_history = vec!["old".to_string()];
    state.insert_paste_at_cursor("half");
    box_press(&mut state, &mut app, KeyCode::Up, NO_KEY);

    // The draft holds the unsent text, and an earlier prompt only once it is edited.
    persist_tui_composer_draft(&app, &mut state);
    assert_eq!(queue_draft(&app).as_deref(), Some("half"));
    state.insert_paste_at_cursor("er");
    persist_tui_composer_draft(&app, &mut state);
    assert_eq!(queue_draft(&app).as_deref(), Some("half\n\nolder"));

    // A message that waits for a reply leaves the unsent text in the box.
    state.begin_processing_cycle("fixture");
    assert!(!can_submit_input(&mut app, &mut state));
    assert!(queue_shows(&state, "1 waiting: older"));
    assert_eq!(state.input, "half");

    // So does the prompt that `/undo` puts in the box, until it is sent.
    state.finish_processing_cycle("done");
    let earlier = queued_messages::Conversation::of(&app);
    app.messages = vec![Message::user("one")];
    app.undo_last();
    finish_slash_command(&mut app, &mut state, Ok(()), &earlier, true, Instant::now());
    assert_eq!(state.input, "one");
    let draft = queue_draft(&app).unwrap();
    assert!(draft.ends_with("half\n\none"), "{draft}");
    assert_eq!(state.take_message(&mut app), "one");
    assert_eq!(state.input, "half");
}

#[tokio::test]
async fn undo_leaves_the_queue_alone() {
    if !crate::isolated_test_profile::enter("tui::tests::undo_leaves_the_queue_alone") {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    app.input_history = vec!["old".to_string()];
    for (keys, waits, shown, draft) in [
        ("msg⏎^z", 1, "", "msg"),
        ("msg⏎^z⏎", 1, "", "msg"),
        ("msg⏎^x^z", 0, "msg", "msg"),
        ("msg⏎^x^z^y!^z", 0, "msg", "msg"),
        // Text that was set aside stays there.
        ("half↑⏎^z", 1, "half", "old\n\nhalf"),
        ("half↑⏎↑^u^x^z↓", 0, "half", "old\n\nhalf"),
    ] {
        let mut state = TuiState::default();
        state.begin_processing_cycle("fixture");
        press_keys(&mut app, &mut state, keys).await;
        let waiting = format!("{waits} waiting");
        assert_eq!(queue_shows(&state, &waiting), waits > 0, "{keys}");
        assert_eq!(state.input, shown, "{keys}");
        assert_eq!(queue_draft(&app).as_deref(), Some(draft), "{keys}");
    }

    // Messages that a command gives back do not leave the box again.
    let mut state = TuiState::default();
    state.begin_processing_cycle("fixture");
    press_keys(&mut app, &mut state, "msg⏎").await;
    state.finish_processing_cycle("done");
    press_keys(&mut app, &mut state, "/reset⏎^z^z").await;
    assert_eq!(state.input, "msg");
    assert_eq!(queue_draft(&app).as_deref(), Some("msg"));
}

#[tokio::test]
async fn a_message_returns_to_the_box_when_its_turn_cannot_start() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_message_returns_to_the_box_when_its_turn_cannot_start",
    ) {
        return;
    }
    let (mut app, _server, _) = queue_app().await;
    app.input_history = vec!["old".to_string()];
    app.force_model_rebuild_failure_for_test(&app.current_model.clone());
    assert!(app.refresh_agent_tool_snapshot().rebuild_error.is_some());
    let mut state = TuiState::default();
    let sent = press_keys(&mut app, &mut state, "half↑er⏎").await;
    assert_eq!((sent.as_slice(), state.input.as_str()), (["older".to_string()].as_slice(), "half"));

    let (events, _lane) = mpsc::unbounded_channel();
    state.approvals = Default::default();
    let read_at = Instant::now();
    assert!(send_typed(&mut app, &mut state, &sent[0], events).is_none());
    assert_eq!(state.input, "older");
    assert!(state.status_message.starts_with("Error: "));
    assert_eq!(queue_draft(&app).as_deref(), Some("half\n\nolder"));
    assert!(!key_passes(&mut state, KeyCode::Enter, read_at));
    press_keys(&mut app, &mut state, "↓").await;
    assert_eq!(state.input, "half");
}
