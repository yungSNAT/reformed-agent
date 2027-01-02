// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A server with a small window refuses the reply limit that a profile adds by itself.

use super::redirect_test_helpers::{openai_ok_body, openai_sse_body, poll_stream_text};
use super::*;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const TOO_LARGE: &str = "max_tokens is too large";

/// Answers only requests that leave the limit to the server; `refusal` answers the others.
async fn strict_server(refusal: u16, reason: &'static str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(move |request: &Request| {
            let body: Value = request.body_json().unwrap();
            if body.get("max_tokens").is_some() {
                ResponseTemplate::new(refusal).set_body_string(reason)
            } else if body.get("stream").is_some() {
                ResponseTemplate::new(200).set_body_raw(openai_sse_body(), "text/event-stream")
            } else {
                ResponseTemplate::new(200).set_body_json(openai_ok_body())
            }
        })
        .mount(&server)
        .await;
    server
}

fn vllm(server: &MockServer) -> GenericProvider {
    GenericProvider::new(server.uri(), "key", "fixture-model").with_provider_profile("vllm")
}

async fn complete(
    provider: &GenericProvider,
    max_tokens: Option<u32>,
    extra_body: Option<&Value>,
) -> Result<LlmResponse, AgentError> {
    let messages = [Message::user("hello")];
    provider
        .chat_completion(&messages, &[], max_tokens, None, None, extra_body)
        .await
}

/// The limit in each request the server got.
async fn limits(server: &MockServer) -> Vec<Option<u64>> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .map(|request| {
            let body: Value = request.body_json().unwrap();
            body.get("max_tokens").and_then(Value::as_u64)
        })
        .collect()
}

#[tokio::test]
async fn a_refused_default_limit_is_left_to_the_server_from_then_on() {
    for refusal in [400, 422] {
        let server = strict_server(refusal, TOO_LARGE).await;
        let provider = vllm(&server);
        let reply = complete(&provider, None, None).await.unwrap();
        assert_eq!(reply.message.content.as_deref(), Some("ok"));
        let text = poll_stream_text(&provider, "hello").await.unwrap();
        assert_eq!(text, "stream-ok");
        assert_eq!(limits(&server).await, [Some(65_536), None, None]);
    }

    let server = strict_server(400, TOO_LARGE).await;
    let text = poll_stream_text(&vllm(&server), "hello").await.unwrap();
    assert_eq!(text, "stream-ok");
    assert_eq!(limits(&server).await, [Some(65_536), None]);
}

#[tokio::test]
async fn a_limit_the_user_set_is_never_dropped() {
    let server = strict_server(400, TOO_LARGE).await;
    let provider = vllm(&server);
    complete(&provider, None, None).await.unwrap();
    let error = complete(&provider, Some(4_000), None).await.unwrap_err();
    assert!(error.to_string().contains(TOO_LARGE));
    let extra = serde_json::json!({ "max_tokens": 5_000 });
    assert!(complete(&provider, None, Some(&extra)).await.is_err());
    assert_eq!(
        limits(&server).await,
        [Some(65_536), None, Some(4_000), Some(5_000)]
    );
}

#[tokio::test]
async fn other_failures_keep_the_default_limit() {
    let server = strict_server(500, TOO_LARGE).await;
    let provider = vllm(&server);
    assert!(complete(&provider, None, None).await.is_err());
    assert_eq!(limits(&server).await, [Some(65_536)]);

    // A request that is refused for another reason is not sent again, and its error is kept.
    let server = strict_server(400, "no such model for fixture-key-0123456789").await;
    let provider = GenericProvider::new(server.uri(), "fixture-key-0123456789", "fixture-model")
        .with_provider_profile("vllm");
    let bounded = provider.clone().with_completion_response_limit(4_096);
    for (provider, expected) in [
        (provider, "API error 400 Bad Request: no such model for ***"),
        (bounded, "API error 400 Bad Request"),
    ] {
        let error = complete(&provider, None, None).await.unwrap_err();
        assert!(error.to_string().ends_with(expected), "{error}");
    }
    assert_eq!(limits(&server).await, [Some(65_536), Some(65_536)]);
}

#[tokio::test]
async fn a_refusal_that_names_the_context_drops_the_limit() {
    let server = strict_server(400, "Context size exceeded").await;
    complete(&vllm(&server), None, None).await.unwrap();
    assert_eq!(limits(&server).await, [Some(65_536), None]);
}

#[tokio::test]
async fn a_window_that_can_take_the_limit_gets_it_again() {
    for (reason, second_request) in [
        ("maximum context length is 65536 tokens", vec![None]),
        (
            "maximum context length is 65537 tokens",
            vec![Some(65_536), None],
        ),
    ] {
        let server = strict_server(400, reason).await;
        let provider = vllm(&server);
        for _ in 0..2 {
            complete(&provider, None, None).await.unwrap();
        }
        let expected = [vec![Some(65_536), None], second_request].concat();
        assert_eq!(limits(&server).await, expected, "{reason}");
    }
}

#[tokio::test]
async fn a_hosted_service_keeps_its_default_limit() {
    let server = strict_server(400, TOO_LARGE).await;
    let provider = vllm(&server).with_provider_profile("nvidia");
    assert!(complete(&provider, None, None).await.is_err());
    assert_eq!(limits(&server).await, [Some(16_384)]);
}
