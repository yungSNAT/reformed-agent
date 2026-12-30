// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn sending_the_edit_archives_the_later_turns_in_storage_and_trims_the_conversation() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::sending_the_edit_archives_the_later_turns_in_storage_and_trims_the_conversation",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let snapshot = app.persist_session_snapshot(None).unwrap();
    let before = backtrack_contents(&app);
    let stored_before: Vec<_> = before.iter().map(|c| (c.clone(), true)).collect();
    assert_eq!(backtrack_stored_rows(&app), stored_before);
    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();

    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_modal_key(backtrack_key(KeyCode::Down));
    assert!(matches!(
        state.handle_modal_key(backtrack_key(KeyCode::Enter)),
        ModalAction::Confirm
    ));
    runtime.block_on(process_modal_confirm(&mut state, &mut app)).unwrap();
    assert!(!state.modal_active());
    assert_eq!(state.input, "second prompt\nsecond line");
    assert_eq!(state.cursor_position, state.input.len());
    assert!(state.status_message.starts_with("↺ Editing prompt 2"));
    // Picking cuts nothing, in memory or in storage.
    assert_eq!(backtrack_contents(&app), before);
    assert_eq!(backtrack_stored_rows(&app), stored_before);

    stamp_new_messages(&mut state, &app.transcript_messages());
    let times_before = state.message_times.clone();
    state.transcript_cache.total_messages = times_before.len();
    state.input = "second prompt, edited".into();
    assert!(state.backtrack_settle_submit(&mut app));
    assert!(state.backtrack_edit.is_none());
    // The edit gets no time from the prompt it replaces, even if the text is the same.
    let kept = message_time_keys(&app.transcript_messages()).len();
    assert!(kept < times_before.len());
    assert_eq!(state.message_times, times_before[..kept]);
    assert_eq!(state.transcript_cache.total_messages, 0);
    assert_eq!(
        backtrack_contents(&app),
        ["sys", "first prompt", "first reply"]
    );
    assert_eq!(app.take_pending_input_prefill(), None);
    assert_eq!(state.input, "second prompt, edited");
    assert!(state
        .recent_activity
        .last()
        .unwrap()
        .ends_with("↺ Rewound to prompt 2; sending the edit."));
    // The rewound turns stay stored but inactive, as with /undo.
    let stored: Vec<_> = before
        .iter()
        .enumerate()
        .map(|(index, c)| (c.clone(), index < 3))
        .collect();
    assert_eq!(backtrack_stored_rows(&app), stored);
    let active = hermes_agent::SessionPersistence::new(&app.state_root)
        .load_session(&app.session_id)
        .unwrap();
    assert_eq!(active.len(), 3);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(snapshot).unwrap()).unwrap();
    assert_eq!(saved["session_info"]["message_count"], 3);
    assert_eq!(saved["messages"].as_array().unwrap().len(), 3);
    assert_eq!(saved["messages"][2]["content"], "first reply");

    // With nothing armed a submission passes straight through.
    assert!(state.backtrack_settle_submit(&mut app));
}

#[test]
fn a_failed_or_impossible_saved_rewind_changes_nothing_and_keeps_the_edit() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_failed_or_impossible_saved_rewind_changes_nothing_and_keeps_the_edit",
    ) {
        return;
    }
    let mut app = backtrack_fixture_app();
    let before = backtrack_contents(&app);
    let ui_before = app.ui_messages.len();
    let mut state = TuiState::default();
    let refuse = |app: &mut App, state: &mut TuiState| {
        state.backtrack_begin_edit(app, &backtrack_value(app, 3));
        assert!(state.backtrack_edit.is_some());
        state.input = "edited".into();
        assert!(!state.backtrack_settle_submit(app));
        assert!(
            state.status_message.starts_with("Could not rewind to prompt 2"),
            "{}",
            state.status_message
        );
        assert!(state.status_message.contains("Nothing was removed"));
        assert_eq!(state.input, "edited");
        assert!(state.backtrack_edit.is_none());
        assert_eq!(backtrack_contents(app), before);
        assert_eq!(app.ui_messages.len(), ui_before);
        assert_eq!(app.take_pending_input_prefill(), None);
    };

    // The session was never saved.
    let unsaved = tempfile::tempdir().unwrap();
    app.state_root = unsaved.path().to_path_buf();
    refuse(&mut app, &mut state);
    assert!(!app.state_root.join("sessions.db").exists());

    // The store cannot be opened.
    let broken = tempfile::tempdir().unwrap();
    app.state_root = broken.path().to_path_buf();
    std::fs::create_dir(app.state_root.join("sessions.db")).unwrap();
    refuse(&mut app, &mut state);

    // The saved session is behind the conversation (an autosave was skipped):
    // it holds 2 of the 3 prompts, so a count-based rewind would archive the
    // wrong turn.
    let behind = tempfile::tempdir().unwrap();
    app.state_root = behind.path().to_path_buf();
    backtrack_persist(&app, &app.messages[..5]);
    refuse(&mut app, &mut state);
    let stored: Vec<_> = before[..5].iter().map(|c| (c.clone(), true)).collect();
    assert_eq!(backtrack_stored_rows(&app), stored);
    // All prompts were saved, but the last assistant reply was not.
    let incomplete = tempfile::tempdir().unwrap();
    app.state_root = incomplete.path().into();
    backtrack_persist(&app, &app.messages[..6]);
    let rows = backtrack_stored_rows(&app);
    refuse(&mut app, &mut state);
    assert!(state
        .status_message
        .contains("the saved conversation changed"));
    assert_eq!(backtrack_stored_rows(&app), rows);
    verify_rewind_refusals(&mut app, &mut state, refuse);
}

