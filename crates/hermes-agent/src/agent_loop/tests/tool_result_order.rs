/// Replies with one batch of tool calls, then with text, and keeps what it was sent.
struct OneToolTurnProvider {
    calls: Vec<ToolCall>,
    requests: Mutex<Vec<Vec<Message>>>,
}

#[async_trait::async_trait]
impl LlmProvider for OneToolTurnProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(messages.to_vec());
        let message = if requests.len() == 1 {
            Message::assistant_with_tool_calls(None, self.calls.clone())
        } else {
            Message::assistant("observed src/lib.rs")
        };
        Ok(hermes_core::LlmResponse {
            finish_reason: Some("stop".into()),
            message,
            usage: None,
            model: "fixture-model".into(),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        unreachable!("this fixture only runs without streaming")
    }
}

fn fixture_tool_call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    }
}

fn assert_policy_note_follows_tool_results(
    runtime: &tokio::runtime::Runtime,
    registry: &Arc<ToolRegistry>,
    schemas: &[ToolSchema],
    case: &str,
    calls: Vec<ToolCall>,
) {
    let mut config = AgentConfig {
        max_turns: 3,
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        invalid_tool_json_max_retries: 1,
        ..Default::default()
    };
    let _home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(OneToolTurnProvider {
        calls,
        requests: Mutex::default(),
    });
    let agent = AgentLoop::new(config, registry.clone(), provider.clone());
    runtime
        .block_on(agent.run(
            vec![Message::user("review src/lib.rs")],
            Some(schemas.to_vec()),
        ))
        .unwrap();

    let requests = provider.requests.lock().unwrap();
    let sent = &requests[1];
    let at = sent
        .iter()
        .position(|message| message.tool_calls.is_some())
        .unwrap_or_else(|| panic!("{case}: no tool calls in {sent:?}"));
    let answered: Vec<_> = sent[at + 1..]
        .iter()
        .map_while(|message| message.tool_call_id.as_deref())
        .collect();
    assert_eq!(answered, ["a", "b"], "{case}: {sent:?}");
    let note = &sent[at + 3];
    assert_eq!(note.role, MessageRole::System, "{case}");
    let text = note.content.as_deref().unwrap();
    assert!(text.contains("[SYSTEM]"), "{case}: {text}");
}

/// OpenAI-compatible APIs reject a request where anything stands between a tool
/// call and its result, so the policy note about the calls has to come after.
#[test]
fn a_policy_note_never_separates_tool_calls_from_their_results() {
    let _env = env_test_lock();
    let _profile = EnvVarGuard::set("HERMES_REPO_REVIEW_TOOL_PROFILE_MODE", "balanced");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let schemas = ["read_file", "telegram_send"]
        .map(|name| ToolSchema::new(name, name, JsonSchema::new("object")));
    let mut registry = ToolRegistry::new();
    for schema in &schemas {
        registry.register(&schema.name, schema.clone(), Arc::new(|_| Ok("ok".into())));
    }
    let registry = Arc::new(registry);
    let read = fixture_tool_call("a", "read_file", r#"{"path":"src/lib.rs"}"#);
    // The profile policy drops this call and says so in a note.
    let dropped = fixture_tool_call("z", "telegram_send", r#"{"text":"hi"}"#);

    for (case, second) in [
        (
            "runs",
            fixture_tool_call("b", "read_file", r#"{"path":"src/main.rs"}"#),
        ),
        (
            "unknown tool",
            fixture_tool_call("b", "read_nothing_known", "{}"),
        ),
        (
            "invalid JSON",
            fixture_tool_call("b", "read_file", r#"{"path": oops"#),
        ),
    ] {
        assert_policy_note_follows_tool_results(
            &runtime,
            &registry,
            &schemas,
            case,
            vec![read.clone(), dropped.clone(), second],
        );
    }
}
