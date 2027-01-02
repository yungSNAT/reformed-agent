// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn make_tool_delta_chunk(
    index: u32,
    id: Option<&str>,
    name: Option<&str>,
    args: Option<&str>,
) -> hermes_core::StreamChunk {
    hermes_core::StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: Some(vec![hermes_core::ToolCallDelta {
                index,
                id: id.map(str::to_owned),
                function: Some(hermes_core::FunctionCallDelta {
                    name: name.map(str::to_owned),
                    arguments: args.map(str::to_owned),
                }),
                extra_content: None,
            }]),
            extra: None,
        }),
        finish_reason: None,
        usage: None,
    }
}

fn isolated_order_agent_with_interrupt(
    registry: ToolRegistry,
    provider: Arc<dyn LlmProvider>,
    interrupt: crate::interrupt::InterruptController,
) -> (tempfile::TempDir, AgentLoop) {
    let mut config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..Default::default()
    };
    let home = isolate_route_learning_home(&mut config);
    (
        home,
        AgentLoop::with_interrupt(config, Arc::new(registry), provider, interrupt),
    )
}

struct InterruptingDelegateProvider(crate::interrupt::InterruptController);

#[async_trait::async_trait]
impl LlmProvider for InterruptingDelegateProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let is_cancel = messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .any(|text| text.contains("second"));
        if is_cancel {
            self.0.interrupt(None);
            std::future::pending::<()>().await;
        }
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("delegated"),
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
        unreachable!("delegate fixture only uses chat_completion")
    }
}

struct SparseStreamProvider;

