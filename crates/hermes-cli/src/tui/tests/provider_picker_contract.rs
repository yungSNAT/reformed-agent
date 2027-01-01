// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn configured_picker_app(provider: &str) -> App {
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.current_model = "openai:fixture-chat".to_owned();
    std::sync::Arc::make_mut(&mut app.config)
        .llm_providers
        .insert(
            provider.into(),
            hermes_config::LlmProviderConfig {
                base_url: Some("http://127.0.0.1:9/v1".into()),
                models: vec!["alpha-model".into(), "beta-model".into()],
                discover_models: false,
                ..Default::default()
            },
        );
    app
}

// Wait for the lookup itself, then test whether the next frame displays it.
async fn wait_for_picker_task<T>(task: &tokio::task::JoinHandle<T>) {
    while !task.is_finished() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn type_picker_query(state: &mut TuiState, query: &str) {
    use crossterm::event::{KeyCode, KeyModifiers};
    for ch in query.chars() {
        state.handle_modal_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

#[test]
fn configured_picker_does_not_capture_commands_or_flags() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::configured_picker_does_not_capture_commands_or_flags",
    ) {
        return;
    }
    let mut app = configured_picker_app("second");
    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    // The embedded picker saves a confirmed custom model as the default.
    for arg in [
        "SeCoNd",
        "second:beta-model",
        "failover",
        "backend",
        "harness",
        "refresh",
        "explain",
        "why-not",
        "whynot",
        "diagnose",
        "--vision",
    ] {
        std::sync::Arc::make_mut(&mut app.config)
            .llm_providers
            .entry(arg.into())
            .or_default();
        let command = format!("/model {arg}");
        assert!(!runtime.block_on(try_handle_tui_slash_command(&mut app, &mut state, &command)));
        assert!(!state.modal_active());
    }
}

#[test]
fn configured_picker_lists_the_provider_before_and_after_loading() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::configured_picker_lists_the_provider_before_and_after_loading",
    ) {
        return;
    }
    let mut app = configured_picker_app("second");
    let mut state = TuiState::default();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        state.provider_lists = Some(tokio::spawn(std::future::ready(Vec::new())));
        assert!(try_handle_tui_slash_command(&mut app, &mut state, "/model").await);
        type_picker_query(&mut state, "second");
        let selected = |state: &TuiState| {
            let modal = state.modal.as_ref().unwrap();
            assert_eq!(modal.selected_item().unwrap().value, "second");
        };
        selected(&state);
        wait_for_picker_task(state.provider_lists.as_ref().unwrap()).await;
        assert!(show_provider_lists(&mut state, &app).await);
        selected(&state);
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        let modal = loaded_model_picker(&mut state, &mut app).await;
        assert_eq!(modal.items.len(), 2);
        assert_eq!(modal.selected_item().unwrap().value, "alpha-model");
        state.close_modal();
        assert_eq!(app.current_model, "openai:fixture-chat");
    });
}

#[test]
fn configured_picker_shortcut_filters_before_confirmation() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::configured_picker_shortcut_filters_before_confirmation",
    ) {
        return;
    }
    let mut app = configured_picker_app("localai");
    let mut state = TuiState::default();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        assert!(try_handle_tui_slash_command(&mut app, &mut state, "/model LocalAI").await);
        type_picker_query(&mut state, "bet");
        let modal = loaded_model_picker(&mut state, &mut app).await;
        assert_eq!(modal.filtered_indices.len(), 1);
        assert_eq!(modal.selected_item().unwrap().value, "beta-model");
        assert_eq!(app.current_model, "openai:fixture-chat");
        process_modal_confirm(&mut state, &mut app).await.unwrap();
        assert_eq!(app.current_model, "localai:beta-model");
        assert!(!state.modal_active());
    });
}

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
        assert!(!show_provider_lists(&mut state, &app).await);
        assert_eq!(provider(&state), "openai");
        let modal = state.modal.as_mut().unwrap();
        assert_eq!(modal.title, "Select Provider (loading model lists)");
        let detail = &modal.selected_item().unwrap().detail;
        assert!(
            detail.starts_with("OpenAI API (api.openai.com, API key) • auth:"),
            "{detail}"
        );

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
        wait_for_picker_task(state.provider_lists.as_ref().unwrap()).await;
        assert!(show_provider_lists(&mut state, &app).await);
        assert_eq!(provider(&state), "anthropic");
        let modal = state.modal.as_ref().unwrap();
        assert_eq!(modal.title, "Select Provider");
        let first = &modal.items[modal.filtered_indices[0]];
        assert_eq!(first.value, "openai");
        assert!(
            first.detail.contains("• 1 models • anpc-1 •"),
            "{}",
            first.detail
        );

        // Lists that arrive whilst another picker is open leave it alone.
        state.open_modal(PickerModal::new(
            PickerKind::Personality,
            "Other",
            Vec::new(),
        ));
        state.provider_lists = Some(tokio::spawn(std::future::ready(Vec::new())));
        wait_for_picker_task(state.provider_lists.as_ref().unwrap()).await;
        assert!(!show_provider_lists(&mut state, &app).await);
        assert!(state.provider_lists.is_none());
        assert_eq!(state.modal.as_ref().unwrap().title, "Other");
        assert!(state.modal.as_ref().unwrap().items.is_empty());
    });
}

