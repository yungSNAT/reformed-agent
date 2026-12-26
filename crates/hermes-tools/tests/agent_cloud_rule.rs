// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! An agent whose own rule forbids the cloud, such as one of a chat that was moved to a stricter
//! profile, forbids it to the tools it calls too, although the settings of this process allow it.
//! One test, as it sets the environment of this process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::stream::BoxStream;
use hermes_agent::agent_loop::ToolRegistry as AgentToolRegistry;
use hermes_agent::local_policy::CloudEscalationPolicy;
use hermes_agent::{AgentConfig, AgentLoop};
use hermes_core::{
    AgentError, FunctionCall, LlmProvider, LlmResponse, Message, StreamChunk, ToolCall,
    ToolHandler, ToolSchema,
};
use hermes_tools::registry::ToolRegistry;
use hermes_tools::MixtureOfAgentsHandler;
use serde_json::{json, Value};

const TOOL: &str = "mixture_of_agents";

/// Calls the tool once, with a service off this computer that leads nowhere, then stops.
#[derive(Default)]
struct OneCall(AtomicBool);

#[async_trait::async_trait]
impl LlmProvider for OneCall {
    async fn chat_completion(
        &self,
        _: &[Message],
        _: &[ToolSchema],
        _: Option<u32>,
        _: Option<f64>,
        _: Option<&str>,
        _: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let params = json!({
            "prompt": "private", "max_retries": 1,
            "timeout_secs": 1,
        });
        let call = ToolCall {
            id: "call".into(),
            function: FunctionCall {
                name: TOOL.into(),
                arguments: params.to_string(),
            },
            extra_content: None,
        };
        let message = if self.0.swap(true, Ordering::SeqCst) {
            Message::assistant("done")
        } else {
            Message::assistant_with_tool_calls(None, vec![call])
        };
        Ok(LlmResponse {
            message,
            usage: None,
            model: "mock:model".into(),
            finish_reason: None,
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
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        Box::pin(futures::stream::empty())
    }
}

/// What the tool tells an agent whose rule is `cloud_escalation`.
async fn answer(cloud_escalation: CloudEscalationPolicy) -> String {
    let tools = ToolRegistry::new();
    let schema = MixtureOfAgentsHandler.schema();
    tools.register(
        TOOL,
        "reasoning",
        schema.clone(),
        Arc::new(MixtureOfAgentsHandler),
        Arc::new(|| true),
        vec![],
        true,
        "",
        "",
        None,
    );
    let mut agent_tools = AgentToolRegistry::new();
    agent_tools.register(
        TOOL,
        schema,
        Arc::new(move |params| Ok(tools.dispatch(TOOL, params))),
    );
    let config = AgentConfig {
        max_turns: 3,
        cloud_escalation,
        ..AgentConfig::default()
    };
    let result = AgentLoop::new(config, Arc::new(agent_tools), Arc::new(OneCall::default()))
        .run(vec![Message::user("ask several models")], None)
        .await
        .unwrap();
    let told = |message: &Message| message.tool_call_id.is_some();
    let answer = result.messages.into_iter().find(told).unwrap();
    answer.content.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rule_of_the_agent_reaches_the_tools_it_calls() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("HERMES_MOA_API_KEY", "fixture");
    std::env::set_var("HERMES_MOA_BASE_URL", "http://192.0.2.1:9");
    for key in ["HERMES_CLOUD_ESCALATION", "HERMES_MANAGED_DIR"] {
        std::env::remove_var(key);
    }

    let refused = answer(CloudEscalationPolicy::Never).await;
    assert!(refused.contains("nothing was sent"), "{refused}");
    let tried = answer(CloudEscalationPolicy::Allow).await;
    assert!(tried.contains("Insufficient successful"), "{tried}");
}
