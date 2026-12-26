// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::redirect_test_helpers::send_completion;
use super::*;
use crate::api_bridge::CodexProvider;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A provider's error that repeats the request's key, whole or cut off inside it, names it
/// neither in a completion's error nor in a stream's.
#[tokio::test]
async fn provider_errors_mask_the_key_the_request_sent() {
    let key = "made-up-plover-5150";
    for (body, masked) in [
        (format!("Bad key {key} here"), "Bad key *** here"),
        ("Bad key made-up-plover-5".to_string(), "Bad key ***"),
    ] {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(400).set_body_string(body))
            .mount(&server)
            .await;
        let providers: [Box<dyn LlmProvider>; 4] = [
            Box::new(GenericProvider::new(server.uri(), key, "model")),
            Box::new(AnthropicProvider::new(key).with_base_url(server.uri())),
            Box::new(CodexProvider::new(key).with_base_url(server.uri())),
            Box::new(OpenRouterProvider::new(key).with_base_url(server.uri())),
        ];
        let expected = format!("LLM API error: API error 400 Bad Request: {masked}");
        for provider in providers {
            let err = send_completion(provider.as_ref(), "hi").await.unwrap_err();
            assert_eq!(err.to_string(), expected);
            let first = provider
                .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
                .next()
                .await;
            assert_eq!(first.unwrap().unwrap_err().to_string(), expected);
        }
    }
}

/// So does an error that arrives in a successful reply.
#[tokio::test]
async fn an_error_in_a_successful_reply_masks_the_key_the_request_sent() {
    let key = "made-up-plover-5150";
    let server = MockServer::start().await;
    let body = serde_json::json!({"error": {"message": format!("Bad key {key} here")}});
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let generic = GenericProvider::new(server.uri(), key, "model");
    let providers: [Box<dyn LlmProvider>; 3] = [
        Box::new(generic.clone().with_completion_response_limit(4096)),
        Box::new(generic),
        Box::new(OpenRouterProvider::new(key).with_base_url(server.uri())),
    ];
    for provider in providers {
        let err = send_completion(provider.as_ref(), "hi").await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "LLM API error: No choices in response (error=Bad key *** here)"
        );
    }
}

#[tokio::test]
async fn codex_stream_response_failed_masks_the_key_the_request_sent() {
    let key = "made-up-plover-5150";
    let server = MockServer::start().await;
    let body = format!(
        "event: response.failed\n\
         data: {{\"type\":\"response.failed\",\"response\":{{\"error\":{{\"message\":\"Bad key {key} here\"}}}}}}\n\n"
    );
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    let provider = CodexProvider::new(key).with_base_url(server.uri());
    let err = provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .next()
        .await
        .unwrap()
        .unwrap_err()
        .to_string();
    assert!(err.contains("response failed:"), "{err}");
    assert!(err.contains("***"), "{err}");
    assert!(!err.contains(key), "{err}");
}
