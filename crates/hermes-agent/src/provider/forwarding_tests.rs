// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
