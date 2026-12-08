use super::*;

/// Primary runtime that rejects any request carrying tools and answers one
/// without tools, recording the model and whether tools were sent.
#[derive(Default)]
struct RejectsTools {
    calls: Mutex<Vec<(String, bool)>>,
}

#[async_trait::async_trait]
impl LlmProvider for RejectsTools {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push((model.unwrap_or_default().to_string(), !tools.is_empty()));
        if !tools.is_empty() {
            return Err(AgentError::LlmApi("Invalid tools payload".into()));
        }
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("Original model replied without tools"),
            finish_reason: Some("stop".into()),
            model: model.unwrap_or_default().to_string(),
            usage: None,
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
        Box::pin(futures::stream::empty())
    }
}

/// Unsets an environment variable and restores it when dropped, even on panic.
struct UnsetVar(&'static str, Option<String>);

impl UnsetVar {
    fn new(key: &'static str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::remove_var(key);
        Self(key, previous)
    }
}

impl Drop for UnsetVar {
    fn drop(&mut self) {
        if let Some(value) = &self.1 {
            std::env::set_var(self.0, value);
        }
    }
}

/// When the tool-capable fallback model's runtime cannot be built (no Nous
/// key), the turn still retries the original model once without tools.
#[test]
fn unbuildable_tool_fallback_still_retries_the_original_without_tools() {
    let _env_lock = super::tests::env_test_lock();
    let _no_key = UnsetVar::new("NOUS_API_KEY");
    let _no_base_url = UnsetVar::new("NOUS_BASE_URL");
    let _default_fallback = UnsetVar::new("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    let home = tempfile::tempdir().expect("tempdir");
    let primary = Arc::new(RejectsTools::default());
    let agent = AgentLoop::new(
        AgentConfig {
            model: "nous:openai/fixture-primary".to_string(),
            provider: Some("nous".to_string()),
            hermes_home: Some(home.path().to_string_lossy().to_string()),
            isolated: true,
            code_index_enabled: false,
            ..AgentConfig::default()
        },
        Arc::new(ToolRegistry::new()),
        primary.clone(),
    );
    let mut ctx = ContextManager::new(1_000);
    ctx.add_message(Message::user("Find the weekly summary."));
    let schemas = [ToolSchema::new(
        "lookup_weekly_summary",
        "Look up the weekly summary",
        hermes_core::JsonSchema::new("object"),
    )];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let response = runtime
        .block_on(agent.call_llm_with_retry_inner(&ctx, &schemas, None, None))
        .expect("the retry without tools answers");

    assert_eq!(
        response.message.content.as_deref(),
        Some("Original model replied without tools")
    );
    let calls = primary.calls.lock().unwrap().clone();
    assert_eq!(
        calls.iter().map(|(_, tools)| *tools).collect::<Vec<_>>(),
        [true, false],
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|(model, _)| model.contains("fixture-primary")),
        "{calls:?}"
    );
}
