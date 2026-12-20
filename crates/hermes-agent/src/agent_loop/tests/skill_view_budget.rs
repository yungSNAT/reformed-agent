#[test]
fn agent_turn_keeps_a_skill_whole_but_cuts_its_file_reads() {
    let body = "k".repeat(5_000);
    let returned = body.clone();
    let mut registry = ToolRegistry::new();
    registry.register(
        "skill_view",
        ToolSchema::new("skill_view", "View a skill", JsonSchema::new("object")),
        Arc::new(move |_args| Ok(returned.clone())),
    );
    let mut config = AgentConfig {
        max_turns: 3,
        skip_memory: true,
        skip_context_files: true,
        budget_pressure_enabled: false,
        budget: hermes_core::BudgetConfig {
            max_result_size_chars: 1_000,
            ..hermes_core::BudgetConfig::default()
        },
        ..AgentConfig::default()
    };
    let _home = isolate_route_learning_home(&mut config);
    // Asks for the skill and one of its files in one turn, then stops.
    let view = |id: &str, arguments: &str| hermes_core::ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: "skill_view".into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    };
    let provider = Arc::new(PromptRecorder::default());
    *provider.first_calls.lock().expect("calls lock") = Some(vec![
        view("view_skill", r#"{"name":"big"}"#),
        view("view_file", r#"{"name":"big","file_path":"ref.md"}"#),
    ]);
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    block_on(agent.run(vec![Message::user("use the big skill")], None)).expect("run");

    let seen = provider.seen.lock().expect("seen lock");
    let sent = |id: &str| {
        seen[1]
            .iter()
            .find(|m| m.tool_call_id.as_deref() == Some(id))
            .and_then(|m| m.content.clone())
            .unwrap_or_else(|| panic!("result {id} was not sent"))
    };
    assert_eq!(sent("view_skill"), body);
    assert_eq!(sent("view_file"), crate::budget::truncate_result(&body, 1_000));
}
