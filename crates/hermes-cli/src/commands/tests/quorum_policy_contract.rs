// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[tokio::test]
async fn quorum_and_claim_commands_persist_policy_without_dispatching_a_turn() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::quorum_and_claim_commands_persist_policy_without_dispatching_a_turn",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    app.messages
        .push(hermes_core::Message::system("Existing system instruction"));
    app.messages.push(hermes_core::Message::user(
        "[QUORUM_MODE] Existing user message",
    ));

    handle_quorum_command(&mut app, &[]).await.unwrap();
    assert!(latest_ui_assistant_text(&app).contains("enabled=false"));
    handle_quorum_command(&mut app, &["run"]).await.unwrap();
    assert!(!app.quorum_armed_once);
    assert!(latest_ui_assistant_text(&app).contains("Quorum mode is OFF"));
    for (args, expected) in [
        (&["voters"][..], "Usage: /quorum voters"),
        (&["models"][..], "Usage: /quorum models"),
        (&["unknown"][..], "Usage: /quorum [status"),
    ] {
        handle_quorum_command(&mut app, args).await.unwrap();
        assert!(latest_ui_assistant_text(&app).contains(expected));
    }

    handle_quorum_command(&mut app, &["on"]).await.unwrap();
    assert!(load_quorum_policy().unwrap().enabled);
    assert_eq!(std::env::var("HERMES_QUORUM_ENABLED").as_deref(), Ok("1"));
    for (value, count) in [("99", 8), ("1", 2), ("invalid", 3)] {
        handle_quorum_command(&mut app, &["voters", value])
            .await
            .unwrap();
        assert_eq!(load_quorum_policy().unwrap().voters, count);
        let hints: Vec<_> = app
            .messages
            .iter()
            .filter_map(|message| {
                let text = message.content.as_deref()?;
                (message.role == hermes_core::MessageRole::System
                    && text.starts_with("[QUORUM_MODE] "))
                .then_some(text)
            })
            .collect();
        assert_eq!(hints.len(), 1);
        assert!(hints[0].contains(&format!("at least {count} independent hypotheses")));
    }
    handle_quorum_command(&mut app, &["run"]).await.unwrap();
    assert!(app.quorum_armed_once);
    assert!(latest_ui_assistant_text(&app).contains("armed for subsequent turns"));
    handle_quorum_command(&mut app, &["off"]).await.unwrap();
    assert!(!app.quorum_armed_once);
    assert!(!load_quorum_policy().unwrap().enabled);
    assert_eq!(std::env::var("HERMES_QUORUM_ENABLED").as_deref(), Ok("0"));
    assert_eq!(app.messages.len(), 2);
    assert_eq!(
        app.messages[0].content.as_deref(),
        Some("Existing system instruction")
    );
    assert_eq!(
        app.messages[1].content.as_deref(),
        Some("[QUORUM_MODE] Existing user message")
    );

    handle_claims_command(&mut app, &["on"]).unwrap();
    assert!(load_claim_verifier_policy().unwrap().enabled);
    handle_claims_command(&mut app, &[]).unwrap();
    assert!(latest_ui_assistant_text(&app).contains("enabled=true"));
    handle_claims_command(&mut app, &["off"]).unwrap();
    assert!(!load_claim_verifier_policy().unwrap().enabled);
    assert_eq!(
        std::env::var("HERMES_CLAIM_VERIFIER_ENABLED").as_deref(),
        Ok("0")
    );
    handle_claims_command(&mut app, &["unknown"]).unwrap();
    assert_eq!(
        latest_ui_assistant_text(&app),
        "Usage: /claims [status|on|off]"
    );
}

#[tokio::test]
async fn quorum_models_save_the_explicit_openai_choices() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::quorum_models_save_the_explicit_openai_choices",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    app.current_model = "openai:gpt-5.5".into();
    handle_quorum_command(
        &mut app,
        &["models", "gpt-4o-mini,openai:gpt-4.1,gpt-4o-mini"],
    )
    .await
    .expect("save voter list");
    let policy = load_quorum_policy().expect("read voter list");
    assert_eq!(policy.models, ["openai:gpt-4o-mini", "openai:gpt-4.1"]);
}

#[tokio::test]
async fn quorum_models_resolve_and_persist_offline_catalogue_choices() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::quorum_models_resolve_and_persist_offline_catalogue_choices",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    let mut cfg = (*app.config).clone();
    cfg.llm_providers.insert(
        "fixture-provider".into(),
        hermes_config::LlmProviderConfig {
            discover_models: false,
            ..Default::default()
        },
    );
    app.config = std::sync::Arc::new(cfg);
    app.current_model = "moa:default".into();
    handle_quorum_command(&mut app, &["on"]).await.unwrap();
    handle_quorum_command(
        &mut app,
        &[
            "models",
            "defaul, moa:zzzzzzzz, MOA:DEFAULT, :missing-provider, moa:, fixture-provider:independent",
        ],
    )
    .await
    .unwrap();

    let policy = load_quorum_policy().unwrap();
    assert!(policy.enabled);
    assert_eq!(
        policy.models,
        ["moa:default", "fixture-provider:independent"]
    );
    let notice = latest_ui_assistant_text(&app);
    assert!(notice.contains("moa:defaul -> moa:default"), "{notice}");
    assert!(
        notice.contains("moa:zzzzzzzz -> moa:default (close: (none))"),
        "{notice}"
    );
    assert!(app.messages.iter().any(|message| {
        message.role == hermes_core::MessageRole::System
            && message.content.as_deref().is_some_and(|text| {
                text.starts_with("[QUORUM_MODE] ")
                    && text.contains("moa:default, fixture-provider:independent")
            })
    }));
    assert!(!app.quorum_armed_once);

    handle_quorum_command(&mut app, &["models", ", "])
        .await
        .unwrap();
    assert!(load_quorum_policy().unwrap().models.is_empty());
    assert_eq!(
        latest_ui_assistant_text(&app),
        "Quorum models updated: (none)"
    );
}

