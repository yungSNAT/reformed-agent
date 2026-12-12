use futures::StreamExt;
use hermes_agent::provider::GenericProvider;
use hermes_core::{AgentError, JsonSchema, LlmProvider, Message, ToolSchema};
use serde_json::{json, Value};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn request(
    provider: &GenericProvider,
    extra: &Value,
    stream: bool,
) -> Result<String, AgentError> {
    let messages = [Message::user("Read the note")];
    let tools = [ToolSchema::new(
        "read_note",
        "Read",
        JsonSchema::new("object"),
    )];
    if stream {
        let mut events =
            provider.chat_completion_stream(&messages, &tools, Some(128), None, None, Some(extra));
        let mut answer = String::new();
        while let Some(event) = events.next().await {
            if let Some(text) = event?.delta.and_then(|delta| delta.content) {
                answer.push_str(&text);
            }
        }
        Ok(answer)
    } else {
        let reply = provider
            .chat_completion(&messages, &tools, Some(128), None, None, Some(extra))
            .await?;
        Ok(reply.message.content.unwrap_or_default())
    }
}

#[tokio::test]
async fn reasoning_rejection_retries_only_the_requested_effort() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../hermes-parity-tests/fixtures/reasoning_effort/chat_rejections.json"
    ))
    .unwrap();
    for case in fixture["cases"].as_array().unwrap() {
        let input = &case["input"];
        let body = |level: &Value| match input["field"].as_str().unwrap() {
            "reasoning_effort" => json!({"reasoning_effort":level}),
            "reasoning.effort" => json!({"reasoning":{"effort":level}}),
            field => panic!("unknown effort field {field}"),
        };
        let initial = body(&input["effort"]);
        let rejected = json!({"error": input["error"]});
        let replacement = body(&case["expected"]);
        for stream in [false, true] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/chat/completions"))
                .and(body_partial_json(initial.clone()))
                .respond_with(ResponseTemplate::new(400).set_body_json(rejected.clone()))
                .mount(&server)
                .await;
            let ok = if stream {
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string("data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\ndata: [DONE]\n\n")
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices":[{"message":{"role":"assistant","content":"done"},"finish_reason":"stop"}]
                }))
            };
            Mock::given(method("POST"))
                .and(path("/chat/completions"))
                .and(body_partial_json(replacement.clone()))
                .respond_with(ok)
                .mount(&server)
                .await;
            let url = if stream {
                server.uri().replacen("http:", "HTTP:", 1)
            } else {
                server.uri()
            };
            let provider =
                GenericProvider::new(url, "fixture", "local").with_provider_profile("custom");
            let result = request(&provider, &initial, stream).await;
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2, "{initial}, stream={stream}, {result:?}");
            assert_eq!(result.unwrap(), "done");
            let mut first: Value = serde_json::from_slice(&requests[0].body).unwrap();
            let next: Value = serde_json::from_slice(&requests[1].body).unwrap();
            first
                .as_object_mut()
                .unwrap()
                .extend(replacement.as_object().unwrap().clone());
            assert_eq!(next, first);
        }
    }
}

#[tokio::test]
async fn a_second_rejection_is_returned_without_another_downgrade() {
    for stream in [false, true] {
        let server = MockServer::start().await;
        for (effort, offered) in [("high", "medium"), ("medium", "low")] {
            Mock::given(method("POST"))
                .and(body_partial_json(json!({"reasoning_effort":effort})))
                .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                    "error":{"param":"reasoning_effort","code":"unsupported_value","supported":[offered]}
                })))
                .mount(&server)
                .await;
        }
        let provider = GenericProvider::new(server.uri(), "fixture", "local");
        let initial = json!({"reasoning_effort":"high"});
        let err = request(&provider, &initial, stream).await.unwrap_err();
        assert!(err.to_string().contains("low"), "{err}");
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn bounded_completions_keep_the_status_only_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "error":{"param":"reasoning_effort","code":"unsupported_value","supported":["low"]}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let provider =
        GenericProvider::new(server.uri(), "fixture", "local").with_completion_response_limit(256);
    let err = request(&provider, &json!({"reasoning_effort":"medium"}), false)
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::LlmApi(message) if message == "API error 400 Bad Request"));
}

#[tokio::test]
async fn no_retry_for_other_errors_or_ambiguous_effort() {
    let initial = json!({"reasoning_effort":"medium"});
    let error = json!({"param":"reasoning_effort","code":"unsupported_value","supported":["low"]});
    for (body, rejection, status) in [
        (initial.clone(), error.clone(), 429),
        (
            initial.clone(),
            json!({"param":"temperature","code":"unsupported_value","supported":["low"]}),
            400,
        ),
        (
            initial.clone(),
            json!({"message":"reasoning_effort values not supported: ['low']"}),
            400,
        ),
        (
            initial.clone(),
            json!({"message":"reasoning_effort 'high' is not supported by the chat template, supported levels: low"}),
            400,
        ),
        (
            initial.clone(),
            json!({"param":"reasoning_effort","code":"unsupported_value","supported":["none","high","low-latency"]}),
            400,
        ),
        (
            initial.clone(),
            json!({"param":"reasoning_effort","code":"unsupported_value","supported":["low","medium"]}),
            400,
        ),
        (json!({"reasoning_effort":"none"}), error.clone(), 400),
        (
            initial.clone(),
            json!({"param":"reasoning.effort","code":"unsupported_value","supported":["low"]}),
            400,
        ),
        (json!({"reasoning":{"effort":"medium"}}), error.clone(), 400),
        (
            json!({"reasoning":{"effort":"high","enabled":false}}),
            error.clone(),
            400,
        ),
        (
            json!({"reasoning_effort":"medium","enable_thinking":false}),
            error.clone(),
            400,
        ),
        (
            json!({"reasoning_effort":"medium","reasoning":{"effort":"high"}}),
            error.clone(),
            400,
        ),
        (
            json!({"reasoning_effort":"medium","provider_profile":"fireworks"}),
            error.clone(),
            400,
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"error":rejection})))
            .mount(&server)
            .await;
        let provider = GenericProvider::new(server.uri(), "fixture", "local");
        let err = request(&provider, &body, false).await.unwrap_err();
        assert!(err.to_string().contains(&status.to_string()), "{err}");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "{body}, {err}"
        );
    }
}
