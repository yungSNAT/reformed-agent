// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Golden dual-mode behavioral regression tests verifying that `AgentLoop::run`
//! and `AgentLoop::run_stream(Some(...))` produce identical outcomes through the
//! unified `run_core` driver across normal completion, tool calls, semantic retry,
//! graceful interruption, malformed tool calls, and `run_stream(None)`.

use super::*;
use futures::stream::{self, BoxStream, StreamExt};
use hermes_core::JsonSchema;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// The finish reason of a scripted reply whose request fails, once its text has streamed.
const SCRIPTED_FAILURE: &str = "scripted_failure";
/// As `SCRIPTED_FAILURE`, but the connection drops, which the agent may retry.
const SCRIPTED_DROP: &str = "scripted_drop";

struct ScriptedDualProvider {
    responses: Mutex<VecDeque<LlmResponse>>,
    requests: Mutex<Vec<Vec<Message>>>,
    stream_calls: std::sync::atomic::AtomicUsize,
    chat_calls: std::sync::atomic::AtomicUsize,
}

impl ScriptedDualProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            stream_calls: std::sync::atomic::AtomicUsize::new(0),
            chat_calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn next_response(&self, messages: &[Message]) -> LlmResponse {
        self.requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(messages.to_vec());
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
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.chat_calls.fetch_add(1, Ordering::Relaxed);
        let resp = self.next_response(messages);
        if let Some(error) = scripted_error(&resp) {
            return Err(error);
        }
        Ok(resp)
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        self.stream_calls.fetch_add(1, Ordering::Relaxed);
        let resp = self.next_response(messages);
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
                        extra_content: None,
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
        if let Some(error) = scripted_error(&resp) {
            chunks.push(Err(error));
            return stream::iter(chunks).boxed();
        }
        chunks.push(Ok(StreamChunk {
            delta: None,
            finish_reason: resp.finish_reason.clone(),
            usage: resp.usage.clone(),
        }));
        stream::iter(chunks).boxed()
    }
}

fn scripted_error(resp: &LlmResponse) -> Option<AgentError> {
    let error = match resp.finish_reason.as_deref()? {
        SCRIPTED_FAILURE => "API error 400: fixture request rejected",
        SCRIPTED_DROP => "connection reset",
        _ => return None,
    };
    Some(AgentError::LlmApi(error.into()))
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

#[tokio::test]
async fn a_turn_goes_on_after_a_cut_off_call_is_refused() {
    let reply = |text: Option<&str>, name: &str, arguments: &str, finish: &str| {
        let mut message = Message::assistant(text.unwrap_or_default());
        message.content = text.map(str::to_string);
        message.tool_calls = Some(vec![fixture_call(name, arguments)]);
        LlmResponse {
            message,
            usage: None,
            model: "gpt-5.5".into(),
            finish_reason: Some(finish.into()),
        }
    };
    // The first reply mutes the stream, as only housekeeping follows its text. A call that was cut
    // before its name leaves no message to answer.
    for (streaming, name) in [(true, "terminal"), (false, "terminal"), (false, "")] {
        let mut registry = ToolRegistry::new();
        for tool in ["todo", "terminal"] {
            registry.register(
                tool,
                ToolSchema::new(tool, "fixture", JsonSchema::new("object")),
                Arc::new(|_| Ok("saved".into())),
            );
        }
        let provider = Arc::new(ScriptedDualProvider::new(vec![
            reply(Some("Saved."), "todo", "{}", "tool_calls"),
            reply(None, name, "{\"command\":\"ls", "length"),
            text_response("All done", 5, 5),
        ]));
        let tmp = tempfile::tempdir().expect("tempdir");
        let config = AgentConfig {
            hermes_home: Some(tmp.path().to_string_lossy().to_string()),
            isolated: true,
            truncated_tool_call_max_retries: 0,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(config, Arc::new(registry), provider);
        let messages = vec![Message::user("save it, then look")];
        let shown = Arc::new(Mutex::new(String::new()));
        let result = if streaming {
            let shown = shown.clone();
            let on_chunk = move |chunk: StreamChunk| {
                let text = chunk.delta.and_then(|delta| delta.content);
                shown.lock().unwrap().push_str(&text.unwrap_or_default());
            };
            agent
                .run_stream(messages, None, Some(Box::new(on_chunk)))
                .await
        } else {
            agent.run(messages, None).await
        }
        .expect("the turn goes on");
        let last = result.messages.last().unwrap();
        assert_eq!(last.content.as_deref(), Some("All done"), "{name:?}");
        let shown = shown.lock().unwrap();
        assert_eq!(shown.contains("All done"), streaming, "{shown:?}");
    }
}

fn fixture_call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: format!("call-{name}"),
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    }
}

