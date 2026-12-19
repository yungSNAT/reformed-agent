use super::*;

#[test]
fn only_unconfirmed_branches_offer_a_retry() {
    let mut state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    let branch = UiAction::BranchChat {
        id: "b".into(),
        through: 2,
        digest: "f".repeat(64),
        number: 1,
    };
    let retries = &mut state.chats.retries;
    retries.insert("a".into(), (UiAction::NewChat, "key".into()));
    retries.insert("b".into(), (branch, "key".into()));
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(show, state);
    h.run();
    h.get_by_label("Dismiss retry for b");
    assert!(h.query_by_label("Dismiss retry for a").is_none());
}

#[test]
fn a_saved_copy_offers_open_and_dismiss_but_never_a_second_branch() {
    let mut state = AppState::default();
    state.chats.saved_branches.insert(
        "child".into(),
        SavedBranch {
            parent: "original".into(),
            number: 2,
            instance: "instance".into(),
        },
    );
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(|ui, state| replies::show_retries(ui, state, true), state);
    h.run();
    h.get_by_label("Branch saved from original at reply 2.");
    assert!(h.query_by_label("Retry branch at reply 2").is_none());
    h.get_by_label("Open saved branch").click();
    h.run();
    assert_eq!(h.state().actions, [UiAction::OpenChat("child".into())]);
    h.get_by_label("Dismiss saved branch notice").click();
    h.run();
    assert!(h.state().chats.saved_branches.is_empty());
    assert!(h.query_by_label("Open saved branch").is_none());
}

#[test]
fn a_project_with_hidden_characters_cannot_be_submitted() {
    let mut state = AppState::default();
    let mut entry: Entry = serde_json::from_value(row("id", "Sample")).unwrap();
    entry.project = "a\u{200b}b".into();
    state.chats.editing = Some(projects::Editor::new(&entry, "Sample"));
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(projects::edit, state);
    h.run();
    h.get_by_label("Use up to 64 characters and remove hidden characters from the project name.");
    assert!(h
        .get_by_label("Save project")
        .accesskit_node()
        .is_disabled());
    assert!(h.state().actions.is_empty());
}

#[test]
fn retries_leave_room_for_navigation_at_the_minimum_window_size() {
    let mut state = AppState {
        screen: Screen::Chats,
        ..Default::default()
    };
    for number in 1..=6 {
        let id = format!("parent-{number}");
        let action = UiAction::BranchChat {
            id: id.clone(),
            through: 1,
            digest: "a".repeat(64),
            number,
        };
        state.chats.retries.insert(id, (action, "key".into()));
    }
    let mut h = Harness::builder()
        .with_size(egui::vec2(360.0, 240.0))
        .allow_missing_glyphs()
        .build_ui_state(show, state);
    h.run_steps(3);
    assert!(h.get_by_label("Back").rect().min.y >= 0.0);
    assert!(h.get_by_label("New chat").rect().max.y <= 240.0);
    h.get_by_label("Dismiss retry for parent-1").click();
    h.run_steps(3);
    assert_eq!(h.state().chats.retries.len(), 5);
}