async fn loaded_model_picker(state: &mut TuiState, app: &mut App) -> PickerModal {
    wait_for_picker_task(&state.provider_models.as_ref().unwrap().1).await;
    assert!(show_provider_models(state, app).await);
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
        open_provider_model_modal(&mut state, &app, "moa");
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
        open_provider_model_modal(&mut state, &app, "moa");
        assert!(state.provider_models.is_some());
        state.models_usable_from = Some(std::time::Instant::now());
        state.open_modal(modal);
        assert!(state.provider_models.is_none());
        assert_eq!(state.models_usable_from, None);
        open_provider_model_modal(&mut state, &app, "moa");
        state.close_modal();
        assert!(state.provider_models.is_none());
    });
}

fn insert_auth_provider(
    app: &mut App,
    slug: &str,
    api_key: Option<&str>,
    api_key_env: Option<&str>,
    api_key_env_source: Option<&str>,
) {
    std::sync::Arc::make_mut(&mut app.config)
        .llm_providers
        .insert(
            slug.into(),
            hermes_config::LlmProviderConfig {
                base_url: Some("http://127.0.0.1:9/v1".into()),
                api_key: api_key.map(str::to_owned),
                api_key_env: api_key_env.map(str::to_owned),
                api_key_env_source: api_key_env_source.map(str::to_owned),
                ..Default::default()
            },
        );
}

#[test]
fn configured_provider_picker_reports_configured_auth_without_exposing_keys() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::configured_provider_picker_reports_configured_auth_without_exposing_keys",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    insert_auth_provider(
        &mut app,
        "alpha-direct",
        Some("synthetic-secret"),
        None,
        None,
    );
    insert_auth_provider(&mut app, "beta-env", None, Some(" HERMES_HOME "), None);
    insert_auth_provider(
        &mut app,
        "delta-dedup",
        Some("synthetic-env-key"),
        Some(" HERMES_HOME "),
        Some("HERMES_HOME"),
    );
    insert_auth_provider(
        &mut app,
        "gamma-missing",
        Some("${HERMES_TEST_ABSENT_PICKER_KEY}"),
        Some("HERMES_TEST_ABSENT_PICKER_KEY"),
        None,
    );
    let mut state = TuiState::default();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        state.provider_lists = Some(tokio::spawn(std::future::ready(Vec::new())));
        open_model_provider_modal(&mut state, &app).await;
    });
    let detail = |slug: &str| {
        state
            .modal
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find(|item| item.value == slug)
            .unwrap()
            .detail
            .clone()
    };
    let direct = detail("alpha-direct");
    assert!(direct.ends_with("• auth:config"), "{direct}");
    assert!(!direct.contains("synthetic-secret"), "{direct}");
    let env_only = detail("beta-env");
    assert!(env_only.ends_with("• auth:env:HERMES_HOME"), "{env_only}");
    let dedup = detail("delta-dedup");
    assert!(dedup.ends_with("• auth:env:HERMES_HOME"), "{dedup}");
    assert!(!dedup.contains("synthetic-env-key"), "{dedup}");
    assert!(detail("gamma-missing")
        .contains("auth:missing (setup: /auth gamma-missing or HERMES_TEST_ABSENT_PICKER_KEY)"));
}