fn verify_rewind_refusals(
    app: &mut App,
    state: &mut TuiState,
    refuse: impl Fn(&mut App, &mut TuiState),
) {
    // Same number of prompts and same selected prompt, different conversation.
    for index in [1, 4] {
        let root = tempfile::tempdir().unwrap();
        app.state_root = root.path().into();
        let mut messages = app.messages.clone();
        messages[index].content = Some("different".into());
        backtrack_persist(app, &messages);
        let rows = backtrack_stored_rows(app);
        refuse(app, state);
        assert_eq!(backtrack_stored_rows(app), rows);
    }

    let root = tempfile::tempdir().unwrap();
    app.state_root = root.path().into();
    backtrack_persist(app, &app.messages);
    std::fs::create_dir_all(
        app.state_root
            .join("sessions")
            .join(format!("{}.json", app.session_id)),
    )
    .unwrap();
    let rows = backtrack_stored_rows(app);
    refuse(app, state);
    assert_eq!(backtrack_stored_rows(app), rows);

    // An SQL failure after validation must leave the old snapshot usable.
    let root = tempfile::tempdir().unwrap();
    app.state_root = root.path().into();
    let snapshot = app.persist_session_snapshot(None).unwrap();
    let original = std::fs::read(&snapshot).unwrap();
    rusqlite::Connection::open(app.state_root.join("sessions.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail BEFORE UPDATE OF active ON messages
                        BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
        )
        .unwrap();
    refuse(app, state);
    assert_eq!(std::fs::read(&snapshot).unwrap(), original);
    std::fs::remove_file(&snapshot).unwrap();
    refuse(app, state);
    assert!(!snapshot.exists());
    assert_eq!(backtrack_stored_rows(app), rows);
    // A component longer than NAME_MAX fails metadata lookup, even before a write.
    #[cfg(target_os = "linux")]
    {
        let root = tempfile::tempdir().unwrap();
        app.state_root = root.path().into();
        app.session_id = "x".repeat(256);
        backtrack_persist(app, &app.messages);
        let saved = backtrack_stored_rows(app);
        refuse(app, state);
        assert!(state.status_message.contains("cannot inspect saved snapshot"));
        assert_eq!(backtrack_stored_rows(app), saved);
    }
    app.session_id = "../outside".into();
    refuse(app, state);
    // An absent snapshot is recoverable when the active rows still match.
    let root = tempfile::tempdir().unwrap();
    app.state_root = root.path().into();
    app.session_id = "missing-snapshot".into();
    backtrack_persist(app, &app.messages);
    state.backtrack_begin_edit(app, &backtrack_value(app, 3));
    state.input = "edited".into();
    assert!(state.backtrack_settle_submit(app));
    assert!(app.state_root.join("sessions/missing-snapshot.json").is_file());
}

#[test]
fn concurrent_rewind_cannot_commit_the_same_prefix_during_rollback() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::concurrent_rewind_cannot_commit_the_same_prefix_during_rollback",
    ) {
        return;
    }
    let mut app = backtrack_fixture_app();
    let snapshot = app.persist_session_snapshot(None).unwrap();
    let original = std::fs::read(&snapshot).unwrap();
    let rows = backtrack_stored_rows(&app);
    let mut state = TuiState::default();
    let value = backtrack_value(&app, 3);
    // The first writer has rolled back SQL, but still owns the snapshot
    // until it restores the backup. The second writer picked the same turn.
    let writer = std::fs::File::create(app.state_root.join(".snapshot-writer.lock")).unwrap();
    writer.lock().unwrap();
    let prefix = app.rewind_snapshot_json(3).unwrap();
    std::fs::write(&snapshot, &prefix).unwrap();
    state.backtrack_begin_edit(&app, &value);
    assert!(!state.backtrack_settle_submit(&mut app));
    assert_eq!(backtrack_stored_rows(&app), rows);
    assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), prefix);
    std::fs::write(&snapshot, original).unwrap();
    drop(writer);
    state.backtrack_begin_edit(&app, &value);
    assert!(state.backtrack_settle_submit(&mut app));
    assert_eq!(app.messages.len(), 3);
}

#[test]
fn failed_rewind_never_replaces_a_newer_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    std::fs::write(&path, "newer").unwrap();
    assert!(super::backtrack::restore_snapshot(&path, None, "rewound").is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "newer");
}
