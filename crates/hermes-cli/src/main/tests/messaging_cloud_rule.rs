// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// A turn from a messaging platform. `mock` stands in for the cloud, on a port where nothing listens.
#[tokio::test]
async fn a_message_reaches_no_cloud_provider_when_the_rule_says_so() {
    if !crate::isolated_test_profile::enter(
        "tests::a_message_reaches_no_cloud_provider_when_the_rule_says_so",
    ) {
        return;
    }
    let ctx = GatewayRuntimeContext {
        platform: "telegram".into(),
        ..GatewayRuntimeContext::default()
    };
    let work = tempfile::tempdir().expect("another profile's home");
    std::fs::write(work.path().join("config.yaml"), "safety: {cloud_escalation: never}\n")
        .expect("its settings");
    let moved = GatewayRuntimeContext {
        home: Some(work.path().display().to_string()),
        ..ctx.clone()
    };
    for (rule, refused) in [("allow", false), ("never", true), ("sometimes", true)] {
        let config: hermes_config::GatewayConfig = serde_json::from_value(serde_json::json!({
            "model": "mock:main",
            "llm_providers": {"mock": {"base_url": "http://127.0.0.1:9", "api_key": "made-up"}},
            "safety": {"cloud_escalation": rule}
        }))
        .expect("settings");
        let agent = build_agent_for_gateway_context(&config, &moved, Arc::default());
        assert!(agent.config.cloud_escalation.is_never(), "{rule}: a chat moved by /profile");
        let reply = agent.run(vec![hermes_core::Message::user("hi")], None).await;
        assert!(format!("{reply:?}").contains("Cloud escalation blocked"), "{rule}: {reply:?}");
        let agent = build_agent_for_gateway_context(&config, &ctx, Arc::default());
        assert_eq!(agent.config.cloud_escalation.is_never(), refused, "{rule}: the loop's routes");
        let reply = agent.run(vec![hermes_core::Message::user("hi")], None).await;
        let text = format!("{reply:?}");
        assert_eq!(text.contains("Cloud escalation blocked"), refused, "{rule}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_passes_chat_text_to_the_model_as_written() {
    use hermes_core::Message;
    use serde_json::{json, Value};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    if !crate::isolated_test_profile::enter(
        "tests::gateway_passes_chat_text_to_the_model_as_written",
    ) {
        return;
    }
    let server = MockServer::start().await;
    let reply = "received @file:notes/one.txt";
    let done = json!({"role": "assistant", "content": reply});
    let read = json!({
        "role": "assistant", "content": null,
        "tool_calls": [{"id": "read-note", "type": "function", "function": {
            "name": "read_file", "arguments": json!({"path":"notes/one.txt"}).to_string()
        }}]
    });
    // The first chat has no tools. In the second the model asks to read the note.
    for (message, reason) in [(&done, "stop"), (&read, "tool_calls"), (&done, "stop")] {
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "model": "fixture", "choices": [{"index": 0, "finish_reason": reason,
                "message": message}]
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
    }
    let config: GatewayConfig = serde_json::from_value(json!({
        "model": "local-test:fixture", "platform_toolsets": {"telegram": ["file"]},
        "llm_providers": {"local-test": {"base_url": server.uri(), "api_key": "fixture",
            "discover_models": false, "models": {"fixture": {}}}}
    }))
    .expect("fixture settings");
    std::fs::create_dir("notes").expect("fixture folder");
    std::fs::write("notes/one.txt", "sample").expect("fixture note");
    let text = format!(
        "@file:notes/one.txt @folder:notes @diff @staged @git:1 @url:{}/article",
        server.uri()
    );
    // With tools, a URL also asks for a separate research turn. Request just the file.
    let note = "@file:notes/one.txt";
    let config = Arc::new(config);
    for (prompt, enabled) in [(text.as_str(), false), (note, true)] {
        let registry = Arc::new(ToolRegistry::new());
        let backend = build_terminal_backend(&config);
        if enabled {
            let store = Arc::new(FileSkillStore::new(hermes_config::skills_dir()));
            hermes_tools::register_builtin_tools(
                &registry,
                backend.clone(),
                Arc::new(SkillManager::new(store)),
            );
        }
        let (send, _) =
            build_gateway_message_handlers(config.clone(), registry, backend, make_gateway());
        let ctx = GatewayRuntimeContext {
            platform: "telegram".into(),
            ..Default::default()
        };
        let answer = send(vec![Message::user(prompt)], ctx)
            .await
            .expect("gateway turn");
        assert_eq!(answer, reply);
    }
    let requests = server.received_requests().await.expect("recorded requests");
    assert_eq!(requests.len(), 3);
    for (i, request) in requests.iter().enumerate() {
        let body: Value = request.body_json().expect("model request");
        let messages = body["messages"].as_array().expect("messages");
        let user = messages
            .iter()
            .rev()
            .find(|msg| msg["role"] == "user")
            .expect("user message");
        assert_eq!(user["content"], if i == 0 { text.as_str() } else { note });
        if i == 0 {
            assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
        } else if i == 1 {
            assert!(body["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .any(|tool| tool["function"]["name"] == "read_file"));
        } else {
            let result = messages
                .iter()
                .find(|msg| msg["role"] == "tool")
                .expect("tool result");
            assert!(result["content"].as_str().expect("note").contains("sample"));
        }
    }
}
