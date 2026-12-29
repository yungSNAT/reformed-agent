// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::redirect_test_helpers::{mount_redirect, send_completion};
use super::*;
use crate::providers_extra::{KimiProvider, MiniMaxProvider, NousProvider, QwenProvider};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const ROUTE: &str = "/chat/completions";

/// The 5 providers sharing `provider_options!` forward the base URL, the model, the timeout
/// and the transport policy to the inner provider: the mock only answers (with a redirect that
/// `NoRedirect` must refuse) for the forwarded model on the forwarded base URL.
#[tokio::test]
async fn shared_provider_options_reach_the_inner_provider() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(ROUTE))
        .and(body_string_contains("forwarded-model"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", "/v2/chat/completions"))
        .mount(&server)
        .await;
    mount_redirect(&server, "/v2/chat/completions", 200, String::new()).await;

    macro_rules! check {
        ($provider:expr) => {{
            let provider = $provider
                .with_base_url(server.uri())
                .with_model("forwarded-model")
                .with_optional_request_timeout_seconds(Some(30.0))
                .with_transport_policy(HttpTransportPolicy::NoRedirect)
                .unwrap();
            let err = send_completion(&provider, "hi").await.unwrap_err();
            assert!(err.to_string().contains("307"), "{err}");
        }};
    }
    check!(OpenAiProvider::new("k"));
    check!(QwenProvider::new("k"));
    check!(KimiProvider::new("k"));
    check!(MiniMaxProvider::new("k"));
    check!(NousProvider::new("k"));
}

#[test]
fn deepseeks_own_address_needs_no_profile() {
    let sent = |url| GenericProvider::new(url, "k", "m").wire_model(Some("deepseek-chat"), "k");
    assert_eq!(sent("https://api.deepseek.com/v1"), "deepseek-flash");
    assert_eq!(sent("https://relay.example/v1"), "deepseek-chat");
}

/// Turns pass the saved model name on every call, streamed or not.
#[tokio::test]
async fn deepseek_calls_replace_only_the_retired_names() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    for (profile, model, sent) in [
        ("deepseek", "deepseek-chat", "deepseek-flash"),
        ("deepseek", "deepseek-reasoner", "deepseek-flash"),
        ("deepseek", "Own-Model", "Own-Model"),
        ("openrouter", "deepseek-chat", "deepseek-chat"),
    ] {
        let provider =
            GenericProvider::new(server.uri(), "k", "built-model").with_provider_profile(profile);
        let messages = [Message::user("hi")];
        let call = provider.chat_completion(&messages, &[], None, None, Some(model), None);
        assert!(call.await.is_err());
        let mut stream =
            provider.chat_completion_stream(&messages, &[], None, None, Some(model), None);
        assert!(futures::StreamExt::next(&mut stream)
            .await
            .unwrap()
            .is_err());

        let requests = server.received_requests().await.unwrap();
        let models: Vec<_> = requests
            .iter()
            .map(|request| request.body_json::<Value>().unwrap()["model"].clone())
            .collect();
        assert_eq!(models, [sent, sent], "{profile} {model}");
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
    }
}

#[test]
fn tool_schema_follows_wire_model_override() {
    let provider = GenericProvider::new("http://127.0.0.1:8080/v1", "local-no-key", "local");
    let mut params = hermes_core::JsonSchema::new("object");
    params.properties.get_or_insert_default().insert(
        "q".to_string(),
        serde_json::json!({"type": "string", "nullable": true}),
    );
    let tools = [ToolSchema::new("search", "Search", params)];
    for (effective_model, sent, nullable) in [
        ("other", "kimi-k2.6", None),
        ("kimi-k2.6", "other", Some(Value::Bool(true))),
    ] {
        let body = provider.chat_request_body(ChatRequestParams {
            messages: &[Message::user("Search")],
            tools: &tools,
            max_tokens: None,
            temperature: None,
            effective_model,
            extra_body: Some(&serde_json::json!({"model": sent})),
            stream: false,
        });
        assert_eq!(body["model"], sent);
        let query = &body["tools"][0]["function"]["parameters"]["properties"]["q"];
        assert_eq!(query["type"], "string");
        assert_eq!(query.get("nullable"), nullable.as_ref());
    }
}

/// DeepSeek reasoning padding follows the model sent on the wire when `extra_body.model` overrides it.
#[tokio::test]
async fn deepseek_reasoning_padding_uses_wire_model_override() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let provider =
        GenericProvider::new(server.uri(), "k", "built-model").with_provider_profile("deepseek");
    let mut empty = Message::assistant("empty reasoning");
    empty.reasoning_content = Some(String::new());
    let messages = [Message::assistant("prior reply"), empty];
    for (effective, override_model, expects_padding) in [
        ("deepseek-v3.2", "deepseek-flash", true),
        ("deepseek-flash", "deepseek-v3.2", false),
    ] {
        let extra = serde_json::json!({ "model": override_model });
        let _ = provider
            .chat_completion(&messages, &[], None, None, Some(effective), Some(&extra))
            .await;
        let requests = server.received_requests().await.unwrap();
        let body: Value = requests.last().unwrap().body_json().unwrap();
        assert_eq!(body["model"], override_model);
        assert_eq!(
            body.get("thinking"),
            expects_padding.then_some(&serde_json::json!({ "type": "enabled" }))
        );
        let sent = body["messages"].as_array().unwrap();
        assert_eq!(sent.len(), messages.len());
        for message in sent {
            assert_eq!(
                message.get("reasoning_content").and_then(Value::as_str),
                expects_padding.then_some(" "),
                "{effective} -> {override_model}: {body}"
            );
        }
        server.reset().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
    }
}
