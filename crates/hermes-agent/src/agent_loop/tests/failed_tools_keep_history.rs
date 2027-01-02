// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Failed tool calls must not erase the work that succeeded before them.

use super::*;
use hermes_core::{FunctionCall, JsonSchema, ToolError};
use std::sync::atomic::AtomicUsize;

/// Writes once, then makes 3 calls that fail, then answers.
#[derive(Default)]
struct WritesThenFails(AtomicUsize);

#[async_trait::async_trait]
impl LlmProvider for WritesThenFails {
    async fn chat_completion(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        let calls = |names: &[&str]| {
            let calls = names.iter().enumerate().map(|(index, name)| ToolCall {
                id: format!("{name}-{index}"),
                function: FunctionCall {
                    name: (*name).into(),
                    arguments: serde_json::json!({ "record": index }).to_string(),
                },
                extra_content: None,
            });
            Message::assistant_with_tool_calls(None, calls.collect())
        };
        let message = match self.0.fetch_add(1, Ordering::SeqCst) {
            0 => calls(&["write_record"]),
            1 => calls(&["read_record"; 3]),
            _ => Message::assistant("The record is written. The other 3 do not exist."),
        };
        Ok(LlmResponse {
            message,
            usage: None,
            model: "fixture-model".into(),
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
        panic!("this run does not stream")
    }
}

#[tokio::test]
async fn three_failed_calls_leave_the_earlier_work_in_the_history() {
    let schema = |name: &str| ToolSchema::new(name, "Fixture tool", JsonSchema::new("object"));
    let mut tools = ToolRegistry::new();
    tools.register(
        "write_record",
        schema("write_record"),
        Arc::new(|_| Ok("written".into())),
    );
    tools.register(
        "read_record",
        schema("read_record"),
        Arc::new(|_| Err(ToolError::ExecutionFailed("no such record".into()))),
    );
    let config = AgentConfig {
        isolated: true,
        skip_memory: true,
        skip_context_files: true,
        ..AgentConfig::default()
    };
    let agent = AgentLoop::new(
        config,
        Arc::new(tools),
        Arc::new(WritesThenFails::default()),
    );
    let result = agent
        .run(vec![Message::user("Write one record, read three.")], None)
        .await
        .unwrap();

    let results: Vec<&str> = result
        .messages
        .iter()
        .filter(|message| message.role == MessageRole::Tool)
        .filter_map(|message| message.content.as_deref())
        .collect();
    assert_eq!(results.len(), 4, "{results:?}");
    assert!(results[0].contains("written"));
    assert!(results[1..].iter().all(|r| r.contains("no such record")));
    assert!(result.messages.iter().all(|message| !message
        .content
        .as_deref()
        .is_some_and(|text| text.contains("Auto-rollback"))));
}
