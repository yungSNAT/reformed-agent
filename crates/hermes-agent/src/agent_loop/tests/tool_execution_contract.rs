// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[test]
fn agent_turn_continues_past_acknowledgements_and_pairs_textual_tool_results() {
    const TOOL_REPLY: &str = "The fixture note is ready.";

    #[derive(Default)]
    struct TextReplyProvider {
        requests: Mutex<Vec<(bool, Vec<Message>)>>,
    }

    impl TextReplyProvider {
        fn next_reply(&self, streaming: bool, messages: &[Message]) -> &'static str {
            let mut requests = self.requests.lock().unwrap();
            requests.push((streaming, messages.to_vec()));
            match requests.len() {
                1 => "I'll inspect the project note.",
                2 => "I will read the fixture note.",
                3 => concat!(
                    "The first note is ready.\n",
                    r#"<tool_call name="fixture_echo"><argument name="text">seed inventory</argument></tool_call>"#,
                ),
                4 => concat!(
                    "The fixture note is ready.\n",
                    r#"<tool_call name="fixture_echo"><argument name="text">seed recount</argument></tool_call>"#,
                ),
                5 => "<thinking>Finish without adding another visible reply.</thinking>",
                n => panic!("unexpected fixture request {n}"),
            }
        }
    }

    #[async_trait::async_trait]
    impl LlmProvider for TextReplyProvider {
        async fn chat_completion(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&Value>,
        ) -> Result<hermes_core::LlmResponse, AgentError> {
            Ok(hermes_core::LlmResponse {
                message: Message::assistant(self.next_reply(false, messages)),
                usage: None,
                model: "fixture-model".into(),
                finish_reason: Some("stop".into()),
            })
        }

        fn chat_completion_stream(
            &self,
            messages: &[Message],
            _tools: &[ToolSchema],
            _max_tokens: Option<u32>,
            _temperature: Option<f64>,
            _model: Option<&str>,
            _extra_body: Option<&Value>,
        ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
            futures::stream::iter([
                Ok(stream_chunk_content(self.next_reply(true, messages))),
                Ok(stream_chunk_finish("stop")),
            ])
            .boxed()
        }
    }

    let _env = env_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let schema = ToolSchema::new(
        "fixture_echo",
        "Echo a local note",
        JsonSchema::new("object"),
    );
    let mut registry = ToolRegistry::new();
    let long_note = "seed recount ".repeat(300);
    let recount = long_note.clone();
    registry.register(
        "fixture_echo",
        schema.clone(),
        Arc::new(move |args| {
            let text = args["text"].as_str().unwrap();
            if text == "seed recount" {
                Ok(recount.clone())
            } else {
                Ok(text.to_string())
            }
        }),
    );
    let registry = Arc::new(registry);
    let context_budget = ContextManager::default_budget().max_context_chars();
    for streaming in [false, true] {
        let mut config = AgentConfig {
            max_turns: 6,
            isolated: true,
            skip_memory: true,
            skip_context_files: true,
            budget_pressure_enabled: false,
            stored_system_prompt: Some("Local fixture session".into()),
            ..Default::default()
        };
        let _home = isolate_route_learning_home(&mut config);
        let provider = Arc::new(TextReplyProvider::default());
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let recorded = warnings.clone();
        let agent = AgentLoop::new(config, registry.clone(), provider.clone()).with_callbacks(
            AgentCallbacks {
                status_callback: Some(Arc::new(move |kind, message| {
                    if kind == "lifecycle" && message.starts_with("Context pressure ") {
                        recorded.lock().unwrap().push(message.to_string());
                    }
                })),
                ..Default::default()
            },
        );
        let input = vec![
            Message::assistant("x".repeat(context_budget * 3 / 4)),
            Message::user("Read the project note using fixture_echo."),
        ];
        let schemas = Some(vec![schema.clone()]);
        let result = if streaming {
            runtime.block_on(agent.run_stream(input, schemas, Some(Box::new(|_| {}))))
        } else {
            runtime.block_on(agent.run(input, schemas))
        }
        .unwrap();

        assert!(result.finished_naturally, "streaming={streaming}");
        assert!(result.tool_errors.is_empty(), "streaming={streaming}");
        assert!(
            result.compressed_transcripts.is_empty(),
            "streaming={streaming}"
        );
        let warnings = warnings.lock().unwrap();
        // The recount crosses the higher tier with less than a five-point rise.
        // Only a tier upgrade can produce both warnings at that distance.
        let [first_warning, second_warning] = warnings.as_slice() else {
            panic!("expected 2 pressure warnings with streaming={streaming}: {warnings:?}");
        };
        let percent = |warning: &str| {
            warning
                .strip_prefix("Context pressure ")
                .and_then(|text| text.split_once("% of compaction threshold"))
                .and_then(|(value, _)| value.parse::<u32>().ok())
                .expect("reported context pressure percentage")
        };
        let lower = percent(first_warning);
        let higher = percent(second_warning);
        assert!(
            (85..95).contains(&lower) && (95..100).contains(&higher) && higher - lower < 5,
            "streaming={streaming}: {warnings:?}"
        );
        let requests = provider.requests.lock().unwrap();
        let [_, (_, first_retry), (_, second_retry), (_, after_first_tool), (_, after_second_tool)] =
            requests.as_slice()
        else {
            panic!("expected 5 fixture requests with streaming={streaming}");
        };
        assert!(requests
            .iter()
            .all(|(called_streaming, _)| *called_streaming == streaming));
        for request in [first_retry, second_retry] {
            let last = request.last().unwrap();
            assert_eq!(last.role, MessageRole::User);
            assert_eq!(last.content.as_deref(), Some(CODEX_CONTINUE_USER_MESSAGE));
        }
        let calls: Vec<_> = result
            .messages
            .iter()
            .filter_map(|message| message.tool_calls.as_ref())
            .flatten()
            .collect();
        let [first_call, second_call] = calls.as_slice() else {
            panic!("expected two persisted tool calls with streaming={streaming}");
        };
        for (call, request, expected) in [
            (first_call, after_first_tool, "seed inventory"),
            (second_call, after_second_tool, long_note.as_str()),
        ] {
            let last = request.last().unwrap();
            assert_eq!(last.role, MessageRole::Tool);
            assert_eq!(last.content.as_deref(), Some(expected));
            assert_eq!(call.function.name, "fixture_echo");
            assert_eq!(last.tool_call_id.as_deref(), Some(call.id.as_str()));
        }
        let final_reply = result.messages.last().unwrap();
        assert_eq!(final_reply.role, MessageRole::Assistant);
        assert_eq!(final_reply.content.as_deref(), Some(TOOL_REPLY));
    }
}

