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

fn concurrent_order_tools() -> ToolRegistry {
    let (release, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    let mut registry = ToolRegistry::new();
    let schema = |name| ToolSchema::new(name, name, JsonSchema::new("object"));
    registry.register(
        "slow",
        schema("slow"),
        Arc::new(move |_| {
            tokio::task::block_in_place(|| {
                wait.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("third call did not start");
            });
            Ok("slow".into())
        }),
    );
    registry.register("fast", schema("fast"), Arc::new(|_| Ok("fast".into())));
    registry.register(
        "release",
        schema("release"),
        Arc::new(move |_| {
            release.send(()).unwrap();
            Ok("release".into())
        }),
    );
    registry
}

const SKIPPED_BY_STOP_MSG: &str = "Not run: this turn was stopped first.";

fn isolated_order_agent(
    registry: ToolRegistry,
    provider: Arc<dyn LlmProvider>,
) -> (tempfile::TempDir, AgentLoop) {
    isolated_order_agent_with_interrupt(
        registry,
        provider,
        crate::interrupt::InterruptController::new(),
    )
}

#[test]
fn concurrent_results_keep_original_call_order() {
    let _env = env_test_lock();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("multi-thread runtime");
    let mut registry = concurrent_order_tools();
    registry.register(
        "panic",
        ToolSchema::new("panic", "Panic", JsonSchema::new("object")),
        Arc::new(|_| panic!("simulated tool task failure")),
    );
    let (_home, agent) = isolated_order_agent(registry, Arc::new(DummyProvider));
    for (name, args) in [("fast", "{}"), ("fast", "{"), ("panic", "{}")] {
        let calls = [
            fixture_tool_call("slow-id", "slow", "{}"),
            fixture_tool_call("fast-id", name, args),
            fixture_tool_call("release-id", "release", "{}"),
        ];
        let mut errors = Vec::new();
        let results = runtime.block_on(agent.execute_tool_calls(
            &calls,
            0,
            2,
            &[],
            false,
            None,
            None,
            0,
            &mut errors,
        ));
        let ids: Vec<_> = results.iter().map(|r| r.tool_call_id.as_str()).collect();
        assert_eq!(ids, ["slow-id", "fast-id", "release-id"]);
        assert_eq!(
            (results[0].content.as_str(), results[2].content.as_str()),
            ("slow", "release")
        );
        if name == "panic" || args == "{" {
            assert!(results[1].is_error && errors.len() == 1 && errors[0].tool_name == name);
            assert_eq!(errors[0].error, results[1].content);
        } else {
            assert_eq!(results[1].content, "fast");
            assert!(errors.is_empty());
        }
    }
}

#[test]
fn concurrent_results_keep_order_when_stopped_before_dispatch() {
    let _env = env_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let (_home, agent) = isolated_order_agent(concurrent_order_tools(), Arc::new(DummyProvider));
    agent.interrupt.interrupt(None);
    let calls = [
        fixture_tool_call("slow-id", "slow", "{}"),
        fixture_tool_call("fast-id", "fast", "{}"),
        fixture_tool_call("release-id", "release", "{}"),
    ];
    let mut errors = Vec::new();
    let results = runtime.block_on(agent.execute_tool_calls(
        &calls,
        0,
        2,
        &[],
        false,
        None,
        None,
        0,
        &mut errors,
    ));
    let ids: Vec<_> = results.iter().map(|r| r.tool_call_id.as_str()).collect();
    assert_eq!(ids, ["slow-id", "fast-id", "release-id"]);
    assert!(errors.is_empty());
    assert!(results
        .iter()
        .all(|r| r.is_error && r.content == SKIPPED_BY_STOP_MSG));
}

#[test]
fn concurrent_results_stay_in_order_in_history_and_the_next_request() {
    let _env = env_test_lock();
    let _limit = EnvVarGuard::set("HERMES_TOOL_CALL_MAX_CONCURRENCY", "2");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("multi-thread runtime");
    let mut config = AgentConfig {
        max_turns: 3,
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(OneToolTurnProvider {
        calls: vec![
            fixture_tool_call("slow-id", "slow", "{}"),
            fixture_tool_call("fast-id", "fast", "{}"),
            fixture_tool_call("release-id", "release", "{}"),
        ],
        requests: Mutex::default(),
    });
    let registry = Arc::new(concurrent_order_tools());
    let agent = AgentLoop::new(config, registry.clone(), provider.clone());
    let result = runtime
        .block_on(agent.run(
            vec![Message::user("Review src/lib.rs")],
            Some(registry.schemas()),
        ))
        .expect("agent run");
    assert!(result.tool_errors.is_empty());
    let store = crate::SessionPersistence::new(home.path());
    store
        .persist_session("ordered", &result.messages, None, None, None, None)
        .expect("persist");
    let stored = store.load_session("ordered").expect("load");
    let requests = provider.requests.lock().expect("requests lock");
    for messages in [&result.messages, &requests[1], &stored] {
        let ids: Vec<_> = messages
            .iter()
            .filter_map(|m| m.tool_call_id.as_deref())
            .collect();
        assert_eq!(ids, ["slow-id", "fast-id", "release-id"]);
    }
}

#[test]
fn concurrent_results_place_a_delegate_between_local_calls() {
    let _env = env_test_lock();
    let (home, agent) = isolated_order_agent(concurrent_order_tools(), Arc::new(DummyProvider));
    let orch = crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
        &agent,
        home.path().into(),
    );
    let agent = agent.with_sub_agent_orchestrator(Arc::new(orch));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let calls = [
        fixture_tool_call("first", "fast", "{}"),
        fixture_tool_call("middle", "delegate_task", r#"{"task":"reply"}"#),
        fixture_tool_call("last", "fast", "{}"),
    ];
    let mut errors = Vec::new();
    let results = runtime.block_on(agent.execute_tool_calls(
        &calls,
        0,
        3,
        &[],
        false,
        None,
        None,
        usize::MAX,
        &mut errors,
    ));
    let ids: Vec<_> = results.iter().map(|r| r.tool_call_id.as_str()).collect();
    assert_eq!(ids, ["first", "middle", "last"]);
    assert!(errors.is_empty());
    assert_eq!(
        (results[0].content.as_str(), results[2].content.as_str()),
        ("fast", "fast")
    );
    let reply: Value = serde_json::from_str(&results[1].content).expect("delegate json");
    assert_eq!(
        (&reply["status"], &reply["result"]),
        (&json!("completed"), &json!("dummy"))
    );
}
