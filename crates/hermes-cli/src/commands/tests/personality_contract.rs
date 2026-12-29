// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[tokio::test]
async fn personality_lists_and_switches_named_and_inline_values() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::personality_contract::personality_lists_and_switches_named_and_inline_values",
    ) {
        return;
    }
    let mut app = build_test_app_with_stream(&hermes_config::hermes_home()).await;
    app.current_personality = None;

    let output = command_output(&mut app, "/personality", &[]).await;
    assert!(output.contains("Current: `(none)`"), "{output}");
    assert!(output.lines().any(|line| line == "- `coder`"), "{output}");

    let output = command_output(&mut app, "/personality", &["CoDeR"]).await;
    assert_eq!(output, "Switched personality to `CoDeR`.");
    assert_eq!(app.current_personality.as_deref(), Some("CoDeR"));
    assert_eq!(app.agent.config.personality.as_deref(), Some("CoDeR"));
    let output = command_output(&mut app, "/personality", &["LIST"]).await;
    assert!(output.contains("Current: `CoDeR`"), "{output}");
    assert_eq!(app.current_personality.as_deref(), Some("CoDeR"));

    let output = command_output(&mut app, "/personality", &["fixture-narrator"]).await;
    assert_eq!(
        output,
        "There is no personality called `fixture-narrator`, so nothing changed. Use `/personality list` to see the built-in ones, or write your own in `personalities/fixture-narrator.md` in the home folder."
    );
    assert_eq!(app.agent.config.personality.as_deref(), Some("CoDeR"));

    let home = app.agent.config.hermes_home.clone().unwrap();
    let own = std::path::Path::new(&home).join("personalities");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("fixture-narrator.md"), "Narrate each step.").unwrap();
    for name in ["fixture-narrator", "default"] {
        let output = command_output(&mut app, "/personality", &[name]).await;
        assert_eq!(output, format!("Switched personality to `{name}`."));
        assert_eq!(app.agent.config.personality.as_deref(), Some(name));
    }

    let output = command_output(&mut app, "/personality", &["Use", "short", "sentences"]).await;
    assert_eq!(output, "Switched personality to `Use short sentences`.");
    assert_eq!(app.agent.config.personality.as_deref(), Some("Use short sentences"));

    app.force_model_rebuild_failure_for_test(&app.current_model.clone());
    handle_slash_command(&mut app, "/personality", &["coder"])
        .await
        .expect_err("a failed rebuild is reported");
    assert_eq!(app.current_personality.as_deref(), Some("Use short sentences"));
    app.force_model_rebuild_failure_for_test("");

    let output = command_output(&mut app, "/personality", &["None"]).await;
    assert_eq!(output, "Switched personality to `None`.");
    assert_eq!(app.current_personality, None);
    assert_eq!(app.agent.config.personality, None);
}

#[tokio::test]
async fn the_configured_personality_reaches_the_first_agent() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::personality_contract::the_configured_personality_reaches_the_first_agent",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    std::fs::write(home.join("config.yaml"), "personality: coder\n").unwrap();
    let cli = <crate::cli::Cli as clap::Parser>::try_parse_from(["reformed"]).unwrap();
    let app = App::new(cli).await.unwrap();
    assert_eq!(app.agent.config.personality.as_deref(), Some("coder"));
}

#[tokio::test]
async fn a_loaded_chat_uses_its_own_personality_or_the_configured_one() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::personality_contract::a_loaded_chat_uses_its_own_personality_or_the_configured_one",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    app.state_root = home.clone();
    Arc::make_mut(&mut app.config).personality = Some("coder".into());
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    for (name, saved) in [("own", Some("technical")), ("plain", None)] {
        let chat = serde_json::json!({
            "session_info": {"session_id": name, "personality": saved},
            "messages": [{"role": "User", "content": "question"}],
        });
        std::fs::write(home.join(format!("sessions/{name}.json")), chat.to_string()).unwrap();
    }

    for command in ["/load", "/resume"] {
        for (name, expected) in [("own", "technical"), ("plain", "coder")] {
            command_output(&mut app, "/personality", &["concise"]).await;
            command_output(&mut app, command, &[name]).await;
            assert_eq!(app.current_personality.as_deref(), Some(expected), "{command} {name}");
            assert_eq!(app.agent.config.personality.as_deref(), Some(expected), "{command} {name}");
        }
    }
}

#[tokio::test]
async fn a_reload_takes_an_edited_personality_and_keeps_a_chosen_one_otherwise() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::personality_contract::a_reload_takes_an_edited_personality_and_keeps_a_chosen_one_otherwise",
    ) {
        return;
    }
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    app.state_root = home.clone();
    command_output(&mut app, "/personality", &["concise"]).await;
    for (config, expected) in [("max_turns: 7\n", "concise"), ("personality: coder\n", "coder")] {
        std::fs::write(home.join("config.yaml"), config).unwrap();
        command_output(&mut app, "/reload", &[]).await;
        assert_eq!(app.current_personality.as_deref(), Some(expected));
        assert_eq!(app.agent.config.personality.as_deref(), Some(expected));
    }
}
