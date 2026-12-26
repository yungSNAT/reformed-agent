// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Under a local-only transport, a model that Ollama would run on its own servers is never asked.

use super::redirect_test_helpers::{mount_any_ok, openai_ok_body};
use super::*;
use wiremock::MockServer;

/// Names that Ollama documents, lists or reads as its own cloud's.
const CLOUD: [&str; 5] = [
    "gemma4:cloud",
    "gpt-oss:120b-cloud",
    "library/gemma4:31b-Cloud",
    "gemma4:CLOUD ",
    "ollama:gpt-oss:20b-cloud",
];
const LOCAL: [&str; 6] = [
    "gemma4",
    "gemma4:31b",
    "cloud:7b",
    "my-cloud",
    "cloud-coder:7b-cloudy",
    "localhost:5000/team/my-cloud",
];

async fn ask(
    provider: &dyn LlmProvider,
    model: Option<&str>,
    extra: Option<&Value>,
) -> Result<(), String> {
    let messages = [Message::user("private")];
    let reply = provider
        .chat_completion(&messages, &[], None, None, model, extra)
        .await
        .map(|_| ());
    let first = provider
        .chat_completion_stream(&messages, &[], None, None, model, extra)
        .next()
        .await;
    if reply.is_err() {
        assert!(matches!(first, Some(Err(_))), "the stream was not refused");
    }
    reply.map_err(|err| err.to_string())
}

/// Both providers at `url`, with `model` as the one they were built for.
fn providers(url: &str, model: &str, policy: HttpTransportPolicy) -> [Box<dyn LlmProvider>; 2] {
    [
        Box::new(
            GenericProvider::new(url, "local-no-key", model)
                .with_transport_policy(policy)
                .unwrap(),
        ),
        Box::new(
            AnthropicProvider::new("local-no-key")
                .with_model(model)
                .with_base_url(url)
                .with_transport_policy(policy)
                .unwrap(),
        ),
    ]
}

#[tokio::test]
async fn a_local_only_transport_refuses_a_model_that_ollama_runs_in_its_cloud() {
    let server = MockServer::start().await;
    mount_any_ok(&server, openai_ok_body()).await;
    for name in CLOUD {
        let extra = serde_json::json!({ "model": name });
        for (built, asked, extra) in [
            (name, None, None),
            ("gemma4", Some(name), None),
            ("gemma4", None, Some(&extra)),
        ] {
            for provider in providers(&server.uri(), built, HttpTransportPolicy::LocalOnly) {
                let err = ask(provider.as_ref(), asked, extra).await.unwrap_err();
                assert!(err.contains("Ollama runs this model in its cloud"), "{err}");
                assert!(err.contains(name.trim()), "{err}");
            }
        }
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 0);
}

#[tokio::test]
async fn a_local_model_and_a_profile_that_allows_the_cloud_are_not_refused() {
    let server = MockServer::start().await;
    mount_any_ok(&server, openai_ok_body()).await;
    let local = LOCAL.map(|name| (name, HttpTransportPolicy::LocalOnly));
    let allowed = CLOUD.map(|name| (name, HttpTransportPolicy::SameOriginRedirect));
    for (name, policy) in local.into_iter().chain(allowed) {
        let sent = server.received_requests().await.unwrap().len();
        for provider in providers(&server.uri(), name, policy) {
            let reply = ask(provider.as_ref(), None, None).await;
            assert!(
                !format!("{reply:?}").contains("Ollama"),
                "{name}: {reply:?}"
            );
        }
        let now = server.received_requests().await.unwrap().len();
        assert_eq!(now - sent, 4, "{name}");
    }
}
