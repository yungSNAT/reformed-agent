use super::*;
use crate::test_env_lock::EnvGuard;

async fn make_app() -> App {
    let cli = <crate::cli::Cli as clap::Parser>::try_parse_from(["hermes"])
        .expect("default cli args should parse");
    App::new(cli).await.expect("app should construct")
}

#[tokio::test]
async fn pending_agent_interrupt_preserves_the_prompt_and_notifies_the_tui() {
    if !crate::isolated_test_profile::enter(
        "app::coverage_gen_app_app_impl_interaction::pending_agent_interrupt_preserves_the_prompt_and_notifies_the_tui",
    ) {
        return;
    }

    std::env::set_var("HERMES_CONTEXTLATTICE_UI_STATUS", "0");
    std::fs::write(
        hermes_home_dir().join("config.yaml"),
        r#"model: ollama-local:fixture-model
llm_providers:
  ollama-local:
    base_url: http://127.0.0.1:9/v1
streaming:
  enabled: true
"#,
    )
    .unwrap();
    let mut app = make_app().await;
    let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(events_tx)));
    app.agent.interrupt.interrupt(None);

    let prompt = "Summarise the field notes.";
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        app.submit_user_message(prompt),
    )
    .await
    .expect("the interrupted turn must finish")
    .unwrap();
    assert!(std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| matches!(event, crate::tui::Event::AgentDone)));
    let notice = "[Agent execution interrupted]";
    assert_eq!(
        app.ui_messages.last().unwrap().message.content.as_deref(),
        Some(notice)
    );
    let saved = SessionPersistence::new(&app.state_root)
        .load_session(&app.session_id)
        .unwrap();
    assert!(saved.iter().any(|message| {
        message.role == hermes_core::MessageRole::User && message.content.as_deref() == Some(prompt)
    }));
    assert!(saved
        .iter()
        .all(|message| message.content.as_deref() != Some(notice)));
}

#[tokio::test]
async fn startup_prunes_expired_sessions_and_keeps_recent_messages() {
    use hermes_core::Message;

    if !crate::isolated_test_profile::enter(
        "app::coverage_gen_app_app_impl_interaction::startup_prunes_expired_sessions_and_keeps_recent_messages",
    ) {
        return;
    }

    let home = hermes_home_dir();
    std::fs::write(
        home.join("config.yaml"),
        r#"model: ollama-local:fixture-model
llm_providers:
  ollama-local:
    base_url: http://127.0.0.1:9/v1
sessions:
  auto_prune: true
  retention_days: 30
  vacuum_after_prune: true
"#,
    )
    .unwrap();
    let store = SessionPersistence::new(&home);
    let expired = [Message::user("Expired fixture message")];
    let recent = [
        Message::user("Recent fixture question"),
        Message::assistant("Recent fixture answer"),
    ];
    store
        .persist_session("expired", &expired, None, None, None, None)
        .unwrap();
    store
        .persist_session("recent", &recent, None, None, None, None)
        .unwrap();
    let connection = rusqlite::Connection::open(store.db_path()).unwrap();
    assert_eq!(
        connection
            .execute(
                "UPDATE sessions SET updated_at = ?1 WHERE id = ?2",
                ["2000-01-01T00:00:00Z", "expired"],
            )
            .unwrap(),
        1
    );
    drop(connection);

    let app = make_app().await;
    assert_eq!(app.current_model, "ollama-local:fixture-model");
    let expired_exists: bool = rusqlite::Connection::open(store.db_path())
        .unwrap()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
            ["expired"],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!expired_exists);
    assert!(store.load_session("expired").unwrap().is_empty());
    assert_eq!(store.load_session("recent").unwrap(), recent);
}

#[tokio::test]
async fn interaction_surface_behaviour() {
    if run_isolated("interaction_surface_behaviour") {
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let _guard = EnvGuard::set("HERMES_HOME", tmp.path());

    let mut app = make_app().await;

    // Empty input is a no-op and is not stored in history.
    let history_before = app.input_history.len();
    assert!(app.handle_input("   ").await.is_ok());
    assert_eq!(app.input_history.len(), history_before);

    // Empty command is a no-op.
    assert!(app.handle_command("   ").await.is_ok());
    assert_eq!(app.input_history.len(), history_before);

    // Undo with no user messages yields nothing.
    app.messages.clear();
    assert!(app.undo_last().is_none());
    assert!(app.messages.is_empty());

    // Retry with no user messages is a no-op.
    assert!(app.retry_last().await.is_ok());
    assert!(app.messages.is_empty());

    // Finalizing an empty interrupted session is a no-op.
    app.session_objective = None;
    assert!(app
        .finalize_interrupted_tui_session(None, "test-exit")
        .is_ok());
    assert!(app.messages.is_empty());

    // Empty model names are rejected.
    let err = app
        .try_switch_model("   ")
        .expect_err("empty model must fail");
    assert!(matches!(err, AgentError::Config(_)));
    assert!(err.to_string().contains("model cannot be empty"));

    // A failed model switch keeps the previous model.
    let previous_model = app.current_model.clone();
    app.force_model_rebuild_failure_for_test("openai:coverage-fail-model");
    app.switch_model("openai:coverage-fail-model");
    assert_eq!(app.current_model, previous_model);

    // Personality switch updates state.
    app.switch_personality("pirate");
    assert_eq!(app.current_personality.as_deref(), Some("pirate"));

    // Passive auth verification reports a structured summary.
    let report = app
        .verify_runtime_auth(false)
        .await
        .expect("verify auth should succeed");
    assert!(report.starts_with("Auth verify\nprovider: "));
    assert!(report.contains("mode: passive"));
    assert!(report.contains("credential: "));
    assert!(report.contains(&format!("model: {}", app.current_model)));

    // Slash quit via handle_command stops the app.
    app.running = true;
    assert!(app.handle_command("/quit").await.is_ok());
    assert!(!app.running);

    // Command without leading slash is routed through handle_input.
    app.running = true;
    let before = app.input_history.len();
    assert!(app.handle_command("quit").await.is_ok());
    assert!(!app.running);
    assert_eq!(app.input_history.len(), before + 1);
    assert_eq!(app.input_history.last().map(String::as_str), Some("/quit"));
}

/// Runs `test` of this module alone in a child test process; see
/// [`crate::test_env_lock::run_isolated`].
fn run_isolated(test: &str) -> bool {
    crate::test_env_lock::run_isolated(module_path!(), test)
}