#[test]
fn terminal_delegate_passes_depth_and_remaining_budget_to_the_handler() {
    let mut registry = ToolRegistry::new();
    registry.register(
        "delegate_task",
        ToolSchema::new(
            "delegate_task",
            "Record delegation arguments",
            JsonSchema::new("object"),
        ),
        Arc::new(|args| Ok(args.to_string())),
    );
    let arguments = serde_json::json!({"task": "Summarise the railway timetable"});
    let delegated = AgentLoop::execute_tool_call_terminal(
        &registry,
        "delegate",
        "delegate_task",
        arguments.clone(),
        2,
        1,
        Some(0.25),
    );
    assert_eq!(delegated.tool_call_id, "delegate");
    assert!(!delegated.is_error);
    assert_eq!(
        serde_json::from_str::<Value>(&delegated.content).unwrap(),
        serde_json::json!({
            "task": "Summarise the railway timetable",
            "child_depth": 2,
            "max_depth": 2,
            "parent_budget_remaining_usd": 0.25,
        })
    );

    let refused = AgentLoop::execute_tool_call_terminal(
        &registry,
        "at-limit",
        "delegate_task",
        arguments,
        2,
        2,
        None,
    );
    assert_eq!(refused.tool_call_id, "at-limit");
    assert!(refused.is_error);
    assert_eq!(refused.content, "Delegation depth limit reached (2/2).");
}

#[test]
fn tool_dispatch_accounts_for_errors_and_keeps_valid_results() {
    let _env = env_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(
        "fixture_echo",
        ToolSchema::new(
            "fixture_echo",
            "Return the given text",
            JsonSchema::new("object"),
        ),
        Arc::new(|args| Ok(args["text"].as_str().unwrap().to_string())),
    );
    registry.register(
        "terminal",
        ToolSchema::new(
            "terminal",
            "Runs a local command",
            JsonSchema::new("object"),
        ),
        Arc::new(|_| panic!("the ContextLattice command must be redirected before execution")),
    );
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::new(config, Arc::new(registry), Arc::new(DummyProvider));
    let orchestrator = Arc::new(
        crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
            &agent,
            home.path().to_path_buf(),
        ),
    );
    let agent = agent.with_sub_agent_orchestrator(orchestrator);
    let call = |id: &str, name: &str, arguments: &str| ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    };
    let rejected = [
        (
            call("malformed", "fixture_echo", "{"),
            "Invalid JSON params for tool 'fixture_echo'",
        ),
        (
            call("missing", "missing_fixture", "{}"),
            "Unknown tool 'missing_fixture'",
        ),
        (
            call("bad-delegate", "delegate_task", "{"),
            "Invalid JSON params for tool 'delegate_task'",
        ),
        (
            call("blank-delegate", "delegate_task", r#"{"task":"  "}"#),
            "delegate_task requires non-empty 'task' string.",
        ),
        (
            call(
                "context",
                "terminal",
                r#"{"command":"contextlattice status"}"#,
            ),
            "ContextLattice integration requests must use",
        ),
    ];
    let mut calls: Vec<_> = rejected.iter().map(|(call, _)| call.clone()).collect();
    calls.push(call(
        "valid",
        "fixture_echo",
        r#"{"text":"Northbound timetable"}"#,
    ));
    for concurrency in [1, calls.len()] {
        let mut errors = Vec::new();
        let results = runtime.block_on(agent.execute_tool_calls(
            &calls,
            3,
            concurrency,
            &[],
            true,
            None,
            None,
            usize::MAX,
            &mut errors,
        ));

        assert_eq!(results.len(), calls.len());
        assert_eq!(errors.len(), rejected.len());
        for (call, expected) in &rejected {
            let result = results
                .iter()
                .find(|result| result.tool_call_id == call.id)
                .unwrap();
            assert!(
                result.is_error && result.content.contains(*expected),
                "{result:?}"
            );
            assert!(errors.iter().any(|error| error.turn == 3
                && error.tool_name == call.function.name
                && error.error == result.content));
        }
        let valid = results
            .iter()
            .find(|result| result.tool_call_id == "valid")
            .unwrap();
        assert!(!valid.is_error);
        assert_eq!(valid.content, "Northbound timetable");
    }

    let limit = agent.resolve_max_delegate_depth();
    let agent = agent.with_delegate_depth(limit);
    let mut errors = Vec::new();
    let results = runtime.block_on(agent.execute_tool_calls(
        &[call(
            "depth",
            "delegate_task",
            r#"{"task":"Summarise the timetable"}"#,
        )],
        4,
        1,
        &[],
        false,
        None,
        None,
        usize::MAX,
        &mut errors,
    ));
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].tool_call_id, "depth");
    assert!(results[0].is_error);
    assert_eq!(
        results[0].content,
        format!("Delegation depth limit reached ({limit}/{limit}).")
    );
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].tool_name, "delegate_task");
    assert_eq!(errors[0].turn, 4);
    assert_eq!(errors[0].error, results[0].content);
}

