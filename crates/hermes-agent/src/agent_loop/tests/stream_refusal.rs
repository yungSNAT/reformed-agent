/// Plays one scripted answer per request and records the model and whether it was streamed.
struct RefusingProvider {
    script: Mutex<std::collections::VecDeque<Result<Message, AgentError>>>,
    requests: Mutex<Vec<(&'static str, String)>>,
    /// Sent before the scripted error of a stream.
    first_chunk: Option<StreamChunk>,
}

impl RefusingProvider {
    fn new(script: impl IntoIterator<Item = Result<Message, AgentError>>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().collect()),
            requests: Mutex::default(),
            first_chunk: None,
        }
    }

    fn answer(&self, kind: &'static str, model: Option<&str>) -> Result<Message, AgentError> {
        let model = model.unwrap_or_default().to_string();
        self.requests.lock().unwrap().push((kind, model));
        let next = self.script.lock().unwrap().pop_front();
        next.expect("an answer for every request")
    }

    fn requests(&self) -> Vec<(&'static str, String)> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl LlmProvider for RefusingProvider {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        Ok(hermes_core::LlmResponse {
            message: self.answer("whole", model)?,
            usage: None,
            model: model.unwrap_or_default().to_string(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        let mut chunks: Vec<_> = self.first_chunk.clone().map(Ok).into_iter().collect();
        match self.answer("stream", model) {
            Ok(message) => {
                chunks.push(Ok(stream_chunk_content(
                    message.content.as_deref().unwrap(),
                )));
                for call in message.tool_calls.iter().flatten() {
                    chunks.push(Ok(stream_chunk_tool_name(0, &call.id, &call.function.name)));
                    chunks.push(Ok(stream_chunk_tool_args(0, &call.function.arguments)));
                }
                chunks.push(Ok(stream_chunk_finish("stop")));
            }
            Err(error) => chunks.push(Err(error)),
        }
        futures::StreamExt::boxed(futures::stream::iter(chunks))
    }
}

/// What a streamed run showed: the text deltas, thinking, the frames and the retry notices.
#[derive(Default)]
struct Shown {
    deltas: Mutex<Vec<String>>,
    thinking: Mutex<Vec<String>>,
    frames: Mutex<Vec<(Option<String>, Option<String>)>>,
    retries: Mutex<Vec<String>>,
}

async fn run_refused_stream(
    provider: &Arc<RefusingProvider>,
    registry: ToolRegistry,
    configure: impl FnOnce(&mut AgentConfig),
) -> (Result<AgentResult, AgentError>, Arc<Shown>) {
    let mut config = AgentConfig {
        model: "openai:primary-model".into(),
        skip_memory: true,
        skip_context_files: true,
        stream_read_max_retries: 1,
        ..AgentConfig::default()
    };
    let _home = isolate_route_learning_home(&mut config);
    configure(&mut config);
    let shown = Arc::new(Shown::default());
    let (deltas, thinking, frames, retries) =
        (shown.clone(), shown.clone(), shown.clone(), shown.clone());
    let agent = AgentLoop::new(config, Arc::new(registry), provider.clone()).with_callbacks(
        AgentCallbacks {
            on_stream_delta: Some(Box::new(move |text: &str| {
                deltas.deltas.lock().unwrap().push(text.to_string());
            })),
            on_thinking: Some(Box::new(move |text: &str| {
                thinking.thinking.lock().unwrap().push(text.to_string());
            })),
            status_callback: Some(Arc::new(move |_, message| {
                if message.starts_with("LLM API retry in") {
                    retries.retries.lock().unwrap().push(message.to_string());
                }
            })),
            ..AgentCallbacks::default()
        },
    );
    let on_chunk = move |chunk: StreamChunk| {
        let text = chunk.delta.and_then(|delta| delta.content);
        if text.is_some() || chunk.finish_reason.is_some() {
            let frame = (text, chunk.finish_reason);
            frames.frames.lock().unwrap().push(frame);
        }
    };
    let result = agent
        .run_stream(vec![Message::user("hi")], None, Some(Box::new(on_chunk)))
        .await;
    (result, shown)
}

fn api_error(text: &str) -> AgentError {
    AgentError::LlmApi(text.into())
}