#[tokio::test]
async fn a_blank_call_before_the_last_is_stored_as_one_that_takes_nothing() {
    let calls = vec![fixture_call("todo", ""), fixture_call("no_such_tool", "{}")];
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        LlmResponse {
            message: Message::assistant_with_tool_calls(None, calls),
            usage: None,
            model: "gpt-5.5".into(),
            finish_reason: Some("length".into()),
        },
        text_response("All done", 5, 5),
    ]));
    let tmp = tempfile::tempdir().expect("tempdir");
    let config = AgentConfig {
        hermes_home: Some(tmp.path().to_string_lossy().to_string()),
        isolated: true,
        truncated_tool_call_max_retries: 0,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider);
    let messages = vec![Message::user("save it")];
    let result = agent
        .run_stream(messages, None, Some(Box::new(|_| {})))
        .await
        .expect("the turn goes on");
    let stored: Vec<_> = (result.messages.iter())
        .flat_map(|message| message.tool_calls.iter().flatten())
        .map(|call| call.function.arguments.as_str())
        .collect();
    assert_eq!(stored, ["{}", "{}"]);
}

#[test]
fn a_capped_reply_keeps_its_text_and_no_call() {
    let call = fixture_call("todo", "{}");
    let mut reply = Message::assistant_with_tool_calls(Some("Half done".into()), vec![call]);
    // These are sent back as they are.
    reply.anthropic_content_blocks = Some(vec![
        serde_json::json!({"type": "tool_use", "id": "call-todo", "name": "todo", "input": {}}),
    ]);
    let mut ctx = ContextManager::new(1_000);
    AgentLoop::keep_capped_reply(&mut ctx, &reply);
    let kept = ctx.get_messages().last().unwrap();
    assert_eq!(kept.content.as_deref(), Some("Half done"));
    assert!(kept.tool_calls.is_none());
    assert!(kept.anthropic_content_blocks.is_none());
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

/// A text reply that stopped for `reason`; each reports 15 tokens.
fn reply_ending(content: &str, reason: &str) -> LlmResponse {
    LlmResponse {
        finish_reason: Some(reason.into()),
        ..text_response(content, 10, 5)
    }
}

fn cut_reply(content: &str) -> LlmResponse {
    reply_ending(content, "length")
}

/// Run `script` in one mode, with `echo_tool` available.
async fn run_script(
    script: Vec<LlmResponse>,
    streaming: bool,
) -> (AgentResult, Arc<ScriptedDualProvider>) {
    let provider = Arc::new(ScriptedDualProvider::new(script));
    let (agent, _tmp) = make_agent(provider.clone(), true);
    (run_in_mode(&agent, streaming).await, provider)
}

type Statuses = Arc<Mutex<Vec<(String, String)>>>;

/// Keeps the type and text of each status notice the agent sends.
fn record_statuses(agent: AgentLoop) -> (AgentLoop, Statuses) {
    let statuses = Statuses::default();
    let seen = statuses.clone();
    let agent = agent.with_callbacks(AgentCallbacks {
        status_callback: Some(Arc::new(move |event_type, message| {
            let status = (event_type.to_string(), message.to_string());
            seen.lock().unwrap().push(status);
        })),
        ..AgentCallbacks::default()
    });
    (agent, statuses)
}

async fn run_in_mode(agent: &AgentLoop, streaming: bool) -> AgentResult {
    let messages = vec![Message::user("hi")];
    let result = if streaming {
        agent
            .run_stream(messages, None, Some(Box::new(|_| {})))
            .await
    } else {
        agent.run(messages, None).await
    };
    result.expect("run")
}

/// The role and text of every row but the system ones.
fn conversation(messages: &[Message]) -> Vec<(MessageRole, &str)> {
    messages
        .iter()
        .filter(|m| m.role != MessageRole::System)
        .map(|m| (m.role, m.content.as_deref().unwrap_or_default()))
        .collect()
}

/// The result keeps `reply` as its one assistant row, with no request for the rest beside it.
fn assert_one_reply(result: &AgentResult, reply: &str) {
    assert_eq!(
        conversation(&result.messages),
        [(MessageRole::User, "hi"), (MessageRole::Assistant, reply)]
    );
}

fn assert_marked_cut(result: &AgentResult) {
    assert!(!result.finished_naturally && !result.interrupted);
    assert!(result.cut_reply_notice().is_some());
    // The notice would reach the model on the next turn if it were saved.
    assert_eq!(result.messages.last().unwrap().role, MessageRole::Assistant);
}

fn total_tokens(result: &AgentResult) -> Option<u64> {
    result.usage.as_ref().map(|usage| usage.total_tokens)
}

/// Checks that every request alternated its roles and ended with a row for the model to answer.
/// Returns how many there were.
fn checked_requests(provider: &ScriptedDualProvider) -> usize {
    let requests = provider.requests.lock().unwrap_or_else(|e| e.into_inner());
    for request in requests.iter() {
        let rows = conversation(request);
        assert!(
            rows.windows(2).all(|pair| pair[0].0 != pair[1].0),
            "{rows:?}"
        );
        assert_ne!(rows.last().expect("rows").0, MessageRole::Assistant);
    }
    requests.len()
}

const DESKTOP_MARKERS: &str = "\n\n[Image attached at: /tmp/photos/upload_a.png]\n\
    [Image attached at: C:\\Pictures here\\upload_b.png]";

fn desktop_image_prompt(words: &str) -> String {
    let text = format!("{words}{DESKTOP_MARKERS}");
    let image = serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}});
    let parts = serde_json::json!([{"type": "text", "text": text}, image, image]);
    format!("__hermes_acp_parts_json__:{parts}")
}