/// A stop ends the batch: a call that has not started never runs.
#[tokio::test]
async fn a_stop_skips_the_calls_that_have_not_started() {
    let interrupt = crate::interrupt::InterruptController::new();
    let stop = interrupt.clone();
    let mut registry = ToolRegistry::new();
    registry.register(
        "fixture_stop",
        ToolSchema::new("fixture_stop", "Test tool", JsonSchema::new("object")),
        Arc::new(move |_args| {
            stop.interrupt(None);
            Ok("ran".into())
        }),
    );
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::with_interrupt(
        config,
        Arc::new(registry),
        Arc::new(DummyProvider),
        interrupt,
    );
    let calls = ["first", "second"].map(|id| ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: "fixture_stop".into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    });
    let mut errors = Vec::new();
    let results = agent
        .execute_tool_calls(
            &calls,
            1,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    let results: Vec<_> = results
        .iter()
        .map(|r| (r.tool_call_id.as_str(), r.is_error, r.content.as_str()))
        .collect();
    assert_eq!(
        results,
        [
            ("first", false, "ran"),
            ("second", true, "Not run: this turn was stopped first."),
        ]
    );
    assert!(errors.is_empty());

    // The turn is still stopped, so no subagent starts either.
    let orchestrator = crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
        &agent,
        home.path().to_path_buf(),
    );
    let agent = agent.with_sub_agent_orchestrator(Arc::new(orchestrator));
    let delegate = ToolCall {
        id: "delegate".into(),
        function: hermes_core::FunctionCall {
            name: "delegate_task".into(),
            arguments: r#"{"task":"Summarise the timetable","background":true}"#.into(),
        },
        extra_content: None,
    };
    let results = agent
        .execute_tool_calls(
            &[delegate],
            1,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].content, "Not run: this turn was stopped first.");
    assert!(errors.is_empty());
}

/// Records the tool names each request offers.
#[derive(Default)]
struct OfferedToolsProvider(Mutex<Vec<Vec<String>>>);

#[async_trait::async_trait]
impl LlmProvider for OfferedToolsProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let names = tools.iter().map(|tool| tool.name.clone()).collect();
        self.0.lock().unwrap().push(names);
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("done"),
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

#[tokio::test]
async fn a_delegation_that_names_a_toolset_offers_only_the_parents_tools() {
    let mut registry = ToolRegistry::new();
    for name in ["read_file", "privileged_tool"] {
        registry.register(
            name,
            ToolSchema::new(name, "Test tool", JsonSchema::new("object")),
            Arc::new(|_args| Ok("ran".into())),
        );
    }
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(OfferedToolsProvider::default());
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone());
    let orchestrator = crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
        &agent,
        home.path().to_path_buf(),
    );
    let agent = agent.with_sub_agent_orchestrator(Arc::new(orchestrator));
    let delegate = ToolCall {
        id: "delegate".into(),
        function: hermes_core::FunctionCall {
            name: "delegate_task".into(),
            arguments: r#"{"task":"Summarise the timetable","toolset":"everything"}"#.into(),
        },
        extra_content: None,
    };
    let mut errors = Vec::new();
    let results = agent
        .execute_tool_calls(
            &[delegate],
            1,
            1,
            &[ToolSchema::new(
                "read_file",
                "Test tool",
                JsonSchema::new("object"),
            )],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    assert_eq!(results.len(), 1);
    assert!(errors.is_empty());
    let child: Value = serde_json::from_str(&results[0].content).unwrap();
    assert_eq!(child["status"], "completed");
    assert_eq!(*provider.0.lock().unwrap(), [["read_file"]]);
}

/// Asks for `calls`, or stops the run and never answers when there are none.
struct StopProvider {
    stop: crate::interrupt::InterruptController,
    calls: Vec<ToolCall>,
}