#[tokio::test(start_paused = true)]
async fn a_stream_refused_before_its_first_chunk_waits_and_tries_again() {
    for error in [
        api_error("API error 429 Too Many Requests: slow down"),
        api_error("API error 500 Internal Server Error: <no body>"),
        api_error("API error 502 Bad Gateway: <no body>"),
        // The body names a connection failure, but the server did answer.
        api_error("API error 503 Service Unavailable: upstream connect error or disconnect"),
        api_error("API error 529 <unknown status code>: <no body>"),
        api_error("Bedrock model overloaded: connection dropped upstream"),
        api_error("Bedrock API error 503: upstream disconnect"),
        AgentError::RateLimited {
            retry_after_secs: None,
        },
    ] {
        let provider = Arc::new(RefusingProvider::new([
            Err(error.clone()),
            Err(error.clone()),
            Ok(Message::assistant("Recovered")),
        ]));
        let started = tokio::time::Instant::now();
        let (result, shown) = run_refused_stream(&provider, ToolRegistry::new(), |_| {}).await;

        let result = result.unwrap_or_else(|e| panic!("{error} ended the turn: {e}"));
        let last = result.messages.last().and_then(|m| m.content.as_deref());
        assert_eq!(last, Some("Recovered"), "{error}");
        let kinds: Vec<_> = provider.requests().iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, ["stream", "whole", "whole"], "{error}");
        let retries = shown.retries.lock().unwrap().clone();
        assert_eq!(retries.len(), 2, "{error}: {retries:?}");
        assert!(
            retries[0].ends_with("(attempt 1/3)"),
            "{error}: {retries:?}"
        );
        assert!(
            retries[1].ends_with("(attempt 2/3)"),
            "{error}: {retries:?}"
        );
        // One second and two, each with a little jitter.
        assert!(started.elapsed() > Duration::from_millis(2500), "{error}");
        assert_eq!(*shown.deltas.lock().unwrap(), ["Recovered"], "{error}");
        assert_eq!(
            *shown.frames.lock().unwrap(),
            [
                (Some("Recovered".to_string()), None),
                (None, Some("stop".to_string())),
            ],
            "{error}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_stream_moves_to_the_configured_fallback_model() {
    let stream = ("stream", "primary-model".to_string());
    let retry = ("whole", "primary-model".to_string());
    let backup = ("whole", "backup-model".to_string());
    for (error, expected) in [
        // As for a blocking request, a rate limit with no other key does not wait.
        (
            "API error 429 Too Many Requests: slow down",
            vec![stream.clone(), backup.clone()],
        ),
        (
            "API error 503 Service Unavailable: busy",
            vec![stream, retry, backup],
        ),
    ] {
        let refusals = expected.len() - 1;
        let script = std::iter::repeat_with(|| Err(api_error(error)))
            .take(refusals)
            .chain([Ok(Message::assistant("From the backup"))]);
        let provider = Arc::new(RefusingProvider::new(script));
        let (result, _) = run_refused_stream(&provider, ToolRegistry::new(), |config| {
            config.retry.max_retries = 1;
            config.retry.fallback_models = vec!["openrouter:backup-model".into()];
        })
        .await;

        let messages = result.expect("the backup answers").messages;
        let last = messages.last().and_then(|m| m.content.as_deref());
        assert_eq!(last, Some("From the backup"), "{error}");
        assert_eq!(provider.requests(), expected, "{error}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_dropped_connection_is_streamed_again_before_the_waits_begin() {
    let dropped = || Err(api_error("Stream read error: connection lost"));
    let provider = Arc::new(RefusingProvider::new([
        dropped(),
        dropped(),
        Ok(Message::assistant("Recovered")),
    ]));
    let (result, shown) = run_refused_stream(&provider, ToolRegistry::new(), |_| {}).await;

    result.expect("the turn goes on");
    let kinds: Vec<_> = provider.requests().iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, ["stream", "stream", "whole"]);
    assert_eq!(shown.retries.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_stream_that_started_or_that_a_wait_cannot_fix_is_not_sent_again() {
    let thinking = StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: None,
            extra: Some(serde_json::json!({"thinking": "Fixture reasoning"})),
        }),
        finish_reason: None,
        usage: None,
    };
    for (error, first_chunk) in [
        ("API error 503 Service Unavailable: busy", Some(thinking)),
        (
            "API error 503 Service Unavailable: busy",
            Some(stream_chunk_content("Back up")),
        ),
        (
            "API error 503 Service Unavailable: busy",
            Some(stream_chunk_tool_name(0, "call-1", "terminal")),
        ),
        ("API error 400 Bad Request: bad field", None),
        ("API error 403 Forbidden: no access", None),
        ("API error 413 Payload Too Large: too long", None),
    ] {
        let mut provider = RefusingProvider::new([Err(api_error(error))]);
        provider.first_chunk = first_chunk;
        let provider = Arc::new(provider);
        let (result, _) = run_refused_stream(&provider, ToolRegistry::new(), |_| {}).await;

        let failure = result.expect_err(error).to_string();
        assert!(failure.contains(error), "{failure}");
        assert_eq!(provider.requests().len(), 1, "{error}");
    }
}

/// Some servers send the prompt's token count or an empty text before their error.
#[tokio::test(start_paused = true)]
async fn a_stream_that_fails_before_any_reply_is_sent_again() {
    let usage = StreamChunk {
        delta: None,
        finish_reason: None,
        usage: Some(hermes_core::UsageStats {
            prompt_tokens: 10,
            ..Default::default()
        }),
    };
    for first_chunk in [usage, stream_chunk_content("")] {
        let mut provider = RefusingProvider::new([
            Err(api_error("API error 529 part-way through the reply: busy")),
            Ok(Message::assistant("Recovered")),
        ]);
        provider.first_chunk = Some(first_chunk);
        let provider = Arc::new(provider);
        let (result, _) = run_refused_stream(&provider, ToolRegistry::new(), |_| {}).await;

        let messages = result.expect("the turn goes on").messages;
        let last = messages.last().and_then(|m| m.content.as_deref());
        assert_eq!(last, Some("Recovered"));
        let kinds: Vec<_> = provider.requests().iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, ["stream", "whole"]);
    }
}

