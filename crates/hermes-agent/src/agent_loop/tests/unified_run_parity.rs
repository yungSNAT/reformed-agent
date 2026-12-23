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
        if has_content || has_tools {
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
            chunks.push(Ok(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: resp.message.content.clone(),
                    tool_calls: tool_deltas,
                    extra: None,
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

enum Step {
    Reply(Box<LlmResponse>),
    Fail(&'static str),
    Hang,
}

/// Follows its steps in order and reports each request it receives.
struct StepProvider {
    steps: Mutex<VecDeque<Step>>,
    asked: tokio::sync::mpsc::UnboundedSender<()>,
}

#[async_trait::async_trait]
impl LlmProvider for StepProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        let step = self.steps.lock().unwrap().pop_front();
        self.asked.send(()).unwrap();
        match step.expect("a step for each request") {
            Step::Reply(reply) => Ok(*reply),
            Step::Fail(error) => Err(AgentError::LlmApi(error.into())),
            Step::Hang => std::future::pending().await,
        }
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
        unreachable!("only blocking runs are tested")
    }
}

#[tokio::test]
async fn an_interrupt_ends_a_blocking_reply_and_keeps_the_finished_tool_round() {
    for (case, max_turns, waits, retries_before) in [
        ("reply", 8, vec![Step::Hang], 0),
        ("summary at the turn limit", 1, vec![Step::Hang], 0),
        (
            "retry without tools",
            8,
            vec![Step::Fail("tools payload is invalid"), Step::Hang],
            0,
        ),
        ("backoff", 8, vec![Step::Fail("HTTP 503 unavailable")], 1),
    ] {
        let requests = waits.len() + 1;
        let mut steps = VecDeque::from([Step::Reply(Box::new(tool_call_response(
            "call-1",
            "echo_tool",
            r#"{"x":1}"#,
        )))]);
        steps.extend(waits);
        steps.push_back(Step::Reply(Box::new(text_response("Next answer", 1, 1))));
        let (asked, mut requested) = tokio::sync::mpsc::unbounded_channel();
        let provider = Arc::new(StepProvider {
            steps: Mutex::new(steps),
            asked,
        });
        let (mut agent, _home) = make_agent(provider, true);
        agent.config.max_turns = max_turns;
        agent.config.retry.base_delay_ms = 60_000;
        agent.config.retry.max_delay_ms = 60_000;
        let retries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = retries.clone();
        let agent = agent.with_callbacks(AgentCallbacks {
            status_callback: Some(Arc::new(move |_, message| {
                if message.contains("retry in") {
                    counted.fetch_add(1, Ordering::Relaxed);
                }
            })),
            ..AgentCallbacks::default()
        });

        let stop = agent.interrupt.clone();
        let (result, ()) = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::join!(agent.run(vec![Message::user("work")], None), async {
                for _ in 0..requests {
                    requested.recv().await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                stop.interrupt(None);
            })
        })
        .await
        .unwrap_or_else(|_| panic!("{case}: the interrupt did not end the run"));
        let result = result.unwrap_or_else(|error| panic!("{case}: {error}"));
        assert!(result.interrupted, "{case}");
        assert!(
            result
                .messages
                .iter()
                .any(|message| message.tool_call_id.as_deref() == Some("call-1")),
            "{case}: {:?}",
            result.messages
        );
        assert_eq!(retries.load(Ordering::Relaxed), retries_before, "{case}");

        // The stop is used up, so the next run answers.
        let next = agent.run(vec![Message::user("again")], None).await.unwrap();
        assert!(next.finished_naturally, "{case}");
    }
}