#[async_trait::async_trait]
impl LlmProvider for StopProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        if self.calls.is_empty() {
            self.stop.interrupt(None);
            return std::future::pending().await;
        }
        Ok(hermes_core::LlmResponse {
            message: Message::assistant_with_tool_calls(None, self.calls.clone()),
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("tool_calls".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

/// Runs a turn whose tool stops it.
async fn stopped_run(calls: Vec<ToolCall>) -> AgentResult {
    let interrupt = crate::interrupt::InterruptController::new();
    let stop = interrupt.clone();
    let mut registry = ToolRegistry::new();
    registry.register(
        "fixture_stop",
        ToolSchema::new("fixture_stop", "Test tool", JsonSchema::new("object")),
        Arc::new(move |_args| {
            stop.interrupt(None);
            Ok("ran".into())
        }),
    );
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        ..Default::default()
    };
    let _home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(StopProvider {
        stop: interrupt.clone(),
        calls,
    });
    let agent = AgentLoop::with_interrupt(config, Arc::new(registry), provider, interrupt.clone());
    let run = agent.run(vec![Message::user("Check the timetable")], None);
    let result = tokio::time::timeout(std::time::Duration::from_secs(30), run)
        .await
        .expect("the stop ends the run")
        .expect("run");
    assert!(result.interrupted);
    assert!(!interrupt.is_interrupted(), "the next turn can run");
    result
}

#[tokio::test]
async fn a_stop_does_not_wait_for_the_model() {
    let result = stopped_run(Vec::new()).await;
    assert!(result.messages.iter().all(|m| m.role != MessageRole::Tool));
}

/// More calls than can run at once, so that the stop skips enough to pass the rollback threshold.
#[tokio::test]
async fn a_stop_keeps_the_results_of_the_calls_that_ran() {
    let calls: Vec<_> = (0..100)
        .map(|n| ToolCall {
            id: format!("call-{n}"),
            function: hermes_core::FunctionCall {
                name: "fixture_stop".into(),
                arguments: format!(r#"{{"n":{n}}}"#),
            },
            extra_content: None,
        })
        .collect();
    let result = stopped_run(calls).await;
    let results: Vec<_> = result
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .filter_map(|m| m.content.as_deref())
        .collect();
    assert_eq!(results.len(), 100, "every call has a result");
    let skipped = results.iter().filter(|c| c.contains("Not run")).count();
    assert!((3..100).contains(&skipped), "{skipped} skipped");
}

/// The kanban tools refuse every call below the top level, so a delegated
/// child is not offered them, inherited from its parent or not.
#[test]
fn a_delegated_child_is_not_offered_the_kanban_tools() {
    let mut registry = ToolRegistry::new();
    for name in ["kanban_show", "read_file"] {
        registry.register(
            name,
            ToolSchema::new(name, "Test tool", JsonSchema::new("object")),
            Arc::new(|_args| Ok(String::new())),
        );
    }
    let mut config = AgentConfig::default();
    let _home = isolate_route_learning_home(&mut config);
    let parent = AgentLoop::new(config, Arc::new(registry), Arc::new(CounterReplyProvider));
    let offered = |agent: &AgentLoop, tools: Option<Vec<ToolSchema>>| {
        let mut names: Vec<String> = agent
            .tool_schemas_for_turn(tools)
            .into_iter()
            .map(|schema| schema.name)
            .collect();
        names.sort();
        names
    };
    let inherited = parent.tool_registry.schemas();
    assert_eq!(offered(&parent, None), ["kanban_show", "read_file"]);

    let child = parent.with_delegate_depth(1);
    assert_eq!(offered(&child, None), ["read_file"]);
    assert_eq!(offered(&child, Some(inherited)), ["read_file"]);
}

/// Ends an [`InlineReasoningFixture`] reply that stops at the output limit. It is not sent.
const CUT: &str = "[cut]";

/// An agent on a real provider whose server sends `replies` in turn, one
/// character per event when streamed. Each reply costs $2.
struct InlineReasoningFixture {
    server: wiremock::MockServer,
    agent: AgentLoop,
    tool_runs: Arc<std::sync::atomic::AtomicUsize>,
    schema: ToolSchema,
    _home: tempfile::TempDir,
}

impl InlineReasoningFixture {
    async fn start(replies: &'static [&'static str], max_cost_usd: Option<f64>) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let server = wiremock::MockServer::start().await;
        let sent = AtomicUsize::new(0);
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(move |request: &wiremock::Request| {
                let index = sent.fetch_add(1, Ordering::Relaxed);
                let reply = replies[index.min(replies.len() - 1)];
                Self::respond(reply, request)
            })
            .mount(&server)
            .await;

        let schema = ToolSchema::new(
            "fixture_echo",
            "Echo a local note",
            JsonSchema::new("object"),
        );
        let tool_runs = Arc::new(AtomicUsize::new(0));
        let runs = tool_runs.clone();
        let mut registry = ToolRegistry::new();
        registry.register(
            "fixture_echo",
            schema.clone(),
            Arc::new(move |_| {
                runs.fetch_add(1, Ordering::Relaxed);
                Ok("echoed".to_string())
            }),
        );
        let mut config = AgentConfig {
            max_turns: 4,
            isolated: true,
            skip_memory: true,
            skip_context_files: true,
            budget_pressure_enabled: false,
            stored_system_prompt: Some("Local fixture session".into()),
            prompt_cost_per_million_usd: Some(1_000.0),
            completion_cost_per_million_usd: Some(1_000.0),
            max_cost_usd,
            ..Default::default()
        };
        let home = isolate_route_learning_home(&mut config);
        let provider = crate::provider::GenericProvider::new(
            format!("{}/v1", server.uri()),
            "test-key",
            "fixture-model",
        );
        Self {
            agent: AgentLoop::new(config, Arc::new(registry), Arc::new(provider)),
            server,
            tool_runs,
            schema,
            _home: home,
        }
    }

    fn respond(reply: &str, request: &wiremock::Request) -> wiremock::ResponseTemplate {
        let usage = serde_json::json!({
            "prompt_tokens": 1_000, "completion_tokens": 1_000, "total_tokens": 2_000
        });
        let (reply, finish_reason) = match reply.strip_suffix(CUT) {
            Some(reply) => (reply, "length"),
            None => (reply, "stop"),
        };
        let template = wiremock::ResponseTemplate::new(200);
        if request.body_json::<Value>().unwrap()["stream"] != true {
            return template.set_body_json(serde_json::json!({
                "model": "fixture-model",
                "choices": [{
                    "message": { "role": "assistant", "content": reply },
                    "finish_reason": finish_reason
                }],
                "usage": usage
            }));
        }
        let mut events: Vec<_> = reply
            .chars()
            .map(|text| serde_json::json!({ "choices": [{ "delta": { "content": text } }] }))
            .collect();
        events.push(serde_json::json!({
            "choices": [{ "delta": {}, "finish_reason": finish_reason }], "usage": usage
        }));
        let mut body: String = events
            .iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect();
        body.push_str("data: [DONE]\n\n");
        template.set_body_raw(body, "text/event-stream")
    }

    /// Runs one turn and returns its result with the text that was streamed.
    async fn turn(
        &self,
        streaming: bool,
        messages: Vec<Message>,
    ) -> (hermes_core::AgentResult, String) {
        let schemas = Some(vec![self.schema.clone()]);
        let streamed = Arc::new(Mutex::new(String::new()));
        let result = if streaming {
            let streamed = streamed.clone();
            let on_chunk = move |chunk: StreamChunk| {
                if let Some(text) = chunk.delta.and_then(|delta| delta.content) {
                    streamed.lock().unwrap().push_str(&text);
                }
            };
            self.agent
                .run_stream(messages, schemas, Some(Box::new(on_chunk)))
                .await
        } else {
            self.agent.run(messages, schemas).await
        };
        let streamed = streamed.lock().unwrap().clone();
        (result.unwrap(), streamed)
    }

    /// The `messages` array of each request the server has received.
    async fn sent_messages(&self) -> Vec<Vec<Value>> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| {
                let body: Value = request.body_json().unwrap();
                body["messages"].as_array().unwrap().clone()
            })
            .collect()
    }
}

