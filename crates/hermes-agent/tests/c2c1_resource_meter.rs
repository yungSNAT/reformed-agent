//! C2C-1 TurnResourceMeter accounting, formatting and runtime integration tests.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use hermes_agent::agent_loop::{AgentConfig, AgentLoop, HarnessPresentationProfile, ToolRegistry};
use hermes_agent::resource_meter::TurnResourceMeter;
use hermes_core::{
    AgentError, LlmProvider, LlmResponse, Message, MessageRole, StreamChunk, ToolSchema, UsageStats,
};
use serde_json::Value;

#[test]
fn turn_resource_meter_tracks_tokens_tools_duration_and_formats_cleanly() {
    let mut meter = TurnResourceMeter::new();
    assert_eq!(meter.format_if_enabled(false), None);
    assert_eq!(meter.total_tokens(), 0);

    meter.record_tokens(1200, 350, 0);
    meter.record_tool_call();
    meter.set_elapsed(Duration::from_millis(1400));
    assert_eq!(meter.total_tokens(), 1550);
    assert_eq!(
        meter.format_if_enabled(true).as_deref(),
        Some("[meter] 1200 in / 350 out | 1 tool | 1.4s")
    );

    meter.record_tokens(1000, 50, 800);
    meter.record_tool_call();
    assert_eq!(meter.total_tokens(), 2600);
    assert_eq!(
        meter.format_if_enabled(true).as_deref(),
        Some("[meter] 2200 in / 400 out (800 cached) | 2 tools | 1.4s")
    );
}

struct CapturingProvider {
    captured_system: Arc<Mutex<Vec<String>>>,
    usage: UsageStats,
}

#[async_trait]
impl LlmProvider for CapturingProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        if let Some(sys) = messages
            .iter()
            .find(|m| m.role == MessageRole::System)
            .and_then(|m| m.content.clone())
        {
            self.captured_system.lock().unwrap().push(sys);
        }
        Ok(LlmResponse {
            message: Message::assistant("done"),
            finish_reason: Some("stop".into()),
            model: model.unwrap_or("test-model").to_string(),
            usage: Some(self.usage.clone()),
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
        Box::pin(futures::stream::empty())
    }
}

#[tokio::test]
async fn agent_loop_wires_harness_profile_and_resets_turn_resource_meter() {
    let run_once = |model: &'static str,
                    profile: HarnessPresentationProfile,
                    meter_enabled: bool,
                    prompt_tokens: u64,
                    cache_read_tokens: u64| async move {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(CapturingProvider {
            captured_system: Arc::clone(&captured),
            usage: UsageStats {
                prompt_tokens,
                completion_tokens: 40,
                total_tokens: prompt_tokens + 40,
                cache_read_tokens,
                ..Default::default()
            },
        });
        let config = AgentConfig {
            model: model.to_string(),
            harness_profile: profile,
            turn_resource_meter: meter_enabled,
            quiet_mode: true,
            ..AgentConfig::default()
        };
        let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), provider);
        agent.run(vec![Message::user("hello")], None).await.unwrap();
        let sys = captured.lock().unwrap().pop().unwrap_or_default();
        (sys, agent.last_turn_meter(), agent.format_last_turn_meter())
    };

    let (full_sys, full_meter, full_fmt) = run_once(
        "anthropic/claude-opus-4.6",
        HarnessPresentationProfile::Full,
        false,
        500,
        100,
    )
    .await;
    assert_eq!(full_meter.unwrap().input_tokens, 500);
    assert_eq!(full_fmt, None);

    let (thin_sys, thin_meter, thin_fmt) = run_once(
        "ollama/qwen2.5-coder:7b",
        HarnessPresentationProfile::Thin,
        true,
        300,
        200,
    )
    .await;
    assert!(
        thin_sys.len() < full_sys.len(),
        "Thin harness profile must produce shorter H1 minimal system prompt"
    );
    assert_eq!(thin_meter.unwrap().cached_tokens, 200);
    assert!(thin_fmt.unwrap().contains("300 in / 40 out (200 cached)"));

    let (auto_frontier_sys, _, _) = run_once(
        "anthropic/claude-opus-4.6",
        HarnessPresentationProfile::Auto,
        false,
        250,
        0,
    )
    .await;
    let (auto_local_sys, _, _) = run_once(
        "ollama/gpt-5-custom",
        HarnessPresentationProfile::Auto,
        false,
        250,
        0,
    )
    .await;
    assert!(auto_frontier_sys.len() < auto_local_sys.len());
}