#[tokio::test]
async fn quorum_artifact_status_prefers_the_latest_from_the_current_session() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::quorum_artifact_status_prefers_the_latest_from_the_current_session",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    handle_swarm_command(&mut app, &[]).await.unwrap();
    let status = latest_ui_assistant_text(&app);
    assert!(status.contains("latest_artifact=(none yet)"));
    let (_, notes) = status
        .split_once("\nnotes:\n")
        .expect("swarm runtime notes");
    assert_eq!(
        notes.lines().collect::<Vec<_>>(),
        swarm_runtime_status()
            .notes
            .iter()
            .map(|note| format!("- {note}"))
            .collect::<Vec<_>>()
    );
    let empty = "No swarm/quorum artifact exists in this scope.";
    for args in [&["artifact"][..], &["artifact", "global"]] {
        handle_swarm_command(&mut app, args).await.unwrap();
        assert_eq!(latest_ui_assistant_text(&app), empty);
    }

    let output = app.state_root.join("quorum");
    std::fs::create_dir_all(&output).unwrap();
    let write_artifact = |name: &str, seconds: u64| {
        let path = output.join(name);
        std::fs::write(&path, b"{}").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)),
            )
            .unwrap();
        path
    };

    let other = write_artifact(&format!("{}-other-123.json", app.session_id), 1_700_000_003);
    write_artifact("orphan.json", 1_700_000_004);
    #[cfg(unix)]
    std::os::unix::fs::symlink(output.join("orphan.json"), output.join("foreign-link.json"))
        .expect("symlinked artifact");
    std::fs::create_dir(output.join("foreign-999.json")).expect("non-file artifact");
    handle_swarm_command(&mut app, &["status"])
        .await
        .expect("session status");
    assert!(latest_ui_assistant_text(&app).contains("latest_artifact=(none yet)"));
    handle_swarm_command(&mut app, &["artifact"])
        .await
        .expect("session scope");
    assert_eq!(latest_ui_assistant_text(&app), empty);
    handle_swarm_command(&mut app, &["artifact", "global"])
        .await
        .expect("global scope");
    assert!(latest_ui_assistant_text(&app).contains(&other.display().to_string()));
    handle_swarm_command(&mut app, &["artifact", "unknown"])
        .await
        .expect("invalid scope");
    assert!(latest_ui_assistant_text(&app).contains("Usage:"));

    write_artifact(&format!("{}-older.json", app.session_id), 1_700_000_000);
    let latest = write_artifact(&format!("{}-latest.json", app.session_id), 1_700_000_001);
    write_artifact(&format!("{}-notes.txt", app.session_id), 1_700_000_005);
    handle_swarm_command(&mut app, &["status"]).await.unwrap();
    let missing = latest_ui_assistant_text(&app);
    assert!(missing.contains("different or unknown session"));
    assert!(!missing.contains(&latest.display().to_string()));

    std::fs::write(
        &latest,
        serde_json::json!({
            "session_id": app.session_id,
            "saved_at": "2026-01-02T03:04:05Z",
            "voters": [{}, {}]
        })
        .to_string(),
    )
    .unwrap();
    handle_swarm_command(&mut app, &["status"]).await.unwrap();
    assert!(
        latest_ui_assistant_text(&app).contains(&format!("latest_artifact={}", latest.display()))
    );
    handle_swarm_command(&mut app, &["artifact"]).await.unwrap();
    let summary = latest_ui_assistant_text(&app);
    assert!(summary.contains(&format!("path={}", latest.display())));
    assert!(summary.contains(&format!("session_id={}", app.session_id)));
    assert!(summary.contains("saved_at=2026-01-02T03:04:05Z\nvoters=2"));

    std::fs::write(&latest, r#"{"session_id":"another","voters":[1]}"#)
        .expect("mismatched session");
    for command in ["status", "artifact"] {
        handle_swarm_command(&mut app, &[command]).await.unwrap();
        let mismatch = latest_ui_assistant_text(&app);
        assert!(mismatch.contains("different or unknown session"));
        assert!(!mismatch.contains(&latest.display().to_string()));
        assert!(!mismatch.contains("voters="));
    }
    handle_swarm_command(&mut app, &["artifact", "global"])
        .await
        .unwrap();
    assert!(latest_ui_assistant_text(&app).contains("session_id=another"));

    std::fs::write(&latest, b"incomplete artifact").unwrap();
    for command in ["status", "artifact"] {
        handle_swarm_command(&mut app, &[command]).await.unwrap();
        let summary = latest_ui_assistant_text(&app);
        assert!(!summary.contains(&latest.display().to_string()));
        assert!(summary.contains("(unable to parse artifact summary)"));
    }
    handle_swarm_command(&mut app, &["artifact", "global"])
        .await
        .unwrap();
    let summary = latest_ui_assistant_text(&app);
    assert!(summary.contains(&format!("path={}", latest.display())));
    assert!(summary.contains("(unable to parse artifact summary)"));
}