#[tokio::test]
async fn desktop_image_intent_sends_one_request_with_both_images() {
    let prompt = desktop_image_prompt("U2 what is this");
    let answer = "It is a lighthouse.";
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        text_response(answer, 10, 5);
        3
    ]));
    let (agent, _tmp) = make_agent(provider.clone(), true);
    let run = agent.run_stream(vec![Message::user(&prompt)], None, Some(Box::new(|_| {})));
    let result = AgentLoop::with_staged_image_markers(DESKTOP_MARKERS.into(), run)
        .await
        .expect("image turn");
    let requests = provider.requests.lock().expect("recorded requests");
    assert_eq!(requests.len(), 1, "Staged paths must not cause retries");
    assert_eq!(
        conversation(&requests[0]),
        [(MessageRole::User, prompt.as_str())]
    );
    assert_eq!(
        conversation(&result.messages),
        [
            (MessageRole::User, prompt.as_str()),
            (MessageRole::Assistant, answer),
        ]
    );
}

#[test]
fn desktop_image_intent_still_checks_the_requested_file() {
    let messages = [Message::user(desktop_image_prompt("Check src/main.rs"))];
    STAGED_IMAGE_MARKERS.sync_scope(DESKTOP_MARKERS.into(), || {
        assert!(
            finalizer_task_focus_requires_retry(&messages, "It is a lighthouse.", 0),
            "The answer ignored the requested file"
        );
        assert!(
            !finalizer_task_focus_requires_retry(&messages, "I checked src/main.rs.", 0),
            "The answer named the requested file"
        );
    });
}

