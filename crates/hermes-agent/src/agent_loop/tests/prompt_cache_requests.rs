// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn anthropic_signed_thinking_reply() -> wiremock::ResponseTemplate {
    let event = |kind: &str, value: Value| format!("event: {kind}\ndata: {value}\n\n");
    let body: String = [
        (
            "content_block_start",
            serde_json::json!({"index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
        ),
        (
            "content_block_delta",
            serde_json::json!({"index": 0, "delta": {"type": "thinking_delta", "thinking": "plan"}}),
        ),
        (
            "content_block_delta",
            serde_json::json!({"index": 0, "delta": {"type": "signature_delta", "signature": "sig-1"}}),
        ),
        ("content_block_stop", serde_json::json!({"index": 0})),
        (
            "content_block_start",
            serde_json::json!({"index": 1, "content_block": {
                "type": "tool_use", "id": "toolu_1", "name": "alpha", "input": {}
            }}),
        ),
        (
            "content_block_delta",
            serde_json::json!({"index": 1, "delta": {"type": "input_json_delta", "partial_json": "{}"}}),
        ),
        ("content_block_stop", serde_json::json!({"index": 1})),
        (
            "message_delta",
            serde_json::json!({"delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 5}}),
        ),
        ("message_stop", serde_json::json!({})),
    ]
    .iter()
    .map(|(kind, value)| event(kind, value.clone()))
    .collect();
    wiremock::ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

#[tokio::test]
async fn streamed_anthropic_signed_thinking_is_kept_for_replay() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request};

    let server = MockServer::start().await;
    let counter = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(move |_: &Request| {
            if counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                anthropic_signed_thinking_reply()
            } else {
                anthropic_text_reply("done", "end_turn", true)
            }
        })
        .expect(2)
        .mount(&server)
        .await;
    let mut registry = ToolRegistry::new();
    registry.register(
        "alpha",
        ToolSchema::new("alpha", "alpha", JsonSchema::new("object")),
        Arc::new(|_| Ok("tool output".to_string())),
    );
    let mut config = AgentConfig {
        model: "anthropic:claude-test".to_string(),
        api_mode: ApiMode::AnthropicMessages,
        skip_memory: true,
        skip_context_files: true,
        code_index_enabled: false,
        ..AgentConfig::default()
    };
    let _home = isolate_route_learning_home(&mut config);
    let provider = Arc::new(
        crate::provider::AnthropicProvider::new("sk-ant-test")
            .with_model("claude-test")
            .with_base_url(server.uri()),
    );
    let agent = AgentLoop::new(config, Arc::new(registry), provider);
    let result = agent
        .run_stream(
            vec![Message::user("think then call")],
            None,
            Some(Box::new(|_| {})),
        )
        .await
        .expect("streamed turn");
    assert!(result.finished_naturally);
    let stored = result
        .messages
        .iter()
        .find(|message| {
            message.role == MessageRole::Assistant
                && message
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
        })
        .expect("assistant tool call");
    let blocks = stored
        .anthropic_content_blocks
        .as_ref()
        .expect("signed thinking blocks");
    assert!(
        blocks.iter().any(|block| block["type"] == "thinking"
            && block["thinking"] == "plan"
            && block["signature"] == "sig-1"),
        "{blocks:?}"
    );
    assert!(
        blocks
            .iter()
            .any(|block| block["type"] == "tool_use" && block["id"] == "toolu_1"),
        "{blocks:?}"
    );
    let requests: Vec<Value> = server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .map(|request| serde_json::from_slice(&request.body).expect("request json"))
        .collect();
    assert_eq!(requests.len(), 2);
    let replayed = requests[1]["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("replayed assistant");
    let replayed_blocks = replayed["content"].as_array().expect("content blocks");
    assert!(
        replayed_blocks
            .iter()
            .any(|block| block["type"] == "thinking" && block["signature"] == "sig-1"),
        "{replayed_blocks:?}"
    );
    assert!(
        replayed_blocks
            .iter()
            .any(|block| block["type"] == "tool_use" && block["id"] == "toolu_1"),
        "{replayed_blocks:?}"
    );
}

fn anthropic_usage_reply(
    index: usize,
    streaming: bool,
    cache_read: u64,
    cache_write: u64,
) -> wiremock::ResponseTemplate {
    let usage = serde_json::json!({
        "input_tokens": 10,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_write,
        "output_tokens": 5,
    });
    let event = |kind: &str, value: Value| format!("event: {kind}\ndata: {value}\n\n");
    if !streaming {
        let content = if index == 0 {
            serde_json::json!({"type": "tool_use", "id": "tu_usage", "name": "alpha", "input": {}})
        } else {
            serde_json::json!({"type": "text", "text": "done"})
        };
        let stop = if index == 0 { "tool_use" } else { "end_turn" };
        return wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": format!("msg_{index}"),
            "type": "message",
            "role": "assistant",
            "model": "claude-test",
            "content": [content],
            "stop_reason": stop,
            "usage": usage,
        }));
    }
    let blocks = if index == 0 {
        event(
            "content_block_start",
            serde_json::json!({"index": 0, "content_block": {
                "type": "tool_use", "id": "tu_usage", "name": "alpha", "input": {}
            }}),
        ) + &event(
            "content_block_delta",
            serde_json::json!({"index": 0, "delta": {"type": "input_json_delta", "partial_json": "{}"}}),
        )
    } else {
        event(
            "content_block_delta",
            serde_json::json!({"index": 0, "delta": {"type": "text_delta", "text": "done"}}),
        )
    };
    let stop = if index == 0 { "tool_use" } else { "end_turn" };
    let body = event(
        "message_start",
        serde_json::json!({"message": {"model": "claude-test", "usage": usage}}),
    ) + &blocks
        + &event(
            "message_delta",
            serde_json::json!({"delta": {"stop_reason": stop}, "usage": {"output_tokens": 5}}),
        )
        + &event("message_stop", serde_json::json!({}));
    wiremock::ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
}

