// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn provider_picker_takes_keys_whilst_the_model_lists_load() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::provider_picker_takes_keys_whilst_the_model_lists_load",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.current_model = "openai:fixture-chat".to_owned();
    let mut state = TuiState::default();
    let provider = |state: &TuiState| {
        let modal = state.modal.as_ref().unwrap();
        modal.selected_item().unwrap().value.clone()
    };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let (send_lists, lists) = tokio::sync::oneshot::channel();
        state.provider_lists = Some(tokio::spawn(async { lists.await.unwrap() }));
        open_model_provider_modal(&mut state, &app).await;
        assert!(!show_provider_lists(&mut state).await);
        assert_eq!(provider(&state), "openai");
        let modal = state.modal.as_mut().unwrap();
        assert_eq!(modal.title, "Select Provider (loading model lists)");
        let detail = &modal.selected_item().unwrap().detail;
        assert!(detail.starts_with("OpenAI API (api.openai.com, API key) • auth:"), "{detail}");

        // A model name can rank another provider first. The selection stays where it was.
        modal.query = "anpc".to_owned();
        modal.selected_filtered = 0;
        modal.refresh_filter();
        assert_eq!(provider(&state), "anthropic");
        let entry = ProviderCatalogEntry {
            provider: "openai".to_owned(),
            models: vec!["anpc-1".to_owned()],
            total_models: 1,
        };
        send_lists.send(vec![entry]).unwrap();
        while !show_provider_lists(&mut state).await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(provider(&state), "anthropic");
        let modal = state.modal.as_ref().unwrap();
        assert_eq!(modal.title, "Select Provider");
        let first = &modal.items[modal.filtered_indices[0]];
        assert_eq!(first.value, "openai");
        assert!(first.detail.contains("• 1 models • anpc-1 •"), "{}", first.detail);

        // Lists that arrive whilst another picker is open leave it alone.
        state.open_modal(PickerModal::new(PickerKind::Personality, "Other", Vec::new()));
        state.provider_lists = Some(tokio::spawn(std::future::ready(Vec::new())));
        while state.provider_lists.is_some() {
            assert!(!show_provider_lists(&mut state).await);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(state.modal.as_ref().unwrap().title, "Other");
        assert!(state.modal.as_ref().unwrap().items.is_empty());
    });
}

async fn loaded_model_picker(state: &mut TuiState, app: &mut App) -> PickerModal {
    while !show_provider_models(state, app).await {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // A key pressed as the models land chooses none of them.
    let modal = state.modal.clone().unwrap();
    process_modal_confirm(state, app).await.unwrap();
    assert!(state.modal_active());
    state.models_usable_from = None;
    modal
}

#[test]
fn model_picker_takes_keys_whilst_its_models_load() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::model_picker_takes_keys_whilst_its_models_load",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.current_model = "moa:second".to_owned();
    let mut state = TuiState::default();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        open_provider_model_modal(&mut state, "moa");
        let (send_models, models) = tokio::sync::oneshot::channel();
        let models = tokio::spawn(async { models.await.unwrap() });
        state.provider_models = Some(("moa".to_owned(), models));
        assert!(!show_provider_models(&mut state, &app).await);
        let modal = state.modal.as_mut().unwrap();
        assert_eq!(modal.title, "Select moa model (loading)");
        modal.query = "e".to_owned();

        // Enter chooses nothing until the models are here.
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert_eq!(state.status_message, "Nothing selected");
        assert_eq!(app.current_model, "moa:second");
        let sent = ["first", "other", "second"].map(str::to_owned);
        send_models.send(sent.to_vec()).unwrap();
        let modal = loaded_model_picker(&mut state, &mut app).await;
        assert_eq!(modal.title, "Select moa model");
        assert_eq!(modal.filtered_indices.len(), 2);
        let selected = modal.selected_item().unwrap();
        assert_eq!(selected.value, "second");
        assert_eq!(selected.detail, "moa:second");

        // Another picker, or closing this one, drops the lookup and the pause before Enter.
        open_provider_model_modal(&mut state, "moa");
        assert!(state.provider_models.is_some());
        state.models_usable_from = Some(std::time::Instant::now());
        state.open_modal(modal);
        assert!(state.provider_models.is_none());
        assert_eq!(state.models_usable_from, None);
        open_provider_model_modal(&mut state, "moa");
        state.close_modal();
        assert!(state.provider_models.is_none());
    });
}