fn run_inline_reasoning_test(test: impl std::ops::AsyncFn(bool)) {
    let _env = env_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for streaming in [false, true] {
        runtime.block_on(test(streaming));
    }
}

#[test]
fn a_tool_call_inside_inline_reasoning_never_runs() {
    const CALL: &str = concat!(
        r#"<think>try <tool_call name="fixture_echo">"#,
        r#"<argument name="text">note</argument></tool_call></think>Done"#,
    );
    const UNCLOSED: &str = concat!(
        r#"<think>try <tool_call name="fixture_echo">"#,
        r#"<argument name="text">note</argument></tool_call>"#,
    );
    run_inline_reasoning_test(async |streaming| {
        let closed = InlineReasoningFixture::start(&[CALL, "Bye"], None).await;
        let (result, streamed) = closed
            .turn(streaming, vec![Message::user("Greetings.")])
            .await;
        assert_eq!(
            closed.tool_runs.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            closed.sent_messages().await.len(),
            1,
            "streaming={streaming}"
        );
        assert_eq!(streamed, if streaming { "Done" } else { "" });
        let reply = result.messages.last().unwrap();
        assert_eq!(reply.content.as_deref(), Some("Done"));
        assert!(reply
            .reasoning_content
            .as_deref()
            .unwrap()
            .starts_with("try "));

        let mut messages = result.messages;
        messages.push(Message::user("Thanks."));
        closed.turn(streaming, messages).await;
        let sent = closed.sent_messages().await;
        assert_eq!(sent.len(), 2, "streaming={streaming}");
        let replayed = serde_json::to_string(&sent[1]).unwrap();
        assert!(
            replayed.contains("Done") && !replayed.contains("<think>"),
            "{replayed}"
        );

        let unclosed = InlineReasoningFixture::start(&[UNCLOSED, "Done"], None).await;
        let (result, _) = unclosed
            .turn(streaming, vec![Message::user("Greetings.")])
            .await;
        assert_eq!(
            unclosed
                .tool_runs
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        let reply = result.messages.last().unwrap();
        assert_eq!(
            reply.content.as_deref(),
            Some("Done"),
            "streaming={streaming}"
        );
    });
}

#[test]
fn the_rest_of_a_cut_reply_keeps_its_first_spaces_after_inline_reasoning() {
    const CASES: [(&[&str], &str); 2] = [
        (
            &[
                "<think>plan</think> The heron nested[cut]",
                "<think>go on</think> under the bridge",
            ],
            "The heron nested under the bridge",
        ),
        (
            &[
                "<think>plan</think>\n\n- Reeds\n[cut]",
                "<think>go on</think>\n\n  - Willow",
            ],
            "- Reeds\n  - Willow",
        ),
    ];
    run_inline_reasoning_test(async |streaming| {
        for (replies, whole) in CASES {
            let fixture = InlineReasoningFixture::start(replies, None).await;
            let (result, streamed) = fixture
                .turn(streaming, vec![Message::user("Greetings.")])
                .await;
            assert_eq!(
                result.messages.last().unwrap().content.as_deref(),
                Some(whole),
                "streaming={streaming}"
            );
            assert_eq!(streamed, if streaming { whole } else { "" });
            assert_eq!(fixture.sent_messages().await.len(), 2);
        }
    });
}

#[test]
fn inline_reasoning_without_an_answer_is_asked_again() {
    run_inline_reasoning_test(async |streaming| {
        let replies = &[
            "<think>first plan</think>",
            "\n<think>second plan</think>\n",
            "<think>x</think>Answer",
        ];
        let fixture = InlineReasoningFixture::start(replies, None).await;
        let (result, streamed) = fixture
            .turn(streaming, vec![Message::user("Greetings.")])
            .await;
        assert!(!streamed.contains("plan"), "{streamed:?}");
        assert_eq!(
            result.messages.last().unwrap().content.as_deref(),
            Some("Answer")
        );
        // Stored history keeps every reply; only the request leaves them out.
        let stored: Vec<_> = result
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::Assistant)
            .filter_map(|message| message.reasoning_content.as_deref())
            .collect();
        assert_eq!(stored, ["first plan", "second plan", "x"]);

        let sent = fixture.sent_messages().await;
        assert_eq!(sent.len(), 3, "streaming={streaming}");
        assert!(
            sent[2].iter().all(|message| message["role"] != "assistant"),
            "streaming={streaming}: {:?}",
            sent[2]
        );

        // Each retry differs from the first request by one reminder, which is not stored.
        let mut reminded = sent[0].clone();
        let tail = reminded
            .iter_mut()
            .rfind(|message| message["role"] == "user")
            .unwrap();
        let text = tail["content"].as_str().unwrap();
        tail["content"] = format!("{text}\n\n{COMPLETION_REMINDER}").into();
        assert_eq!(sent[1], reminded, "streaming={streaming}");
        assert_eq!(sent[2], reminded, "streaming={streaming}");
        let stored = serde_json::to_string(&result.messages).unwrap();
        assert!(!stored.contains(COMPLETION_REMINDER), "{stored}");
    });
}

