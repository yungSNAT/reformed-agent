// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use hermes_core::{LlmResponse, ToolSchema};

struct Fixture(Option<&'static str>);

fn needs_tool(messages: &[Message], expected: Option<&str>) -> bool {
    if let Some(prompt) = expected {
        let user = messages
            .iter()
            .find(|msg| msg.role == hermes_core::MessageRole::User);
        assert_eq!(user.and_then(|msg| msg.content.as_deref()), Some(prompt));
    }
    !messages
        .iter()
        .any(|m| m.tool_call_id.as_deref() == Some("fixture-call"))
}

#[async_trait::async_trait]
impl LlmProvider for Fixture {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        let first = needs_tool(messages, self.0);
        let message = if first {
            Message::assistant_with_tool_calls(
                None,
                vec![hermes_core::ToolCall {
                    id: "fixture-call".into(),
                    function: hermes_core::FunctionCall {
                        name: "fixture_lookup".into(),
                        arguments: "{}".into(),
                    },
                    extra_content: None,
                }],
            )
        } else {
            Message::assistant(self.0.unwrap_or("done"))
        };
        Ok(LlmResponse {
            message,
            usage: None,
            model: "fixture".into(),
            finish_reason: Some(if first { "tool_calls" } else { "stop" }.into()),
        })
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        let first = needs_tool(messages, self.0);
        Box::pin(futures::stream::iter([Ok(StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: (!first).then(|| self.0.unwrap_or("done").into()),
                tool_calls: first.then(|| {
                    vec![hermes_core::ToolCallDelta {
                        index: 0,
                        id: Some("fixture-call".into()),
                        function: Some(hermes_core::FunctionCallDelta {
                            name: Some("fixture_lookup".into()),
                            arguments: Some("{}".into()),
                        }),
                        extra_content: None,
                    }]
                }),
                extra: None,
            }),
            finish_reason: Some(if first { "tool_calls" } else { "stop" }.into()),
            usage: None,
        })]))
    }
}

#[tokio::test]
async fn both_handlers_save_the_selected_model_and_count_only_completed_steps() {
    let home = tempfile::tempdir().unwrap();
    let model = "ollama:fixture";
    let config = GatewayConfig {
        model: Some(model.into()),
        home_dir: Some(home.path().to_string_lossy().into_owned()),
        fallback_models: vec![model.into()],
        ..Default::default()
    };
    let mut completed = hermes_telemetry::snapshot().llm_requests_total;
    for stream in [false, true] {
        for fallback in [false, true] {
            let ctx = GatewayRuntimeContext {
                session_key: format!("http:fixture-{stream}-{fallback}"),
                platform: HTTP_PLATFORM.into(),
                model: fallback.then(|| "deepseek:unavailable".into()),
                ..Default::default()
            };
            let mut tools = AgentToolRegistry::new();
            tools.register(
                "fixture_lookup",
                ToolSchema::new(
                    "fixture_lookup",
                    "Return a fixture",
                    hermes_core::JsonSchema::new("object"),
                ),
                Arc::new(|_| Ok("found".into())),
            );
            let mut agent = build_agent_for_gateway_context(&config, &ctx, Arc::new(tools));
            // Echo the request so the focus check does not ask for a rewrite.
            let prompt = "respond about @file:Cargo.toml";
            agent.llm_provider = Arc::new(Fixture(Some(prompt)));
            assert_eq!(agent.config.model, model);
            assert!(finish_gateway_run(
                &config,
                &ctx,
                &agent,
                Err(AgentError::Io("fixture".into()))
            )
            .is_err());
            assert_eq!(hermes_telemetry::snapshot().llm_requests_total, completed);
            let messages = vec![Message::user(prompt)];
            let result = if stream {
                agent
                    .run_stream(messages, None, Some(Box::new(|_| {})))
                    .await
            } else {
                agent.run(messages, None).await
            };
            assert_eq!(
                finish_gateway_run(&config, &ctx, &agent, result).unwrap(),
                prompt
            );
            completed += 2;
            assert_eq!(hermes_telemetry::snapshot().llm_requests_total, completed);
            let saved = SessionPersistence::new(home.path())
                .get_session_model(&ctx.session_key)
                .unwrap();
            assert_eq!(saved.as_deref(), Some(model));
        }
    }
}