#[async_trait::async_trait]
impl LlmProvider for SparseStreamProvider {
    async fn chat_completion(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        unreachable!("stream fixture only uses chat_completion_stream")
    }

    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<hermes_core::StreamChunk, AgentError>> {
        use futures::StreamExt as _;
        let chunks = vec![
            make_tool_delta_chunk(0, Some("call_1"), Some("   "), None),
            make_tool_delta_chunk(1, Some(" call_1 "), Some("fast"), Some(r#"{"n":1}"#)),
            make_tool_delta_chunk(2, Some("call_1"), Some("fast"), Some(r#"{"n":1}"#)),
            make_tool_delta_chunk(3, Some("call_1"), Some("fast"), Some(r#"{"n":2}"#)),
            make_tool_delta_chunk(4, Some("   "), Some("fast"), Some("{}")),
            hermes_core::StreamChunk {
                delta: None,
                finish_reason: Some("tool_calls".into()),
                usage: None,
            },
        ];
        futures::stream::iter(chunks.into_iter().map(Ok)).boxed()
    }
}

#[test]
fn delegate_errors_and_same_id_local_call_preserve_slot_order() {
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
    let failed = [
        fixture_tool_call("dup", "fast", "{}"),
        fixture_tool_call("dup", "delegate_task", "{"),
        fixture_tool_call("empty", "delegate_task", "{}"),
    ];
    let mut errors = Vec::new();
    let results = runtime.block_on(agent.execute_tool_calls(
        &failed,
        0,
        3,
        &[],
        false,
        None,
        None,
        usize::MAX,
        &mut errors,
    ));
    assert_eq!((results.len(), errors.len()), (3, 2));
    assert_eq!(results[0].content, "fast");
    assert!(results[1].content.contains("Invalid JSON"));
    assert!(results[2].content.contains("non-empty"));
    assert_eq!(
        (&errors[0].error, &errors[1].error),
        (&results[1].content, &results[2].content)
    );
}

#[test]
fn pre_dispatch_stop_preserves_delegate_slot_order() {
    let _env = env_test_lock();
    let (home, agent) = isolated_order_agent(concurrent_order_tools(), Arc::new(DummyProvider));
    let orch = crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
        &agent,
        home.path().into(),
    );
    let agent = agent.with_sub_agent_orchestrator(Arc::new(orch));
    agent.interrupt.interrupt(None);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let calls = [
        fixture_tool_call("bad", "delegate_task", "{"),
        fixture_tool_call("local", "fast", "{}"),
        fixture_tool_call("empty", "delegate_task", "{}"),
    ];
    let mut errors = Vec::new();
    let stopped = runtime.block_on(agent.execute_tool_calls(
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
    assert!(errors.is_empty() && stopped.len() == calls.len());
    for (result, call) in stopped.iter().zip(&calls) {
        assert_eq!(result.tool_call_id, call.id);
        assert!(result.is_error && result.content == SKIPPED_BY_STOP_MSG);
    }
}

#[test]
fn mid_turn_stop_after_delegate_preserves_delegate_and_skips_rest() {
    let _env = env_test_lock();
    let interrupt = crate::interrupt::InterruptController::new();
    let (home, agent) = isolated_order_agent_with_interrupt(
        concurrent_order_tools(),
        Arc::new(InterruptingDelegateProvider(interrupt.clone())),
        interrupt,
    );
    let orch = crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
        &agent,
        home.path().into(),
    );
    let agent = agent.with_sub_agent_orchestrator(Arc::new(orch));
    let calls = [
        fixture_tool_call("local-0", "fast", "{}"),
        fixture_tool_call("del-1", "delegate_task", r#"{"task":"first"}"#),
        fixture_tool_call("del-2", "delegate_task", r#"{"task":"second"}"#),
        fixture_tool_call("del-3", "delegate_task", r#"{"task":"third"}"#),
    ];
    let mut errors = Vec::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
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
    assert_eq!(ids, ["local-0", "del-1", "del-2", "del-3"]);
    assert_eq!(results[0].content, SKIPPED_BY_STOP_MSG);
    let first: Value = serde_json::from_str(&results[1].content).expect("delegate 1 json");
    assert_eq!(
        (&first["status"], &first["result"]),
        (&json!("completed"), &json!("delegated"))
    );
    let second: Value = serde_json::from_str(&results[2].content).expect("delegate 2 json");
    assert_eq!(second["status"], "cancelled");
    assert_eq!(results[3].content, SKIPPED_BY_STOP_MSG);
}

fn flip_interrupt_tools(
    toggle: crate::interrupt::InterruptController,
    observed_rx: Mutex<std::sync::mpsc::Receiver<()>>,
) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    let schema = |name| ToolSchema::new(name, name, JsonSchema::new("object"));
    registry.register(
        "flip",
        schema("flip"),
        Arc::new(move |_| {
            tokio::task::block_in_place(|| {
                toggle.interrupt(None);
                observed_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .expect("interrupt observed");
            });
            Ok("flipped".into())
        }),
    );
    registry.register("after", schema("after"), Arc::new(|_| Ok("after".into())));
    registry
}

#[test]
fn clear_interrupt_mid_batch_keeps_skipped_local_slot_reason() {
    let _env = env_test_lock();
    let interrupt = crate::interrupt::InterruptController::new();
    let (observed_tx, observed_rx) = std::sync::mpsc::channel();
    let observed_tx = Mutex::new(Some(observed_tx));
    let registry = flip_interrupt_tools(interrupt.clone(), Mutex::new(observed_rx));
    let (_home, agent) =
        isolated_order_agent_with_interrupt(registry, Arc::new(DummyProvider), interrupt);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let calls = [
        fixture_tool_call("c0", "flip", "{}"),
        fixture_tool_call("c1", "after", "{}"),
    ];
    let mut errors = Vec::new();
    let observed = move |ctrl: &crate::interrupt::InterruptController| {
        ctrl.clear_interrupt();
        if let Some(tx) = observed_tx.lock().unwrap().take() {
            let _ = tx.send(());
        }
    };
    let results = runtime.block_on(crate::interrupt::AFTER_INTERRUPT_OBSERVED.scope(
        Box::new(observed),
        agent.execute_tool_calls(
            &calls,
            0,
            1,
            &[],
            false,
            None,
            None,
            usize::MAX,
            &mut errors,
        ),
    ));
    let ids: Vec<_> = results.iter().map(|r| r.tool_call_id.as_str()).collect();
    assert_eq!(ids, ["c0", "c1"]);
    assert_eq!(
        (results[0].content.as_str(), results[1].content.as_str()),
        ("flipped", SKIPPED_BY_STOP_MSG)
    );
}

#[test]
fn collect_stream_response_drops_blank_names_and_settles_ids() {
    let _env = env_test_lock();
    let (_home, agent) =
        isolated_order_agent(concurrent_order_tools(), Arc::new(SparseStreamProvider));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let mut ctx = crate::context::ContextManager::new(100_000);
    ctx.add_message(Message::user("go"));
    let on_chunk = |_: hermes_core::StreamChunk| {};
    let outcome = runtime
        .block_on(agent.collect_stream_llm_response(&ctx, &[], None, "dummy", None, &on_chunk))
        .expect("streamed response");
    let StreamCollectOutcome::Complete(response) = outcome else {
        panic!("expected complete stream outcome");
    };
    let calls = response.message.tool_calls.expect("settled tool calls");
    let ids: Vec<&str> = calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids.len(), 3);
    assert_eq!((ids[0], ids[1]), ("call_1", "call_1_d2"));
    assert!(ids[2].starts_with("call_") && ids[2].len() == 21);
}

#[test]
fn sync_stored_tool_calls_preserves_interleaved_anthropic_blocks_and_settled_ids() {
    let mut ctx = crate::context::ContextManager::new(100_000);
    let mut msg = Message::assistant_with_tool_calls(
        None,
        vec![
            fixture_tool_call(" toolu_1 ", "fast", r#"{"n":1}"#),
            fixture_tool_call("toolu_1", "fast", r#"{"n":1}"#),
            fixture_tool_call("toolu_1", "fast", r#"{"n":2}"#),
            fixture_tool_call("toolu_3", "fast", "{"),
        ],
    );
    msg.anthropic_content_blocks = Some(vec![
        json!({"type": "thinking", "thinking": "keep", "signature": "sig"}),
        json!({"type": "tool_use", "id": " toolu_1 ", "name": "fast", "input": {"n": 1}}),
        json!({"type": "redacted_thinking", "data": "cipher"}),
        json!({"type": "tool_use", "id": "toolu_1", "name": "fast", "input": {"n": 1}}),
        json!({"type": "tool_use", "id": "blank", "name": "   ", "input": {}}),
        json!({"type": "tool_use", "id": "toolu_1", "name": "fast", "input": {"n": 2}}),
        json!({"type": "tool_use", "id": "toolu_3", "name": "fast"}),
    ]);
    ctx.add_message(msg);
    let settled = AgentLoop::deduplicate_tool_calls(
        ctx.get_messages()[0].tool_calls.as_deref().unwrap_or(&[]),
    );
    AgentLoop::sync_stored_tool_calls(&mut ctx, 0, &settled);
    let blocks = ctx.get_messages()[0]
        .anthropic_content_blocks
        .as_ref()
        .expect("blocks preserved");
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["signature"], "sig");
    assert_eq!(
        (blocks[1]["id"].as_str(), blocks[1]["input"]["n"].as_i64()),
        (Some("toolu_1"), Some(1))
    );
    assert_eq!(blocks[2]["type"], "redacted_thinking");
    assert_eq!(
        (blocks[3]["id"].as_str(), blocks[3]["input"]["n"].as_i64()),
        (Some("toolu_1_d2"), Some(2))
    );
    assert_eq!(
        (blocks[4]["id"].as_str(), &blocks[4]["input"]),
        (Some("toolu_3"), &json!({}))
    );
}