#[test]
fn the_completion_reminder_ends_once_a_reply_arrives() {
    const CALL: &str =
        r#"<tool_call name="fixture_echo"><argument name="text">note</argument></tool_call>"#;
    run_inline_reasoning_test(async |streaming| {
        let replies = &["<think>plan</think>", CALL, "Answer"];
        let fixture = InlineReasoningFixture::start(replies, None).await;
        fixture
            .turn(streaming, vec![Message::user("Greetings.")])
            .await;
        let reminded: Vec<_> = fixture
            .sent_messages()
            .await
            .iter()
            .map(|sent| {
                serde_json::to_string(sent)
                    .unwrap()
                    .contains(COMPLETION_REMINDER)
            })
            .collect();
        assert_eq!(reminded, [false, true, false], "streaming={streaming}");
    });
}

#[test]
fn the_completion_reminder_goes_on_the_last_user_or_tool_message() {
    let reminder = format!("\n\n{COMPLETION_REMINDER}");
    let mut thinking = Message::assistant("");
    thinking.reasoning_content = Some("plan".into());

    let result = Message::tool_result("call-1", "42");
    let mut messages = vec![
        Message::user("Question"),
        result.clone(),
        thinking.clone(),
        Message::system("Note"),
    ];
    let mut expected = messages.clone();
    expected[1].content = Some(format!("42{reminder}"));
    AgentLoop::add_completion_reminder(&mut messages);
    assert_eq!(messages, expected);

    // Content in parts gets a part of its own, after any part that holds a cache marker.
    let prefix = crate::provider::ACP_MULTIMODAL_PREFIX;
    let mut parts = vec![
        json!({ "type": "text", "text": "Look", "cache_control": { "type": "ephemeral" } }),
        json!({ "type": "image_url", "image_url": { "url": "data:," } }),
    ];
    let content = format!("{prefix}{}", Value::Array(parts.clone()));
    let mut messages = [Message::user(content), thinking];
    AgentLoop::add_completion_reminder(&mut messages);
    parts.push(json!({ "type": "text", "text": reminder }));
    let content = messages[0].content.as_deref().unwrap();
    assert_eq!(
        crate::provider::parse_acp_multimodal_parts(content),
        Some(parts)
    );

    // Guard: a message that already has an answer is left alone.
    let mut answered = [Message::user("Question"), Message::assistant("Answer")];
    let expected = answered.clone();
    AgentLoop::add_completion_reminder(&mut answered);
    assert_eq!(answered, expected);
}

/// Guard: a reply that reaches the cost cap is not asked again.
#[test]
fn inline_reasoning_that_reaches_the_cost_cap_is_not_asked_again() {
    run_inline_reasoning_test(async |streaming| {
        let replies = &["<think>plan</think>", "Answer"];
        let fixture = InlineReasoningFixture::start(replies, Some(1.0)).await;
        fixture
            .turn(streaming, vec![Message::user("Greetings.")])
            .await;
        assert_eq!(
            fixture.sent_messages().await.len(),
            1,
            "streaming={streaming}"
        );
    });
}

struct FixedToolProvider(Mutex<Option<Message>>);

#[async_trait::async_trait]
impl LlmProvider for FixedToolProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let message = self.0.lock().unwrap().take().expect("one tool turn");
        Ok(hermes_core::LlmResponse {
            message,
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("tool_calls".into()),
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
        futures::stream::empty().boxed()
    }
}

fn abandoned_stop_registry(
    interrupt: &crate::interrupt::InterruptController,
) -> (ToolRegistry, Arc<tokio::sync::Notify>) {
    let mut registry = ToolRegistry::new();
    let (stop_fast, stop_slow) = (interrupt.clone(), interrupt.clone());
    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_slow = entered.clone();
    let obj = |n, d| ToolSchema::new(n, d, JsonSchema::new("object"));
    registry.register(
        "fixture_fast",
        obj("fixture_fast", "Fast"),
        Arc::new(move |_| {
            std::thread::sleep(std::time::Duration::from_millis(30));
            stop_fast.interrupt(None);
            Ok("fast-ok".into())
        }),
    );
    registry.register_stoppable(
        "fixture_slow",
        obj("fixture_slow", "Slow"),
        Arc::new(move |_| {
            entered_slow.notify_one();
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(async {
                    tokio::select! {
                        biased;
                        () = stop_slow.interrupted() => Ok(None),
                        () = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                            Ok(Some("late".into()))
                        }
                    }
                })
            })
        }),
    );
    (registry, entered)
}

fn build_abandoned_stop_agent(
    interrupt: crate::interrupt::InterruptController,
    _release: std::sync::mpsc::Receiver<()>,
    outcomes: Arc<Mutex<Vec<(String, bool)>>>,
    calls: Vec<ToolCall>,
    content: Option<&str>,
    blocks: Option<Vec<Value>>,
) -> (AgentLoop, Arc<tokio::sync::Notify>, tempfile::TempDir) {
    let mut msg = Message::assistant_with_tool_calls(content.map(str::to_string), calls);
    msg.anthropic_content_blocks = blocks;
    let (registry, entered) = abandoned_stop_registry(&interrupt);
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(FixedToolProvider(Mutex::new(Some(msg))));
    let cb = AgentCallbacks {
        on_tool_outcome: Some(Box::new(move |n, _, e| {
            outcomes.lock().unwrap().push((n.into(), e));
        })),
        on_tool_call_outcome: Some(Box::new(|id, n, _, e| {
            assert!(!id.is_empty() && !n.is_empty() && !e);
        })),
        ..Default::default()
    };
    let agent = AgentLoop::with_interrupt(config, Arc::new(registry), provider, interrupt)
        .with_callbacks(cb);
    (agent, entered, home)
}