const CHAT: &str = "http:fixture";

type Requests = Arc<Mutex<Vec<Vec<Message>>>>;

/// A gateway over `home`, wired as [`HttpServerState::build`] wires it, whose
/// provider is [`Fixture`]. `requests` records the history each run was given,
/// and a turn that says "fail" fails before it is saved.
async fn fixture_gateway(
    home: &FsPath,
    reset_policy: &hermes_config::SessionResetPolicy,
    requests: &Requests,
) -> (Gateway, ChatOutboundBuffer) {
    let model = "ollama:fixture";
    let config = Arc::new(GatewayConfig {
        model: Some(model.into()),
        home_dir: Some(home.to_string_lossy().into_owned()),
        fallback_models: vec![model.into()],
        ..Default::default()
    });
    let sessions = SessionManager::new(hermes_config::SessionConfig {
        reset_policy: reset_policy.clone(),
        ..Default::default()
    });
    let gateway = Gateway::new(
        Arc::new(sessions),
        DmManager::with_ignore_behavior(),
        RuntimeGatewayConfig::default(),
    );
    let outbound = ChatOutboundBuffer::default();
    let adapter = Arc::new(HttpPlatformAdapter {
        buf: outbound.clone(),
    });
    gateway.register_adapter(HTTP_PLATFORM, adapter).await;
    let requests = requests.clone();
    gateway
        .set_message_handler_with_context(Arc::new(move |messages, ctx| {
            let config = config.clone();
            requests.lock().unwrap().push(messages.clone());
            Box::pin(async move {
                if messages.last().and_then(|m| m.content.as_deref()) == Some("fail") {
                    return Err(GatewayError::Platform("fixture failure".into()));
                }
                let mut tools = AgentToolRegistry::new();
                tools.register(
                    "fixture_lookup",
                    ToolSchema::new(
                        "fixture_lookup",
                        "Return a fixture",
                        hermes_core::JsonSchema::new("object"),
                    ),
                    Arc::new(|_| Ok("found".into())),
                );
                // Without the telemetry callback, whose process-wide count
                // another test reads.
                let mut agent = build_agent_for_gateway_context(&config, &ctx, Arc::new(tools))
                    .with_callbacks(hermes_agent::AgentCallbacks::default());
                agent.llm_provider = Arc::new(Fixture(None));
                let run = agent.run(messages, None).await.expect("fixture response");
                assert_eq!(
                    run.session_started_hooks_fired,
                    agent.config.stored_system_prompt.is_none()
                );
                finish_gateway_run(&config, &ctx, &agent, Ok(run))
            })
        }))
        .await;
    (gateway, outbound)
}

async fn say(gateway: &Gateway, text: &str) -> Result<(), GatewayError> {
    gateway
        .route_message(&IncomingMessage {
            platform: HTTP_PLATFORM.into(),
            chat_id: "fixture".into(),
            user_id: "fixture-user".into(),
            text: text.into(),
            message_id: None,
            thread_id: None,
            is_dm: false,
        })
        .await
}

async fn wait_for_reply(outbound: &ChatOutboundBuffer, wanted: &str) {
    let replied = async {
        loop {
            let replies = outbound.drain_chat("fixture");
            if replies.iter().any(|text| text.contains(wanted)) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), replied)
        .await
        .unwrap_or_else(|_| panic!("no reply with {wanted:?}"));
}

/// The stored sessions other than the chat's live one, as the agent's search lists them.
async fn other_sessions(store: &SessionPersistence) -> Vec<String> {
    use hermes_tools::SessionSearchBackend;

    let search =
        hermes_tools::SqliteSessionSearchBackend::new(store.db_path().to_str().unwrap()).unwrap();
    let recent = search.search(None, None, 5, Some(CHAT)).await.unwrap();
    let recent: Value = serde_json::from_str(&recent).unwrap();
    let sessions = recent["results"].as_array().unwrap();
    sessions
        .iter()
        .map(|session| session["session_id"].as_str().unwrap().to_string())
        .collect()
}

fn says(messages: &[Message], text: &str) -> bool {
    messages
        .iter()
        .filter_map(|message| message.content.as_deref())
        .any(|content| content.contains(text))
}

