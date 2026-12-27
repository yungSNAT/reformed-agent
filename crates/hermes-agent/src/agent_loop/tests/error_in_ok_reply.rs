/// The number of tools in each request to a provider that answers the first one with `error` in
/// a 200 reply and any other one normally.
async fn tools_sent_after_an_error_in_a_200_reply(error: Value) -> Vec<usize> {
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"error": error})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "fixture-model",
            "choices": [{
                "message": {"role": "assistant", "content": "Recovered"},
                "finish_reason": "stop"
            }]
        })))
        .mount(&server)
        .await;

    let provider = crate::provider::OpenRouterProvider::new("fixture-key")
        .with_base_url(server.uri())
        .with_model("fixture-model");
    let mut config = AgentConfig {
        model: "openrouter:fixture-model".into(),
        ..AgentConfig::default()
    };
    config.retry.base_delay_ms = 1;
    let _home = isolate_route_learning_home(&mut config);
    let agent = AgentLoop::new(config, Arc::new(ToolRegistry::new()), Arc::new(provider));
    let mut ctx = ContextManager::default_budget();
    ctx.add_message(Message::user("Edit the file"));
    let tool = ToolSchema::new("edit", "Edit a file", JsonSchema::new("object"));

    let reply = agent
        .call_llm_with_retry_inner(&ctx, &[tool], None, None)
        .await
        .expect("the second request is answered");
    assert_eq!(reply.message.content.as_deref(), Some("Recovered"));
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .map(|request| {
            let body: Value = request.body_json().unwrap();
            body["tools"].as_array().map_or(0, Vec::len)
        })
        .collect()
}

#[tokio::test]
async fn a_provider_failure_in_a_200_reply_is_retried_with_the_tools() {
    for code in [408, 429, 500, 502, 503, 504, 520, 522, 524, 529] {
        let error = json!({"code": code, "message": "Provider returned error"});
        let sent = tools_sent_after_an_error_in_a_200_reply(error).await;
        assert_eq!(sent, [1, 1], "{code}");
    }
}

#[tokio::test]
async fn a_tool_rejection_in_a_200_reply_is_still_retried_without_tools() {
    for error in [
        json!({"code": 400, "message": "Provider returned error"}),
        json!({"code": 404, "message": "No endpoints found that support tool use"}),
        json!({"message": "Provider returned error"}),
    ] {
        let sent = tools_sent_after_an_error_in_a_200_reply(error.clone()).await;
        assert_eq!(sent, [1, 0], "{error}");
    }
}