fn fixture_call(id: &str, name: &str) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    }
}

fn assert_kept_single_call(messages: &[Message], expected_id: &str, expected_body: &str) {
    let assistant = messages
        .iter()
        .find(|m| m.role == MessageRole::Assistant)
        .expect("assistant message kept");
    let kept: Vec<_> = assistant
        .tool_calls
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .map(|tc| tc.id.as_str())
        .collect();
    assert_eq!(kept, [expected_id]);
    let blocks: Vec<_> = assistant
        .anthropic_content_blocks
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|b| b["type"] == "tool_use")
        .filter_map(|b| b["id"].as_str())
        .collect();
    assert_eq!(blocks, [expected_id]);
    let tools: Vec<_> = messages
        .iter()
        .filter(|m| m.role == MessageRole::Tool)
        .collect();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].tool_call_id.as_deref(), Some(expected_id));
    assert_eq!(tools[0].content.as_deref(), Some(expected_body));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_abandons_a_slow_tool_keeps_only_completed_calls_and_blocks() {
    let interrupt = crate::interrupt::InterruptController::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let calls = vec![
        fixture_call("call_slow", "fixture_slow"),
        fixture_call("call_fast", "fixture_fast"),
    ];
    let blocks = vec![
        serde_json::json!({"type": "text", "text": "Checking."}),
        serde_json::json!({"type": "tool_use", "id": "call_slow", "name": "fixture_slow", "input": {}}),
        serde_json::json!({"type": "tool_use", "id": "call_fast", "name": "fixture_fast", "input": {}}),
    ];
    let (agent, _, _home) =
        build_abandoned_stop_agent(interrupt, rx, outcomes.clone(), calls, None, Some(blocks));
    let started = std::time::Instant::now();
    let result = agent
        .run(vec![Message::user("Run tools")], None)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    let _ = tx.send(());

    assert!(result.interrupted);
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    assert_kept_single_call(&result.messages, "call_fast", "fast-ok");
    assert_eq!(
        *outcomes.lock().unwrap(),
        [("fixture_fast".to_string(), false)]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_at_concurrency_limit_abandons_slow_call_without_skip_entries() {
    let interrupt = crate::interrupt::InterruptController::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let calls = vec![
        fixture_call("call_slow", "fixture_slow"),
        fixture_call("call_fast", "fixture_fast"),
        fixture_call("call_unstarted", "fixture_fast"),
    ];
    let (agent, _, _home) =
        build_abandoned_stop_agent(interrupt, rx, outcomes, calls.clone(), None, None);
    let mut errors = Vec::new();
    let started = std::time::Instant::now();
    let results = agent
        .execute_tool_calls(
            &calls,
            1,
            2,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    let elapsed = started.elapsed();
    let _ = tx.send(());

    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    let ids: Vec<_> = results.iter().map(|r| r.tool_call_id.as_str()).collect();
    assert_eq!(ids, ["call_fast"]);
    assert!(errors.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_abandons_a_single_tool_removes_empty_assistant_message() {
    let interrupt = crate::interrupt::InterruptController::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let calls = vec![fixture_call("call_slow", "fixture_slow")];
    let (agent, entered, _home) =
        build_abandoned_stop_agent(interrupt.clone(), rx, outcomes.clone(), calls, None, None);
    let stop = interrupt.clone();
    tokio::spawn(async move {
        entered.notified().await;
        stop.interrupt(None);
    });
    let started = std::time::Instant::now();
    let result = agent
        .run(vec![Message::user("Run slow tool")], None)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    let _ = tx.send(());

    assert!(result.interrupted);
    assert!(elapsed < std::time::Duration::from_secs(1), "{elapsed:?}");
    assert!(result
        .messages
        .iter()
        .all(|m| m.role != MessageRole::Assistant));
    assert!(result.messages.iter().all(|m| m.role != MessageRole::Tool));
    assert!(outcomes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_stop_does_not_duplicate_skip_for_an_orchestrated_delegate() {
    let interrupt = crate::interrupt::InterruptController::new();
    let (_tx, rx) = std::sync::mpsc::channel();
    let calls = [
        fixture_call("first", "fixture_fast"),
        fixture_call("last", "fixture_fast"),
        fixture_call("delegate", "delegate_task"),
    ];
    let (agent, _, _home) =
        build_abandoned_stop_agent(interrupt, rx, Arc::default(), calls.to_vec(), None, None);
    let home = tempfile::tempdir().unwrap();
    let orch = crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
        &agent,
        home.path().into(),
    );
    let agent = agent.with_sub_agent_orchestrator(Arc::new(orch));
    let mut errors = Vec::new();
    let results = agent
        .execute_tool_calls(
            &calls,
            1,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    assert_eq!(results.len(), 3, "{results:?}");
    let find = |id: &str| {
        results
            .iter()
            .find(|r| r.tool_call_id == id)
            .unwrap_or_else(|| panic!("missing {id}: {results:?}"))
    };
    assert!(!find("first").is_error && find("first").content == "fast-ok");
    let skipped = "Not run: this turn was stopped first.";
    assert!(find("last").is_error && find("last").content == skipped);
    assert_ne!(find("delegate").content, skipped);
}

fn cooperative_stop_agent() -> (AgentLoop, tempfile::TempDir) {
    let interrupt = crate::interrupt::InterruptController::new();
    let stop = interrupt.clone();
    let mut registry = ToolRegistry::new();
    let schema = ToolSchema::new("coop", "Stops then returns", JsonSchema::new("object"));
    registry.register(
        "coop",
        schema,
        Arc::new(move |_| {
            tokio::task::block_in_place(|| {
                stop.interrupt(None);
                std::thread::sleep(std::time::Duration::from_millis(30));
            });
            Ok("coop".into())
        }),
    );
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::with_interrupt(
        config,
        Arc::new(registry),
        Arc::new(DummyProvider),
        interrupt,
    );
    (agent, home)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cooperative_stop_mid_wait_marks_unstarted_calls_skipped() {
    let (agent, _home) = cooperative_stop_agent();
    let calls = [
        fixture_call("first", "coop"),
        fixture_call("second", "coop"),
    ];
    let mut errors = Vec::new();
    let results = agent
        .execute_tool_calls(
            &calls,
            1,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].tool_call_id, "first");
    assert_eq!(results[0].content, "coop");
    assert_eq!(results[1].tool_call_id, "second");
    assert_eq!(results[1].content, "Not run: this turn was stopped first.");
    assert!(errors.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stop_that_abandons_all_calls_keeps_assistant_text_and_strips_blocks() {
    let interrupt = crate::interrupt::InterruptController::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let outcomes = Arc::new(Mutex::new(Vec::new()));
    let text = serde_json::json!({"type": "text", "text": "Checking now."});
    let tool = serde_json::json!({"type": "tool_use", "id": "call_slow", "name": "fixture_slow", "input": {}});
    let (agent, entered, _home) = build_abandoned_stop_agent(
        interrupt.clone(),
        rx,
        outcomes.clone(),
        vec![fixture_call("call_slow", "fixture_slow")],
        Some("Checking now."),
        Some(vec![text.clone(), tool]),
    );
    let stop = interrupt.clone();
    tokio::spawn(async move {
        entered.notified().await;
        stop.interrupt(None);
    });
    let started = std::time::Instant::now();
    let result = agent
        .run(vec![Message::user("Run slow")], None)
        .await
        .unwrap();
    let elapsed = started.elapsed();
    let _ = tx.send(());
    assert!(
        result.interrupted && elapsed < std::time::Duration::from_secs(1),
        "{elapsed:?}"
    );
    let assistant = result
        .messages
        .iter()
        .find(|m| m.role == MessageRole::Assistant)
        .unwrap();
    assert_eq!(assistant.content.as_deref(), Some("Checking now."));
    assert!(assistant.tool_calls.is_none());
    assert_eq!(
        assistant.anthropic_content_blocks.as_deref(),
        Some(&[text][..])
    );
    assert!(result.messages.iter().all(|m| m.role != MessageRole::Tool));
    assert!(outcomes.lock().unwrap().is_empty());
}

#[test]
fn register_stoppable_supports_invoke_and_handler_fallback() {
    let mut reg = ToolRegistry::new();
    let schema = ToolSchema::new("s", "Stoppable", JsonSchema::new("object"));
    reg.register_stoppable(
        "s",
        schema,
        Arc::new(|p| Ok(p["v"].as_str().map(str::to_string))),
    );
    let entry = reg.get("s").unwrap();
    let ok = serde_json::json!({"v": "ok"});
    let empty = serde_json::json!({});
    assert_eq!(entry.invoke(ok.clone()).unwrap(), Some("ok".into()));
    assert_eq!(entry.invoke(empty.clone()).unwrap(), None);
    assert_eq!((entry.handler)(ok).unwrap(), "ok");
    let err = (entry.handler)(empty).unwrap_err().to_string();
    assert!(err.contains("stopped before it finished"), "{err}");
}

fn isolated_dummy_agent(
    reg: ToolRegistry,
    interrupt: crate::interrupt::InterruptController,
) -> (AgentLoop, tempfile::TempDir) {
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let agent =
        AgentLoop::with_interrupt(config, Arc::new(reg), Arc::new(DummyProvider), interrupt);
    (agent, home)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uninterrupted_stoppable_none_returns_error() {
    let mut reg = ToolRegistry::new();
    let schema = ToolSchema::new("none", "none", JsonSchema::new("object"));
    reg.register_stoppable("none", schema, Arc::new(|_| Ok(None)));
    let (agent, _home) = isolated_dummy_agent(reg, crate::interrupt::InterruptController::new());
    let mut errors = Vec::new();
    let none = agent
        .execute_tool_calls(
            &[fixture_call("c1", "none")],
            1,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    assert!(none[0].is_error && none[0].content.contains("stopped without returning"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_agent_waits_for_blocking_tool_after_stop() {
    let interrupt = crate::interrupt::InterruptController::new();
    let stop = interrupt.clone();
    let mut reg = ToolRegistry::new();
    let schema = ToolSchema::new("block", "block", JsonSchema::new("object"));
    reg.register(
        "block",
        schema,
        Arc::new(move |_| {
            tokio::task::block_in_place(|| {
                stop.interrupt(None);
                std::thread::sleep(std::time::Duration::from_millis(550));
            });
            Ok("done-blocking".into())
        }),
    );
    let (agent, _home) = isolated_dummy_agent(reg, interrupt);
    let mut errors = Vec::new();
    let started = std::time::Instant::now();
    let block = agent
        .execute_tool_calls(
            &[fixture_call("c2", "block")],
            1,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        )
        .await;
    assert!(started.elapsed() >= std::time::Duration::from_millis(500));
    assert!(!block[0].is_error && block[0].content == "done-blocking");
}