#[derive(Debug, Clone, Copy)]
enum Boundary {
    New,
    NewThenFailedTurn,
    IdlePolicy,
    IdleSweep,
    Restart,
}

#[tokio::test]
async fn resets_and_restarts_keep_the_chats_stored_history() {
    for boundary in [
        Boundary::New,
        Boundary::NewThenFailedTurn,
        Boundary::IdlePolicy,
        Boundary::IdleSweep,
        Boundary::Restart,
    ] {
        let home = tempfile::tempdir().unwrap();
        let store = SessionPersistence::new(home.path());
        let policy = match boundary {
            Boundary::IdlePolicy | Boundary::IdleSweep => {
                hermes_config::SessionResetPolicy::Idle { timeout_minutes: 0 }
            }
            _ => hermes_config::SessionResetPolicy::None,
        };
        let requests = Requests::default();
        let (mut gateway, _) = fixture_gateway(home.path(), &policy, &requests).await;
        say(&gateway, "first question").await.unwrap();
        let first = store.load_session(CHAT).unwrap();
        assert!(says(&first, "first question") && says(&first, "found"));
        std::fs::write(home.path().join("SOUL.md"), "Fresh after reset").unwrap();

        match boundary {
            Boundary::New => say(&gateway, "/new").await.unwrap(),
            Boundary::NewThenFailedTurn => {
                say(&gateway, "/new").await.unwrap();
                let _ = say(&gateway, "fail").await;
                assert_eq!(requests.lock().unwrap().len(), 2, "the failing turn ran");
            }
            Boundary::IdlePolicy => {}
            Boundary::IdleSweep => {
                assert_eq!(gateway.expire_idle_sessions_once("idle_expiry").await, 1);
            }
            Boundary::Restart => {
                gateway = fixture_gateway(home.path(), &policy, &requests).await.0;
            }
        }
        say(&gateway, "second question").await.unwrap();

        let live = store.load_session(CHAT).unwrap();
        assert!(says(&live, "second question"), "{boundary:?}: {live:?}");
        assert!(
            store
                .get_system_prompt(CHAT)
                .unwrap()
                .unwrap()
                .contains("Fresh after reset"),
            "{boundary:?}"
        );
        assert!(!says(&live, "first question"), "{boundary:?}: {live:?}");
        let request = requests.lock().unwrap().pop().unwrap();
        assert!(
            !says(&request, "first question"),
            "the chat starts afresh after {boundary:?}"
        );
        let kept = other_sessions(&store).await;
        assert_eq!(kept.len(), 1, "{boundary:?}: {kept:?}");
        assert_eq!(store.load_session(&kept[0]).unwrap(), first, "{boundary:?}");
    }
}

async fn prompts_across_turns(command: Option<&str>) -> (String, String) {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let policy = hermes_config::SessionResetPolicy::None;
    let (gateway, _) = fixture_gateway(home.path(), &policy, &Requests::default()).await;
    let soul = home.path().join("SOUL.md");
    tokio::fs::write(&soul, "Original fixture instructions")
        .await
        .unwrap();
    say(&gateway, "first question").await.unwrap();
    let first = store.get_system_prompt(CHAT).unwrap().unwrap();
    assert!(first.contains("Original fixture instructions"));

    tokio::fs::write(&soul, "Updated fixture instructions")
        .await
        .unwrap();
    if let Some(command) = command {
        say(&gateway, command).await.unwrap();
    }
    say(&gateway, "second question").await.unwrap();
    let second = store.get_system_prompt(CHAT).unwrap().unwrap();
    (first, second)
}

#[tokio::test]
async fn a_new_conversation_on_the_same_key_builds_a_fresh_prompt() {
    let (_, next) = prompts_across_turns(Some("/new")).await;
    assert!(next.contains("Updated fixture instructions"));
    assert!(!next.contains("Original fixture instructions"));
}

#[tokio::test]
async fn changing_the_model_rebuilds_the_prompt() {
    let (_, next) = prompts_across_turns(Some("/model ollama:second --session")).await;
    assert!(next.contains("Updated fixture instructions"));
    assert!(next.lines().any(|line| line == "Model: ollama:second"));
}

#[tokio::test]
async fn changing_the_personality_rebuilds_the_prompt() {
    let (_, next) = prompts_across_turns(Some("/personality coder")).await;
    assert!(next.contains("Updated fixture instructions"));
    assert!(next.contains("Active Personality (coder)"));
}