/// An editor that already showed text from an earlier step gets the final answer from the
/// stream alone.
#[tokio::test(start_paused = true)]
async fn an_answer_after_a_refusal_is_shown_when_an_earlier_step_already_streamed_text() {
    let mut registry = ToolRegistry::new();
    let schema = ToolSchema::new("check", "Check", hermes_core::JsonSchema::new("object"));
    registry.register("check", schema, Arc::new(|_| Ok("checked".into())));
    let call = ToolCall {
        id: "call-1".into(),
        function: hermes_core::FunctionCall {
            name: "check".into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    };
    let checking = Message::assistant_with_tool_calls(Some("Checking.".into()), vec![call]);
    let mut recovered =
        Message::assistant("All good.\n<memory-context>\nprivate fixture\n</memory-context>");
    recovered.reasoning_content = Some("Checked the output".into());
    let provider = Arc::new(RefusingProvider::new([
        Ok(checking),
        Err(api_error("API error 503 Service Unavailable: busy")),
        Ok(recovered),
    ]));
    let (result, shown) = run_refused_stream(&provider, registry, |_| {}).await;

    assert!(result.expect("the turn goes on").finished_naturally);
    assert_eq!(
        *shown.deltas.lock().unwrap(),
        ["Checking.", "All good.\n"],
        "recalled memory stays hidden"
    );
    assert_eq!(*shown.thinking.lock().unwrap(), ["Checked the output"]);
}

#[tokio::test(start_paused = true)]
async fn fallback_reply_with_only_scrubbed_memory_emits_no_text_delta() {
    let provider = Arc::new(RefusingProvider::new([
        Err(api_error("API error 503 Service Unavailable: busy")),
        Ok(Message::assistant(
            "<memory-context>\nprivate fixture\n</memory-context>",
        )),
    ]));
    let (result, shown) = run_refused_stream(&provider, ToolRegistry::new(), |_| {}).await;
    assert!(result.expect("turn completes").finished_naturally);
    assert!(shown.deltas.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn failed_budget_settlement_skips_stream_refusal_retry() {
    let home = tempfile::tempdir().unwrap();
    let store = crate::SessionPersistence::new(home.path());
    assert_eq!(store.session_spend_usd("fixture").unwrap(), 0.0);
    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_charge BEFORE UPDATE OF spent_usd ON sessions
        BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
    )
    .unwrap();
    let provider = Arc::new(RefusingProvider::new([
        Err(api_error("API error 503 Service Unavailable: busy")),
        Ok(Message::assistant("should never be called")),
    ]));
    let mut config = AgentConfig {
        model: "anthropic:claude-haiku-5-5".to_string(),
        session_id: Some("fixture".into()),
        skip_memory: true,
        skip_context_files: true,
        max_cost_usd: Some(0.05),
        ..AgentConfig::default()
    };
    let _isolated = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider.clone())
        .with_session_budget_root(home.path().into());
    let err = agent
        .run_stream(vec![Message::user("hi")], None, Some(Box::new(|_| {})))
        .await
        .expect_err("unsettled budget write must not retry");
    assert!(err.to_string().contains("synthetic write failure"), "{err}");
    assert_eq!(provider.requests().len(), 1);
}