#[test]
fn desktop_image_intent_preserves_user_text_and_memory() {
    let words = "Please check\n\n[Image attached at: src/main.rs]\n写真";
    let plain = [Message::user(words)];
    assert_eq!(latest_user_content(&plain).as_deref(), Some(words));
    let messages = [Message::user(desktop_image_prompt(words))];
    STAGED_IMAGE_MARKERS.sync_scope(DESKTOP_MARKERS.into(), || {
        assert_eq!(latest_user_content(&messages).as_deref(), Some(words));
        assert_eq!(
            extract_last_user_assistant(&messages).0,
            format!("{words}{DESKTOP_MARKERS}")
        );
    });
}

#[test]
fn desktop_image_intent_keeps_typed_upload_names() {
    let words = "Please check this file\n\n[Image attached at: src/upload_notes.rs]";
    let parts = serde_json::json!([
        {"type": "text", "text": words},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}
    ]);
    let messages = [Message::user(format!("__hermes_acp_parts_json__:{parts}"))];
    assert_eq!(latest_user_content(&messages).as_deref(), Some(words));
    STAGED_IMAGE_MARKERS.sync_scope(DESKTOP_MARKERS.into(), || {
        assert_eq!(latest_user_content(&messages).as_deref(), Some(words));
    });
    assert!(finalizer_task_focus_requires_retry(
        &messages,
        "It is a lighthouse.",
        0
    ));
}

#[test]
fn desktop_image_intent_leaves_other_multipart_prompts_alone() {
    let words = "What is this?\n\n[Image attached at: src/main.rs]";
    let staged = "What is this?\n\n[Image attached at: /tmp/upload_a.png]";
    let image = serde_json::json!({"type": "image_url", "image_url": {"url": "data:,"}});
    for (text, tail) in [
        (words, vec![image.clone()]),
        (staged, vec![]),
        (staged, vec![image.clone(), image.clone()]),
        (staged, vec![serde_json::json!({"type": "audio"})]),
        (
            "words\n\n[Image attached at: /tmp/upload_a.png]\nmore",
            vec![image],
        ),
    ] {
        let mut parts = vec![serde_json::json!({"type":"text", "text":text})];
        parts.extend(tail);
        let prompt = format!("__hermes_acp_parts_json__:{}", Value::Array(parts));
        assert_eq!(
            latest_user_content(&[Message::user(prompt)]).as_deref(),
            Some(text)
        );
    }
}

#[tokio::test]
async fn a_cut_reply_is_finished_as_one_message() {
    for streaming in [false, true] {
        let script = vec![cut_reply("Part one"), text_response(" part two", 10, 5)];
        let (result, provider) = run_script(script, streaming).await;
        assert!(result.finished_naturally);
        assert_one_reply(&result, "Part one part two");
        assert_eq!(total_tokens(&result), Some(30));
        assert_eq!(checked_requests(&provider), 2);
        let streamed = provider.stream_calls.load(Ordering::Relaxed);
        assert_eq!(streamed, if streaming { 2 } else { 0 });
        let requests = provider.requests.lock().unwrap();
        assert_eq!(
            conversation(&requests[1])[1..],
            [
                (MessageRole::Assistant, "Part one"),
                (MessageRole::User, cut_reply::CONTINUE_CUT_REPLY)
            ]
        );
    }
}