#[tokio::test]
async fn unchanged_conversation_reuses_the_exact_prompt() {
    let (first, next) = prompts_across_turns(None).await;
    assert_eq!(first, next);
}

#[tokio::test]
async fn ordinary_turns_share_one_stored_session() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let policy = hermes_config::SessionResetPolicy::None;
    let (gateway, _) = fixture_gateway(home.path(), &policy, &Requests::default()).await;
    say(&gateway, "first question").await.unwrap();
    say(&gateway, "second question").await.unwrap();
    assert!(other_sessions(&store).await.is_empty());
    let both = store.load_session(CHAT).unwrap();
    assert!(says(&both, "first question") && says(&both, "second question"));

    say(&gateway, "/new").await.unwrap();
    say(&gateway, "third question").await.unwrap();
    say(&gateway, "fourth question").await.unwrap();
    let kept = other_sessions(&store).await;
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(store.load_session(&kept[0]).unwrap(), both);
}

#[tokio::test]
async fn side_runs_leave_the_chats_stored_history_alone() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let policy = hermes_config::SessionResetPolicy::None;
    let requests = Requests::default();
    let (gateway, outbound) = fixture_gateway(home.path(), &policy, &requests).await;
    say(&gateway, "first question").await.unwrap();
    let first = store.load_session(CHAT).unwrap();

    say(&gateway, "/btw which question").await.unwrap();
    wait_for_reply(&outbound, "/btw result").await;
    assert_eq!(store.load_session(CHAT).unwrap(), first);
    assert!(other_sessions(&store).await.is_empty(), "/btw is not saved");

    say(&gateway, "/background collect the notes")
        .await
        .unwrap();
    wait_for_reply(&outbound, " completed").await;
    assert_eq!(store.load_session(CHAT).unwrap(), first);
    let background = other_sessions(&store).await;
    assert_eq!(background.len(), 1, "{background:?}");
    assert!(background[0].starts_with("bg_"), "{background:?}");
    let run = store.load_session(&background[0]).unwrap();
    assert!(says(&run, "collect the notes"), "{run:?}");

    let (gateway, _) = fixture_gateway(home.path(), &policy, &requests).await;
    say(&gateway, "second question").await.unwrap();
    let kept = other_sessions(&store).await;
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(kept
        .iter()
        .any(|id| store.load_session(id).unwrap() == first));
}

/// Asks for a tool for $0.20, then refuses the next request.
struct ToolThenRefused;

#[async_trait::async_trait]
impl LlmProvider for ToolThenRefused {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        if !needs_tool(messages, None) {
            return Err(AgentError::AuthFailed("fixture refusal".into()));
        }
        let mut reply = Fixture(None)
            .chat_completion(messages, tools, None, None, None, None)
            .await?;
        reply.model = "gpt-4.1".into();
        reply.usage = Some(hermes_core::UsageStats {
            prompt_tokens: 100_000,
            total_tokens: 100_000,
            ..Default::default()
        });
        Ok(reply)
    }

    fn chat_completion_stream(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        unreachable!("this test does not stream")
    }
}

#[tokio::test]
async fn a_failed_turn_counts_towards_the_sessions_spend() {
    let home = tempfile::tempdir().unwrap();
    let config = GatewayConfig {
        model: Some("openai:gpt-4.1".into()),
        home_dir: Some(home.path().to_string_lossy().into_owned()),
        ..Default::default()
    };
    let ctx = GatewayRuntimeContext {
        session_key: "http:failed-turn".into(),
        session_generation: Some(Default::default()),
        platform: HTTP_PLATFORM.into(),
        ..Default::default()
    };
    // Without the telemetry callback, whose process-wide count another test reads.
    let mut agent =
        build_agent_for_gateway_context(&config, &ctx, Arc::new(AgentToolRegistry::new()))
            .with_callbacks(hermes_agent::AgentCallbacks::default());
    agent.llm_provider = Arc::new(ToolThenRefused);
    let result = agent.run(vec![Message::user("look it up")], None).await;
    assert!(finish_gateway_run(&config, &ctx, &agent, result).is_err());
    let spent = ctx.session_spent_usd();
    assert!((spent - 0.2).abs() < 1e-9, "{spent}");
}
