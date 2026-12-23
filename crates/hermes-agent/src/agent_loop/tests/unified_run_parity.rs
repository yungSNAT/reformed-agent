//! Golden dual-mode behavioral regression tests verifying that `AgentLoop::run`
//! and `AgentLoop::run_stream(Some(...))` produce identical outcomes through the
//! unified `run_core` driver across normal completion, tool calls, semantic retry,
//! graceful interruption, malformed tool calls, and `run_stream(None)`.

use super::*;
use futures::stream::{self, BoxStream, StreamExt};
use hermes_core::JsonSchema;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

struct ScriptedDualProvider {
    responses: Mutex<VecDeque<LlmResponse>>,
    stream_calls: std::sync::atomic::AtomicUsize,
    chat_calls: std::sync::atomic::AtomicUsize,
}

impl ScriptedDualProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            stream_calls: std::sync::atomic::AtomicUsize::new(0),
            chat_calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn next_response(&self) -> LlmResponse {
        self.responses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .expect("scripted response available")
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptedDualProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.chat_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.next_response())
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
        self.stream_calls.fetch_add(1, Ordering::Relaxed);
        let resp = self.next_response();
        let mut chunks = Vec::new();
        let has_content = resp.message.content.as_ref().is_some_and(|c| !c.is_empty());
        let has_tools = resp
            .message
            .tool_calls
            .as_ref()
            .is_some_and(|t| !t.is_empty());
        let has_reasoning = resp.message.reasoning_content.is_some();
        if has_content || has_tools || has_reasoning {
            let tool_deltas = resp.message.tool_calls.as_ref().map(|calls| {
                calls
                    .iter()
                    .enumerate()
                    .map(|(idx, tc)| hermes_core::ToolCallDelta {
                        index: idx as u32,
                        id: Some(tc.id.clone()),
                        function: Some(hermes_core::FunctionCallDelta {
                            name: Some(tc.function.name.clone()),
                            arguments: Some(tc.function.arguments.clone()),
                        }),
                    })
                    .collect()
            });
            let extra = resp
                .message
                .reasoning_content
                .as_deref()
                .map(|text| serde_json::json!({ "thinking": text }));
            chunks.push(Ok(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: resp.message.content.clone(),
                    tool_calls: tool_deltas,
                    extra,
                }),
                finish_reason: None,
                usage: None,
            }));
        }
        chunks.push(Ok(StreamChunk {
            delta: None,
            finish_reason: resp.finish_reason.clone(),
            usage: resp.usage.clone(),
        }));
        stream::iter(chunks).boxed()
    }
}

fn text_response(content: &str, prompt_tokens: u64, completion_tokens: u64) -> LlmResponse {
    LlmResponse {
        message: Message::assistant(content),
        usage: Some(UsageStats {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            ..UsageStats::default()
        }),
        model: "gpt-5.5".into(),
        finish_reason: Some("stop".into()),
    }
}

fn tool_call_response(id: &str, name: &str, args: &str) -> LlmResponse {
    let mut msg = Message::assistant("");
    msg.content = None;
    msg.tool_calls = Some(vec![ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: args.into(),
        },
        extra_content: None,
    }]);
    LlmResponse {
        message: msg,
        usage: Some(UsageStats {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            ..UsageStats::default()
        }),
        model: "gpt-5.5".into(),
        finish_reason: Some("tool_calls".into()),
    }
}

