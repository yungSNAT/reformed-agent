// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test]
async fn model_commands_keep_the_provider_in_use() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::model_commands_keep_the_provider_in_use",
    ) {
        return;
    }
    std::env::set_var("HERMES_MODEL_CATALOG_GUARD", "0");
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    let path = app.state_root.join("config.yaml");

    for (current, typed, expected) in [
        ("ollama:qwen3:8b", "llama3:8b", "ollama:llama3:8b"),
        ("ollama:qwen3:8b", "gpt-4o-mini", "ollama:gpt-4o-mini"),
        ("ollama:qwen3:8b", "mistral:7b", "ollama:mistral:7b"),
        ("ollama:qwen3:8b", "openai:gpt-4o", "openai:gpt-4o"),
        ("openai:gpt-5.5", "llama4:scout", "openai:llama4:scout"),
        ("ollama:qwen3:8b", "qwen", "ollama:qwen"),
        ("ollama:qwen3:8b", "auto", "ollama:auto"),
    ] {
        app.current_model = current.into();
        let report = command_output(&mut app, "/model", &["explain", typed]).await;
        assert!(report.contains(&format!("target: {expected}\n")), "{report}");
        let chain = command_output(&mut app, "/model", &["failover", "set", typed]).await;
        assert!(chain.contains(&format!("Failover chain set: {expected}")), "{chain}");
        command_output(&mut app, "/config", &["set", "model", typed]).await;
        assert_eq!(app.config.model.as_deref(), Some(expected));
        assert_eq!(app.current_model, expected);
        app.current_model = current.into();
        command_output(&mut app, "/model", &[typed]).await;
        assert_eq!(app.current_model, expected);
        let saved = hermes_config::load_user_config_file(&path).unwrap();
        assert_eq!(saved.model.as_deref(), Some(expected));
    }

    // `/model mistral` lists that provider's models, so only `/config` takes the name.
    app.current_model = "ollama:qwen3:8b".into();
    command_output(&mut app, "/config", &["set", "model", "mistral"]).await;
    assert_eq!(app.current_model, "ollama:mistral");

    // `--provider` has already chosen for the name.
    app.current_model = "ollama:qwen3:8b".into();
    command_output(&mut app, "/model", &["7b", "--provider", "mistral"]).await;
    assert_eq!(app.current_model, "mistral:7b");
}

#[tokio::test]
async fn quorum_models_keep_the_provider_in_use() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::quorum_models_keep_the_provider_in_use",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    Arc::make_mut(&mut app.config)
        .llm_providers
        .insert("lab".into(), Default::default());
    app.current_model = "lab:nova".into();
    handle_quorum_command(
        &mut app,
        &["models", "llama3:8b,mistral:7b,gpt-4o-mini,:x,nosuch:y"],
    )
    .await
    .expect("save voter list");
    let policy = load_quorum_policy().expect("read voter list");
    let expected = ["lab:llama3:8b", "lab:mistral:7b", "lab:gpt-4o-mini", "lab:nosuch:y"];
    assert_eq!(policy.models, expected);
}

#[test]
fn an_editor_model_without_a_provider_uses_the_one_in_the_settings() {
    let settings = |model: Option<&str>| GatewayConfig {
        model: model.map(str::to_string),
        ..GatewayConfig::default()
    };
    let mut session = hermes_acp::SessionState::new("editor".into(), ".".into());
    for (chosen, expected) in [
        (None, "ollama:qwen3:8b"),
        (Some("llama3.2"), "ollama:llama3.2"),
        (Some("llama3:8b"), "ollama:llama3:8b"),
        (Some("mistral:7b"), "ollama:mistral:7b"),
        (Some("openai:gpt-4o"), "openai:gpt-4o"),
    ] {
        session.model = chosen.map(str::to_string);
        assert_eq!(acp_model(&settings(Some("ollama:qwen3:8b")), &session), expected);
    }
    session.model = None;
    assert_eq!(acp_model(&settings(None), &session), "dynamic");
}