#[tokio::test]
async fn cached_tokens_are_recorded_for_each_request_on_blocking_and_streaming_routes() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request};

    for streaming in [false, true] {
        let home = tempfile::tempdir().expect("home");
        let server = MockServer::start().await;
        let counter = std::sync::atomic::AtomicUsize::new(0);
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(move |_: &Request| {
                let index = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (read, write) = if index == 0 { (0, 90) } else { (90, 0) };
                anthropic_usage_reply(index, streaming, read, write)
            })
            .expect(2)
            .mount(&server)
            .await;
        let mut registry = ToolRegistry::new();
        registry.register(
            "alpha",
            ToolSchema::new("alpha", "alpha", JsonSchema::new("object")),
            Arc::new(|_| Ok("tool output".to_string())),
        );
        let session_id = format!("cache-usage-{streaming}");
        let config = AgentConfig {
            model: "anthropic:claude-test".to_string(),
            api_mode: ApiMode::AnthropicMessages,
            skip_memory: true,
            skip_context_files: true,
            code_index_enabled: false,
            session_id: Some(session_id.clone()),
            hermes_home: Some(home.path().to_string_lossy().to_string()),
            ..AgentConfig::default()
        };
        let provider = Arc::new(
            crate::provider::AnthropicProvider::new("sk-ant-test")
                .with_model("claude-test")
                .with_base_url(server.uri()),
        );
        let agent = AgentLoop::new(config, Arc::new(registry), provider);
        let messages = vec![Message::user("use alpha once")];
        let result = if streaming {
            agent
                .run_stream(messages, None, Some(Box::new(|_| {})))
                .await
        } else {
            agent.run(messages, None).await
        }
        .expect("tool loop finishes");
        assert!(result.finished_naturally);
        let rows = crate::SessionPersistence::new(home.path())
            .list_request_usage(&session_id, 10)
            .expect("request usage rows");
        assert_eq!(rows.len(), 2, "streaming: {streaming}: {rows:?}");
        for row in &rows {
            assert_eq!(row.provider, "anthropic");
            assert_eq!(row.model, "claude-test");
            assert_eq!(row.prompt_tokens, 100);
            assert_eq!(row.completion_tokens, 5);
        }
        assert_eq!(rows[0].cache_read_tokens, 90, "second request");
        assert_eq!(rows[0].cache_write_tokens, 0, "second request");
        assert_eq!(rows[1].cache_read_tokens, 0, "first request");
        assert_eq!(rows[1].cache_write_tokens, 90, "first request");
    }
}
