// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What sub-agents spend counts towards their parent's `max_cost_usd`.

use super::*;
use crate::sub_agent_orchestrator::spend::SpendShare;
use crate::sub_agent_orchestrator::{SubAgentOrchestrator, SubAgentOrchestratorConfig};
use hermes_core::JsonSchema;
use std::sync::atomic::AtomicUsize;

const TASK: &str = "Count the fixtures";

/// A parent that delegates in every reply, for free, and sub-agents that answer for $0.006.
#[derive(Default)]
struct DelegatingProvider {
    calls_per_reply: usize,
    /// Each sub-agent makes a tool call first and then never gets its next reply.
    sub_agents_hang: bool,
    parent_replies: AtomicUsize,
    sub_agent_replies: AtomicUsize,
}

fn tool_call(id: String, name: &str, arguments: String) -> ToolCall {
    ToolCall {
        id,
        function: hermes_core::FunctionCall {
            name: name.into(),
            arguments,
        },
        extra_content: None,
    }
}

#[async_trait::async_trait]
impl LlmProvider for DelegatingProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let for_sub_agent = messages.iter().any(|message| {
            message.role == MessageRole::User
                && message
                    .content
                    .as_deref()
                    .is_some_and(|text| text.contains(TASK))
        });
        let (message, usage) = if for_sub_agent {
            let earlier = self.sub_agent_replies.fetch_add(1, Ordering::SeqCst);
            if self.sub_agents_hang && earlier > 0 {
                std::future::pending::<()>().await;
            }
            let message = if self.sub_agents_hang {
                let call = tool_call("look".into(), "fixture_look", "{}".into());
                Message::assistant_with_tool_calls(None, vec![call])
            } else {
                Message::assistant("counted")
            };
            let usage = UsageStats {
                prompt_tokens: 60_000,
                total_tokens: 60_000,
                ..UsageStats::default()
            };
            (message, Some(usage))
        } else {
            let turn = self.parent_replies.fetch_add(1, Ordering::SeqCst);
            let calls = (0..self.calls_per_reply)
                .map(|index| {
                    let arguments = serde_json::json!({ "task": TASK }).to_string();
                    tool_call(format!("call-{turn}-{index}"), "delegate_task", arguments)
                })
                .collect();
            (Message::assistant_with_tool_calls(None, calls), None)
        };
        Ok(LlmResponse {
            message,
            usage,
            model: "claude-haiku-5-5".into(),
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
        _extra_body: Option<&Value>,
    ) -> futures::stream::BoxStream<'static, Result<StreamChunk, AgentError>> {
        panic!("these runs do not stream")
    }
}

fn schemas() -> Vec<ToolSchema> {
    ["delegate_task", "fixture_look"]
        .map(|name| ToolSchema::new(name, "Fixture tool", JsonSchema::new("object")))
        .to_vec()
}

fn parent(
    provider: &Arc<DelegatingProvider>,
    home: &tempfile::TempDir,
    cap: f64,
    timeout: Duration,
) -> (AgentLoop, Arc<SubAgentOrchestrator>) {
    let mut tools = ToolRegistry::new();
    for schema in schemas() {
        tools.register(
            schema.name.clone(),
            schema,
            Arc::new(|_| Ok("looked".into())),
        );
    }
    let config = AgentConfig {
        model: "anthropic:claude-haiku-5-5".into(),
        session_id: Some("fixture".into()),
        hermes_home: Some(home.path().to_string_lossy().into_owned()),
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        max_cost_usd: Some(cap),
        max_concurrent_delegates: 3,
        max_turns: 6,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(config.clone(), Arc::new(tools), provider.clone())
        .with_session_budget_root(home.path().into());
    let orchestrator = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config: config,
        tool_registry: agent.tool_registry.clone(),
        llm_provider: provider.clone(),
        parent_credential_pool: None,
        parent_interrupt: agent.interrupt.clone(),
        hermes_home: home.path().into(),
        parent_session_id: Some("fixture".into()),
        timeout,
        background_delegation_callback: None,
        code_index: None,
    }));
    let agent = agent.with_sub_agent_orchestrator(orchestrator.clone());
    (agent, orchestrator)
}

fn tripped(result: &AgentResult) -> bool {
    let last = result.messages.last().and_then(|m| m.content.as_deref());
    last.is_some_and(|text| text.starts_with("Cost guard tripped"))
}

fn assert_usd(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
}