#[tokio::test]
async fn a_cut_inside_a_word_or_number_is_joined_with_nothing_added() {
    for (head, rest, whole) in [
        ("The heron nes", "ted.", "The heron nested."),
        (r#"{"total": 12"#, "34}", r#"{"total": 1234}"#),
    ] {
        let script = || vec![cut_reply(head), text_response(rest, 10, 5)];
        let (result, _) = run_script(script(), false).await;
        assert_one_reply(&result, whole);

        let (agent, _tmp) = make_agent(Arc::new(ScriptedDualProvider::new(script())), true);
        let streamed = Arc::new(Mutex::new(String::new()));
        let seen = streamed.clone();
        let result = agent
            .run_stream(
                vec![Message::user("hi")],
                None,
                Some(Box::new(move |chunk: StreamChunk| {
                    if let Some(text) = chunk.delta.and_then(|d| d.content) {
                        seen.lock().unwrap().push_str(&text);
                    }
                })),
            )
            .await
            .expect("run");
        assert_one_reply(&result, whole);
        assert_eq!(streamed.lock().unwrap().as_str(), whole);
    }
}

#[tokio::test]
async fn a_reply_still_cut_after_3_more_requests_is_kept_and_marked() {
    for streaming in [false, true] {
        let script = ["One, ", "two, ", "three, ", "four, ", "never asked for"];
        let provider = Arc::new(ScriptedDualProvider::new(script.map(cut_reply).into()));
        let (agent, _tmp) = make_agent(provider.clone(), false);
        let (agent, statuses) = record_statuses(agent);
        let result = run_in_mode(&agent, streaming).await;
        assert_marked_cut(&result);
        assert_one_reply(&result, "One, two, three, four, ");
        assert_eq!(total_tokens(&result), Some(60));
        assert_eq!(checked_requests(&provider), 4);
        let statuses = statuses.lock().unwrap();
        for status in [
            ("lifecycle", "Reply cut off, asking for the rest (3/3)"),
            ("error", AgentResult::CUT_REPLY_NOTICE),
        ] {
            let status = (status.0.to_string(), status.1.to_string());
            assert!(statuses.contains(&status), "{statuses:?}");
        }
    }
}

#[tokio::test]
async fn a_continuation_that_adds_no_text_ends_the_requests() {
    let mut reasoning_only = text_response("", 10, 5);
    reasoning_only.message.reasoning_content = Some("Now the second part".into());
    for rest in [cut_reply(""), text_response("", 10, 5), reasoning_only] {
        for streaming in [false, true] {
            let script = vec![
                cut_reply("Part one"),
                rest.clone(),
                text_response("never asked for", 10, 5),
            ];
            let (result, provider) = run_script(script, streaming).await;
            assert_marked_cut(&result);
            assert_one_reply(&result, "Part one");
            assert_eq!(total_tokens(&result), Some(30));
            assert_eq!(checked_requests(&provider), 2);
        }
    }
}

#[tokio::test]
async fn open_reasoning_or_a_written_tool_call_is_not_continued() {
    for text in [
        "<think>still weighing",
        "<redacted_thinking>still weighing",
        "Done so far.\n<REASONING>still weighing",
        "Running it.\n<tool_call>{\"name\":\"echo_tool\"",
        "Running it.\n<tool_use>\n<name>echo_tool</name>",
        "Running it.\n<function_calls>",
        "Running it.\n```tool_call\n{\"name\":\"echo_tool\"",
    ] {
        for streaming in [false, true] {
            let script = vec![cut_reply(text), text_response("never asked for", 10, 5)];
            let (result, provider) = run_script(script, streaming).await;
            assert_marked_cut(&result);
            assert_one_reply(&result, text);
            assert_eq!(checked_requests(&provider), 1, "{text}");
        }
    }
    assert!(cut_reply::can_continue_text(
        "<think>weighed</think>The answer is"
    ));
}

#[tokio::test]
async fn a_tool_call_in_the_rest_of_a_cut_reply_runs() {
    for streaming in [false, true] {
        let mut cut = cut_reply("Part one");
        cut.message.reasoning_content = Some("First thought".into());
        let mut call = tool_call_response("call-1", "echo_tool", r#"{"x":1}"#);
        call.message.reasoning_content = Some("Second thought".into());
        call.message.anthropic_content_blocks = Some(vec![
            serde_json::json!({"type": "thinking", "thinking": "Second thought", "signature": "s"}),
            serde_json::json!({"type": "tool_use", "id": "call-1", "name": "echo_tool", "input": {"x": 1}}),
        ]);
        let script = vec![cut, call, text_response("Final answer", 10, 5)];
        let (result, provider) = run_script(script, streaming).await;
        assert!(result.finished_naturally);
        let rows = conversation(&result.messages);
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert_eq!(rows[1], (MessageRole::Assistant, "Part one"));
        assert!(rows[2].0 == MessageRole::Tool && rows[2].1.contains("echo:"));
        assert_eq!(rows[3], (MessageRole::Assistant, "Final answer"));
        assert_eq!(total_tokens(&result), Some(45));
        assert_eq!(checked_requests(&provider), 3);
        if !streaming {
            // The scripted stream carries neither reasoning nor Anthropic's own blocks.
            let reply = result
                .messages
                .iter()
                .find(|m| m.tool_calls.is_some())
                .expect("tool call row");
            assert_eq!(
                reply.reasoning_content.as_deref(),
                Some("First thought\nSecond thought")
            );
            // Its signed thinking followed the 2 rows the join removed.
            assert!(reply.anthropic_content_blocks.is_none());
        }
    }
}

#[tokio::test]
async fn a_cut_reply_keeps_its_reasoning_when_the_rest_has_none() {
    let mut cut = cut_reply("Part one");
    cut.message.reasoning_content = Some("First thought".into());
    let script = vec![cut, text_response(" and two", 10, 5)];
    let (result, _) = run_script(script, false).await;
    assert_one_reply(&result, "Part one and two");
    let reply = result.messages.last().expect("a reply");
    assert_eq!(reply.reasoning_content.as_deref(), Some("First thought"));
}

#[tokio::test]
async fn a_tool_call_cut_in_the_first_reply_is_asked_for_again_not_continued() {
    for streaming in [false, true] {
        let mut call = tool_call_response("call-1", "echo_tool", r#"{"x":"#);
        call.message.content = Some("Let me check.".into());
        call.finish_reason = Some("length".into());
        let (result, provider) =
            run_script(vec![call, text_response("Done", 10, 5)], streaming).await;
        assert!(result.finished_naturally);
        assert_eq!(
            result.messages.last().unwrap().content.as_deref(),
            Some("Done")
        );
        let requests = provider.requests.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(requests.len(), 2);
        assert!(!requests
            .iter()
            .flatten()
            .any(|m| m.content.as_deref() == Some(cut_reply::CONTINUE_CUT_REPLY)));
    }
}

#[tokio::test]
async fn a_tool_call_cut_in_the_rest_of_a_reply_is_dropped_and_the_text_kept() {
    for streaming in [false, true] {
        let mut call = tool_call_response("call-1", "echo_tool", r#"{"x":1}"#);
        call.finish_reason = Some("length".into());
        let (result, provider) = run_script(vec![cut_reply("Part one"), call], streaming).await;
        assert_marked_cut(&result);
        assert_one_reply(&result, "Part one");
        assert!(result.messages.iter().all(|m| m.tool_calls.is_none()));
        assert_eq!(checked_requests(&provider), 2);

        let script = vec![
            cut_reply("Part one"),
            cut_reply(r#"<tool_call>{"name":"echo_tool","arguments":{"x":1}}</tool_call>"#),
            text_response(" part two", 10, 5),
        ];
        let (result, provider) = run_script(script, streaming).await;
        assert!(result.finished_naturally);
        assert_one_reply(&result, "Part one part two");
        assert_eq!(checked_requests(&provider), 3);
    }
}

#[tokio::test]
async fn a_failed_request_for_the_rest_keeps_the_text() {
    for (streaming, kept) in [(false, "Part one"), (true, "Part one part two")] {
        let script = vec![
            cut_reply("Part one"),
            reply_ending(" part two", SCRIPTED_FAILURE),
        ];
        let provider = Arc::new(ScriptedDualProvider::new(script));
        let (agent, _tmp) = make_agent(provider.clone(), false);
        let (agent, statuses) = record_statuses(agent);
        let result = run_in_mode(&agent, streaming).await;
        assert!(statuses
            .lock()
            .unwrap()
            .iter()
            .any(|(event_type, message)| {
                event_type == "error"
                    && message.starts_with("Could not get the rest of the reply: ")
            }));
        assert_marked_cut(&result);
        assert_one_reply(&result, kept);
        assert_eq!(total_tokens(&result), Some(15));
        assert_eq!(checked_requests(&provider), 2);
    }
}

#[tokio::test]
async fn a_reconnect_keeps_only_the_last_attempts_text() {
    let mut dropped = tool_call_response("call-1", "echo_tool", "{}");
    dropped.message.content = Some(" part".into());
    dropped.finish_reason = Some(SCRIPTED_DROP.into());
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        cut_reply("Part one"),
        dropped,
        reply_ending(" part two", SCRIPTED_FAILURE),
    ]));
    let (agent, _tmp) = make_agent(provider.clone(), true);
    let notices = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = notices.clone();
    let result = agent
        .run_stream(
            vec![Message::user("hi")],
            None,
            Some(Box::new(move |chunk: StreamChunk| {
                if chunk.delta.and_then(|d| d.content).as_deref() == Some(STREAM_RECONNECT_MARKER) {
                    seen.fetch_add(1, Ordering::Relaxed);
                }
            })),
        )
        .await
        .expect("run");
    assert_eq!(notices.load(Ordering::Relaxed), 1);
    assert_marked_cut(&result);
    assert_one_reply(&result, "Part one part two");
    assert_eq!(checked_requests(&provider), 3);
}

#[tokio::test]
async fn an_interrupt_before_the_rest_arrives_keeps_the_text() {
    for streaming in [false, true] {
        let provider = Arc::new(ScriptedDualProvider::new(vec![cut_reply("Part one")]));
        let (agent, _tmp) = make_agent(provider.clone(), false);
        let interrupt = agent.interrupt.clone();
        let agent = agent.with_callbacks(AgentCallbacks {
            status_callback: Some(Arc::new(move |_, message| {
                if message.starts_with("Reply cut off, asking") {
                    interrupt.interrupt(None);
                }
            })),
            ..AgentCallbacks::default()
        });
        let result = run_in_mode(&agent, streaming).await;
        assert!(result.interrupted);
        assert_one_reply(&result, "Part one");
        assert_eq!(total_tokens(&result), Some(15));
        assert_eq!(checked_requests(&provider), 1);
    }
}

#[tokio::test]
async fn an_interrupt_while_the_rest_streams_keeps_the_text() {
    let provider = Arc::new(ScriptedDualProvider::new(vec![
        cut_reply("Part one"),
        text_response(" part two", 10, 5),
    ]));
    let (agent, _tmp) = make_agent(provider.clone(), false);
    let interrupt = agent.interrupt.clone();
    let result = agent
        .run_stream(
            vec![Message::user("hi")],
            None,
            Some(Box::new(move |chunk: StreamChunk| {
                if chunk.delta.and_then(|d| d.content).as_deref() == Some(" part two") {
                    interrupt.interrupt(None);
                }
            })),
        )
        .await
        .expect("run");
    assert!(result.interrupted);
    assert_one_reply(&result, "Part one part two");
    assert_eq!(total_tokens(&result), Some(15));
    assert_eq!(checked_requests(&provider), 2);
}

#[tokio::test]
async fn the_spend_cap_ends_the_requests_for_the_rest() {
    for streaming in [false, true] {
        let script = ["Part one", " part two", "never asked for"].map(|text| {
            let mut reply = cut_reply(text);
            reply.usage.as_mut().expect("usage").estimated_cost = Some(0.006);
            reply
        });
        let provider = Arc::new(ScriptedDualProvider::new(script.into()));
        let (mut agent, _tmp) = make_agent(provider.clone(), false);
        agent.config.max_cost_usd = Some(0.01);
        agent.config.session_id = Some("fixture".into());
        let budget = tempfile::tempdir().expect("tempdir");
        let agent = agent.with_session_budget_root(budget.path().into());
        let result = run_in_mode(&agent, streaming).await;
        assert!(!result.finished_naturally);
        assert_eq!(checked_requests(&provider), 2);
        assert_one_reply(&result, "Part one part two");
        assert!(result
            .messages
            .last()
            .and_then(|m| m.content.as_deref())
            .is_some_and(|note| note.starts_with("Cost guard tripped")));
        assert!((result.session_cost_usd.expect("priced") - 0.012).abs() < 1e-9);
        let stored = crate::SessionPersistence::new(budget.path())
            .session_spend_usd("fixture")
            .expect("stored spend");
        assert!((stored - 0.012).abs() < 1e-9, "{stored}");
    }
}
