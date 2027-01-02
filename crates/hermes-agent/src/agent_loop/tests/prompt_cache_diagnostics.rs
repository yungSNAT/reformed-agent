// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn anthropic_write_reply(
    id: &str,
    path: &str,
    content: &str,
    stop: &str,
    streaming: bool,
) -> wiremock::ResponseTemplate {
    let input = serde_json::json!({"path": path, "content": content});
    if !streaming {
        return wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "msg_write", "type": "message", "role": "assistant", "model": "claude-test",
            "content": [{"type": "tool_use", "id": id, "name": "write_file", "input": input}],
            "stop_reason": stop, "usage": {"input_tokens": 10, "output_tokens": 5}
        }));
    }
    let event = |kind: &str, value: serde_json::Value| format!("event: {kind}\ndata: {value}\n\n");
    let body = event(
        "content_block_start",
        serde_json::json!({"index": 0, "content_block": {"type": "tool_use", "id": id, "name": "write_file", "input": {}}}),
    ) + &event(
        "content_block_delta",
        serde_json::json!({"index": 0, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
    ) + &event("content_block_stop", serde_json::json!({"index": 0}))
        + &event(
            "message_delta",
            serde_json::json!({"delta": {"stop_reason": stop}, "usage": {"output_tokens": 5}}),
        )
        + &event("message_stop", serde_json::json!({}));
    wiremock::ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

#[tokio::test]
async fn diagnostics_stay_in_tool_results_and_keep_the_prefix_append_only() {
    use wiremock::matchers::{method, path as path_matcher};
    use wiremock::{Mock, MockServer, Request};

    for streaming in [false, true] {
        let workspace = tempfile::tempdir().expect("workspace");
        let source = workspace.path().join("src").join("demo.rs");
        std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
        let path = source.to_string_lossy().to_string();
        let server = MockServer::start().await;
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let reply_path = path.clone();
        Mock::given(method("POST"))
            .and(path_matcher("/v1/messages"))
            .respond_with(move |_: &Request| {
                let index = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if index < 2 {
                    anthropic_write_reply(
                        &format!("tu_write_{index}"),
                        &reply_path,
                        "pub fn fixture() -> i32 { 1 }\n",
                        "tool_use",
                        streaming,
                    )
                } else {
                    anthropic_text_reply("done", "end_turn", streaming)
                }
            })
            .expect(3)
            .mount(&server)
            .await;
        let mut registry = ToolRegistry::new();
        registry.register(
            "write_file",
            ToolSchema::new("write_file", "write_file", JsonSchema::new("object")),
            Arc::new(move |args: Value| {
                let path = args["path"]
                    .as_str()
                    .ok_or_else(|| ToolError::ExecutionFailed("missing path".into()))?;
                let content = args["content"].as_str().unwrap_or_default();
                std::fs::write(path, content)
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok("written".to_string())
            }),
        );
        let mut config = AgentConfig {
            model: "anthropic:claude-test".to_string(),
            api_mode: ApiMode::AnthropicMessages,
            skip_memory: true,
            skip_context_files: true,
            stored_system_prompt: Some("Fixture conversation instructions.".to_owned()),
            ephemeral_system_prompt: Some("later ephemeral instruction".to_string()),
            prompt_caching: hermes_config::PromptCachingConfig {
                cache_ttl: hermes_config::PromptCacheTtl::FiveMinutes,
                ..Default::default()
            },
            ..AgentConfig::default()
        };
        let _home = isolate_route_learning_home(&mut config);
        let provider = Arc::new(
            crate::provider::AnthropicProvider::new("sk-ant-test")
                .with_model("claude-test")
                .with_base_url(server.uri()),
        );
        let mut agent = AgentLoop::new(config, Arc::new(registry), provider);
        agent.code_index = Some(Arc::new(Mutex::new(CodeIndex::default_for_workspace(
            workspace.path().to_path_buf(),
        ))));
        agent.lsp_context.enabled = true;
        agent.lsp_context.diagnostics_on_write = true;
        let mut user = Message::user("write the fixture");
        user.cache_control = Some(hermes_core::types::CacheControl {
            cache_type: hermes_core::types::CacheType::Ephemeral,
        });
        let messages = vec![
            Message::system("Stable instructions."),
            user,
            Message::system("<memory-context>synthetic recall</memory-context>"),
        ];
        let schema = ToolSchema::new("write_file", "write_file", JsonSchema::new("object"));
        let result = if streaming {
            agent
                .run_stream(messages, Some(vec![schema]), Some(Box::new(|_| {})))
                .await
        } else {
            agent.run(messages, Some(vec![schema])).await
        }
        .expect("tool loop finishes");
        assert!(result.finished_naturally);
        let requests: Vec<Value> = server
            .received_requests()
            .await
            .expect("recorded requests")
            .iter()
            .map(|request| serde_json::from_slice(&request.body).expect("request json"))
            .collect();
        assert_eq!(requests.len(), 3);
        for (index, body) in requests.iter().enumerate() {
            assert_eq!(body["system"], requests[0]["system"], "request {index}");
            assert!(!body["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .any(|message| message["role"] == "system"));
        }
        for pair in requests.windows(2) {
            let mut older = pair[0]["messages"].clone();
            let mut newer = pair[1]["messages"].clone();
            strip_cache_control(&mut older);
            strip_cache_control(&mut newer);
            let older = older.as_array().expect("messages");
            let newer = newer.as_array().expect("messages");
            assert_eq!(&newer[..older.len()], older, "streaming: {streaming}");
        }
        for body in &requests[1..] {
            let last = body["messages"]
                .as_array()
                .and_then(|items| items.last())
                .expect("last message");
            assert_eq!(last["content"][0]["type"], "tool_result");
            let content = last["content"][0]["content"]
                .as_str()
                .expect("tool result text");
            assert!(content.contains("## LSP Context Injection"), "{content}");
            assert!(content.contains("rust syntax: ok"), "{content}");
        }
        assert!(result.messages.iter().any(|message| {
            message.role == MessageRole::Tool
                && message
                    .content
                    .as_deref()
                    .is_some_and(|content| content.contains("## LSP Context Injection"))
        }));
        assert!(!result.messages.iter().any(|message| {
            message.role == MessageRole::System
                && message
                    .content
                    .as_deref()
                    .is_some_and(|content| content.contains("## LSP Context Injection"))
        }));
    }
}