#[tokio::test]
async fn a_run_stops_once_its_sub_agents_have_spent_the_cap() {
    // One sub-agent in each of 2 replies, then 3 in one reply, of which the last is over the cap.
    for (calls_per_reply, parent_replies) in [(1, 2), (3, 1)] {
        let home = tempfile::tempdir().unwrap();
        let provider = Arc::new(DelegatingProvider {
            calls_per_reply,
            ..DelegatingProvider::default()
        });
        let (agent, _) = parent(&provider, &home, 0.01, Duration::from_secs(20));
        let result = agent
            .run(vec![Message::user("Delegate it.")], Some(schemas()))
            .await
            .unwrap();

        assert!(tripped(&result), "{:?}", result.messages.last());
        assert!(!result.finished_naturally);
        assert_eq!(provider.sub_agent_replies.load(Ordering::SeqCst), 2);
        assert_eq!(
            provider.parent_replies.load(Ordering::SeqCst),
            parent_replies
        );
        let answers = result
            .messages
            .iter()
            .filter(|message| message.role == MessageRole::Tool);
        assert_eq!(answers.count(), calls_per_reply * parent_replies);
        assert_usd(result.session_cost_usd.unwrap(), 0.012);
        let store = crate::SessionPersistence::new(home.path());
        assert_usd(store.session_spend_usd("fixture").unwrap(), 0.012);
    }
}

#[tokio::test]
async fn a_sub_agent_that_times_out_still_counts() {
    let home = tempfile::tempdir().unwrap();
    let provider = Arc::new(DelegatingProvider {
        calls_per_reply: 1,
        sub_agents_hang: true,
        ..DelegatingProvider::default()
    });
    let (agent, _) = parent(&provider, &home, 0.005, Duration::from_secs(2));
    let result = agent
        .run(vec![Message::user("Delegate it.")], Some(schemas()))
        .await
        .unwrap();
    assert!(tripped(&result));
    assert_usd(result.session_cost_usd.unwrap(), 0.006);
}

#[tokio::test]
async fn background_spend_counts_for_the_parent_and_for_other_sub_agents() {
    let home = tempfile::tempdir().unwrap();
    let provider = Arc::new(DelegatingProvider {
        calls_per_reply: 1,
        ..DelegatingProvider::default()
    });
    let (agent, orchestrator) = parent(&provider, &home, 0.01, Duration::from_secs(20));
    let background = SpendShare::new(orchestrator.spend());

    // A sub-agent that is under the cap by itself, but not with the other one.
    let mut sub_agent = agent.clone_with_tool_registry(agent.tool_registry.clone());
    sub_agent.session_budget_root = None;
    sub_agent.spend_share = Some(SpendShare::new(orchestrator.spend()));
    background.add(0.006, 0.006);
    let result = sub_agent
        .run(vec![Message::user(TASK)], Some(schemas()))
        .await
        .unwrap();
    assert_eq!(
        result.messages.last().unwrap().content.as_deref(),
        Some("Cost guard tripped: session spend $0.0120 exceeded max_cost_usd $0.0100. Stopping loop.")
    );

    // The parent is charged for both after its next reply, before it delegates again.
    let result = agent
        .run(vec![Message::user("Delegate it.")], Some(schemas()))
        .await
        .unwrap();
    assert!(tripped(&result));
    assert!(result.messages.iter().all(|m| m.role != MessageRole::Tool));
    assert_usd(result.session_cost_usd.unwrap(), 0.012);
}

#[tokio::test]
async fn spend_that_cannot_be_saved_still_counts_and_stops_the_next_request() {
    let home = tempfile::tempdir().unwrap();
    let provider = Arc::new(DelegatingProvider::default());
    let (agent, orchestrator) = parent(&provider, &home, 1.0, Duration::from_secs(20));
    let store = crate::SessionPersistence::new(home.path());
    assert_usd(store.session_spend_usd("fixture").unwrap(), 0.0);
    store.begin_budget_request("fixture").unwrap();
    store.charge_session("fixture", 0.0).unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_charge BEFORE UPDATE OF spent_usd ON sessions
            BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
        )
        .unwrap();

    SpendShare::new(orchestrator.spend()).add(0.25, 0.25);
    agent.charge_sub_agent_spend();
    assert_usd(agent.session_spent_usd(), 0.25);
    assert!(agent
        .run(vec![Message::user("Delegate it.")], Some(schemas()))
        .await
        .is_err());
    assert_eq!(provider.parent_replies.load(Ordering::SeqCst), 0);
}