fn make_agent(
    provider: Arc<dyn LlmProvider>,
    with_echo_tool: bool,
) -> (AgentLoop, tempfile::TempDir) {
    let mut registry = ToolRegistry::new();
    if with_echo_tool {
        registry.register(
            "echo_tool",
            ToolSchema::new("echo_tool", "Echo input", JsonSchema::new("object")),
            Arc::new(|args| Ok(format!("echo:{}", args))),
        );
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = AgentConfig {
        hermes_home: Some(tmp.path().to_string_lossy().to_string()),
        isolated: true,
        max_turns: 8,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(config, Arc::new(registry), provider);
    (agent, tmp)
}

#[tokio::test]
async fn plain_final_answer_is_accepted_once() {
    if super::tests::run_isolated_agent_test(
        "agent_loop::unified_run_parity_tests::plain_final_answer_is_accepted_once",
    ) {
        return;
    }
    for (name, path, prompt, answer, check_claim) in [
        (
            "read_file",
            "/tmp/note.txt",
            "Read the file /tmp/note.txt and add 2 to the number in it. Answer in one short sentence.",
            "The answer is 4.",
            false,
        ),
        (
            "patch",
            "src/lib.rs",
            "Fix the off-by-one error in src/lib.rs.",
            "Fixed the off-by-one error in the loop bound.",
            false,
        ),
        (
            "patch",
            "src/lib.rs",
            "Fix the off-by-one error in src/lib.rs.",
            "Fixed the loop bound. I have no further evidence.",
            true,
        ),
    ] {
        for (isolated, streaming) in [(false, false), (false, true), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("fixture");
            let target = file.clone();
            let initial = if name == "patch" { "0..=n" } else { "The number is 2." };
            std::fs::write(&file, initial).unwrap();
            let mut registry = ToolRegistry::new();
            let schema = ToolSchema::new(name, "Fixture", JsonSchema::new("object"));
            registry.register(
                name,
                schema.clone(),
                Arc::new(move |args| {
                    assert_eq!(args["path"], path);
                    if name == "patch" {
                        std::fs::write(&target, "0..n").unwrap();
                        return Ok(serde_json::json!({"status": "ok", "replacements": 1}).to_string());
                    }
                    let text = std::fs::read_to_string(&target).unwrap();
                    Ok(serde_json::json!({"result": text}).to_string())
                }),
            );
            let args = serde_json::json!({"path": path}).to_string();
            let mut script = vec![tool_call_response("fixture", name, &args)];
            let verify = check_claim && !isolated;
            if verify {
                script.push(text_response("Fixed the loop bound. All tests passed.", 20, 10));
            }
            script.extend((0..5).map(|_| text_response(answer, 20, 10)));
            let provider = Arc::new(ScriptedDualProvider::new(script));
            let agent = AgentLoop::new(
                AgentConfig {
                    isolated,
                    hermes_home: Some(dir.path().to_string_lossy().into_owned()),
                    max_turns: 6,
                    ..AgentConfig::default()
                },
                Arc::new(registry),
                provider.clone(),
            );
            let messages = vec![Message::user(prompt)];
            let tools = Some(vec![schema]);
            let result = if streaming {
                agent.run_stream(messages, tools, Some(Box::new(|_| {}))).await
            } else {
                agent.run(messages, tools).await
            }
            .unwrap();
            assert!(result.finished_naturally);
            let turns = if verify { 3 } else { 2 };
            assert_eq!(result.total_turns, turns, "{name}, isolated={isolated}, streaming={streaming}");
            assert_eq!(result.messages.last().unwrap().content.as_deref(), Some(answer));
            assert_eq!(provider.responses.lock().unwrap().len(), 4);
            if name == "patch" {
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "0..n");
            }
        }
    }
}

#[tokio::test]
async fn unified_driver_matches_blocking_and_streaming_on_tool_and_final_answer() {
    let script = || {
        vec![
            tool_call_response("call-1", "echo_tool", r#"{"x":1}"#),
            text_response("Final answer", 20, 10),
        ]
    };

    let (blocking_agent, _t1) = make_agent(Arc::new(ScriptedDualProvider::new(script())), true);
    let blocking = blocking_agent
        .run(vec![Message::user("hi")], None)
        .await
        .expect("blocking run");

    let chunks = Arc::new(Mutex::new(Vec::<String>::new()));
    let breaks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let chunks_c = chunks.clone();
    let breaks_c = breaks.clone();
    let (stream_agent, _t2) = make_agent(Arc::new(ScriptedDualProvider::new(script())), true);
    let streaming = stream_agent
        .run_stream(
            vec![Message::user("hi")],
            None,
            Some(Box::new(move |chunk: StreamChunk| {
                if let Some(d) = chunk.delta {
                    if let Some(c) = d.content {
                        chunks_c.lock().unwrap_or_else(|e| e.into_inner()).push(c);
                    }
                    if d.extra
                        .as_ref()
                        .and_then(|v| v.get("control"))
                        .and_then(|v| v.as_str())
                        == Some("stream_break")
                    {
                        breaks_c.fetch_add(1, Ordering::Relaxed);
                    }
                }
            })),
        )
        .await
        .expect("streaming run");

    assert_eq!(blocking.finished_naturally, streaming.finished_naturally);
    assert!(streaming.finished_naturally);
    assert_eq!(blocking.total_turns, streaming.total_turns);
    assert_eq!(blocking.total_turns, 2);
    assert_eq!(
        blocking.messages.last().and_then(|m| m.content.as_deref()),
        Some("Final answer")
    );
    assert_eq!(
        streaming.messages.last().and_then(|m| m.content.as_deref()),
        Some("Final answer")
    );
    assert_eq!(breaks.load(Ordering::Relaxed), 1);
    let streamed_text: String = chunks.lock().unwrap_or_else(|e| e.into_inner()).concat();
    assert!(
        streamed_text.contains("Final answer"),
        "got: {streamed_text:?}"
    );
}

#[tokio::test]
async fn hidden_only_final_answer_uses_the_reasoning_retry_limit() {
    for reasoning_only in [false, true] {
        for streaming in [false, true] {
            for limit in [0, 1] {
                let first = if reasoning_only {
                    let mut reply = text_response("", 7, 2);
                    reply.message.reasoning_content = Some("Done.".into());
                    reply
                } else {
                    text_response("<thinking>Done.</thinking>", 7, 2)
                };
                let provider = Arc::new(ScriptedDualProvider::new(vec![
                    first,
                    text_response("The answer is 4.", 11, 5),
                ]));
                let (mut agent, _dir) = make_agent(provider.clone(), false);
                agent.config.thinking_prefill_max_retries = limit;
                let input = vec![Message::user("Read src/a.rs.")];
                let output = Arc::new(Mutex::new(String::new()));
                let captured = output.clone();
                let result = if streaming {
                    agent
                        .run_stream(
                            input,
                            None,
                            Some(Box::new(move |chunk: StreamChunk| {
                                if let Some(text) = chunk.delta.and_then(|d| d.content) {
                                    captured.lock().unwrap().push_str(&text);
                                }
                            })),
                        )
                        .await
                } else {
                    agent.run(input, None).await
                };
                if limit == 0 {
                    assert!(matches!(result, Err(AgentError::LlmApi(_))));
                    assert_eq!(provider.responses.lock().unwrap().len(), 1);
                } else {
                    let result = result.unwrap();
                    assert_eq!(
                        result.messages.last().unwrap().content.as_deref(),
                        Some("The answer is 4.")
                    );
                    assert_eq!(result.usage.unwrap().total_tokens, 25);
                    if streaming {
                        if reasoning_only {
                            assert_eq!(provider.chat_calls.load(Ordering::Relaxed), 1);
                        } else {
                            assert_eq!(
                                output.lock().unwrap().matches("The answer is 4.").count(),
                                1
                            );
                        }
                    }
                    assert!(provider.responses.lock().unwrap().is_empty());
                }
            }
        }
    }

    // With prior tool text present, reasoning_content-only falls back without retrying.
    let mut tool_reply = text_response("Prior echo_tool summary.", 4, 2);
    tool_reply.message.tool_calls = Some(vec![ToolCall {
        id: "call_r".into(),
        function: hermes_core::FunctionCall {
            name: "echo_tool".into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    }]);
    let mut reasoning_only = text_response("", 3, 2);
    reasoning_only.message.reasoning_content = Some("Internal.".into());
    let provider = Arc::new(ScriptedDualProvider::new(vec![tool_reply, reasoning_only]));
    let (mut agent, _dir) = make_agent(provider.clone(), true);
    agent.config.thinking_prefill_max_retries = 2;
    let res = agent
        .run(vec![Message::user("Use echo_tool.")], None)
        .await
        .unwrap();
    assert!(provider.responses.lock().unwrap().is_empty());
    assert_eq!(res.total_turns, 2);
    assert_eq!(
        res.messages.last().unwrap().content.as_deref(),
        Some("Prior echo_tool summary.")
    );
}

#[tokio::test]
async fn unified_driver_matches_on_semantic_empty_retry_and_run_stream_none_delegates() {
    let empty = LlmResponse {
        message: Message::assistant(""),
        usage: Some(UsageStats {
            prompt_tokens: 5,
            completion_tokens: 0,
            total_tokens: 5,
            ..UsageStats::default()
        }),
        model: "gpt-5.5".into(),
        finish_reason: Some("length".into()),
    };
    let script = || vec![empty.clone(), text_response("Recovered", 10, 5)];

    let p_none = Arc::new(ScriptedDualProvider::new(script()));
    let (agent_none, _t1) = make_agent(p_none.clone(), false);
    let res_none = agent_none
        .run_stream(vec![Message::user("retry please")], None, None)
        .await
        .expect("run_stream(None)");
    assert_eq!(p_none.stream_calls.load(Ordering::Relaxed), 0);
    assert_eq!(p_none.chat_calls.load(Ordering::Relaxed), 2);

    let p_stream = Arc::new(ScriptedDualProvider::new(script()));
    let (agent_stream, _t2) = make_agent(p_stream.clone(), false);
    let res_stream = agent_stream
        .run_stream(
            vec![Message::user("retry please")],
            None,
            Some(Box::new(|_| {})),
        )
        .await
        .expect("run_stream(Some)");
    assert_eq!(p_stream.stream_calls.load(Ordering::Relaxed), 1);
    assert_eq!(p_stream.chat_calls.load(Ordering::Relaxed), 1);

    assert_eq!(
        res_none.messages.last().and_then(|m| m.content.as_deref()),
        Some("Recovered")
    );
    assert_eq!(
        res_stream
            .messages
            .last()
            .and_then(|m| m.content.as_deref()),
        Some("Recovered")
    );
    assert_eq!(
        res_none.usage.as_ref().map(|u| u.total_tokens),
        res_stream.usage.as_ref().map(|u| u.total_tokens)
    );
}

#[tokio::test]
async fn unified_driver_matches_on_graceful_interrupt_and_invalid_tool_name() {
    let (a1, _t1) = make_agent(
        Arc::new(ScriptedDualProvider::new(vec![text_response(
            "unused", 1, 1,
        )])),
        false,
    );
    a1.interrupt.interrupt(None);
    let r1 = a1
        .run(vec![Message::user("stop")], None)
        .await
        .expect("run");

    let (a2, _t2) = make_agent(
        Arc::new(ScriptedDualProvider::new(vec![text_response(
            "unused", 1, 1,
        )])),
        false,
    );
    a2.interrupt.interrupt(None);
    let r2 = a2
        .run_stream(vec![Message::user("stop")], None, Some(Box::new(|_| {})))
        .await
        .expect("run_stream");
    assert!(r1.interrupted && r2.interrupted);
    assert_eq!(r1.total_turns, r2.total_turns);

    // Malformed / unknown tool name retry parity
    let invalid_script = || {
        vec![
            tool_call_response("bad-1", "nonexistent_tool", "{}"),
            text_response("Handled invalid tool", 10, 5),
        ]
    };
    let (b1, _t3) = make_agent(Arc::new(ScriptedDualProvider::new(invalid_script())), true);
    let rb1 = b1
        .run(vec![Message::user("call tool")], None)
        .await
        .expect("run");
    let (b2, _t4) = make_agent(Arc::new(ScriptedDualProvider::new(invalid_script())), true);
    let rb2 = b2
        .run_stream(
            vec![Message::user("call tool")],
            None,
            Some(Box::new(|_| {})),
        )
        .await
        .expect("run_stream");
    assert_eq!(rb1.finished_naturally, rb2.finished_naturally);
    assert_eq!(rb1.total_turns, rb2.total_turns);
    assert_eq!(
        rb1.messages.last().and_then(|m| m.content.as_deref()),
        rb2.messages.last().and_then(|m| m.content.as_deref())
    );
}

#[tokio::test]
async fn streaming_unmutes_on_max_turns_exit_after_housekeeping_mute() {
    let mut registry = ToolRegistry::new();
    registry.register(
        "todo",
        ToolSchema::new("todo", "Housekeeping todo", JsonSchema::new("object")),
        Arc::new(|_| Ok("saved".into())),
    );
    let mut msg = Message::assistant("Visible reply before housekeeping");
    msg.tool_calls = Some(vec![ToolCall {
        id: "hk-1".into(),
        function: hermes_core::FunctionCall {
            name: "todo".into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    }]);
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        LlmResponse {
            message: msg,
            usage: Some(UsageStats::default()),
            model: "gpt-5.5".into(),
            finish_reason: Some("tool_calls".into()),
        },
        text_response("Summary after max turns", 5, 5),
    ]));
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = AgentConfig {
        hermes_home: Some(tmp.path().to_string_lossy().to_string()),
        isolated: true,
        max_turns: 1,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(config, Arc::new(registry), provider);
    let mute_events = Arc::new(Mutex::new(Vec::<bool>::new()));
    let mute_events_c = mute_events.clone();
    let res = agent
        .run_stream(
            vec![Message::user("do housekeeping")],
            None,
            Some(Box::new(move |chunk: StreamChunk| {
                if let Some(extra) = chunk.delta.and_then(|d| d.extra) {
                    if extra.get("control").and_then(|v| v.as_str()) == Some("mute_post_response") {
                        if let Some(enabled) = extra.get("enabled").and_then(|v| v.as_bool()) {
                            mute_events_c
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(enabled);
                        }
                    }
                }
            })),
        )
        .await
        .expect("max_turns exit");
    assert!(!res.finished_naturally);
    let events = mute_events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        events,
        vec![true, false],
        "must emit mute=false on max-turn exit"
    );
}
