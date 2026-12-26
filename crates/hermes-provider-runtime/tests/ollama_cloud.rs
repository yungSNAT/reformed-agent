// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `safety.cloud_escalation: never` and the models that Ollama runs on its own servers.

use hermes_config::{GatewayConfig, LlmProviderConfig};
use hermes_core::Message;
use hermes_provider_runtime::{
    build_provider_with_policy, verify_api_key, ApiKeyVerificationRequest,
    ApiKeyVerificationStatus, CloudEscalationPolicy,
};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const CLOUD_MODEL: &str = "gpt-oss:120b-cloud";

async fn ollama() -> MockServer {
    let server = MockServer::start().await;
    let reply = serde_json::json!({
        "model": "fixture",
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
    });
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn the_main_model_is_not_one_that_ollama_runs_in_its_cloud() {
    let server = ollama().await;
    let mut config = GatewayConfig::default();
    config.llm_providers.insert(
        "ollama".to_string(),
        LlmProviderConfig {
            base_url: Some(server.uri()),
            ..LlmProviderConfig::default()
        },
    );
    for (policy, model, refused) in [
        (CloudEscalationPolicy::Never, CLOUD_MODEL, true),
        (CloudEscalationPolicy::Never, "gpt-oss:120b", false),
        (CloudEscalationPolicy::Allow, CLOUD_MODEL, false),
    ] {
        let provider =
            build_provider_with_policy(&config, &format!("ollama:{model}"), None, policy);
        let reply = provider
            .chat_completion(&[Message::user("private")], &[], None, None, None, None)
            .await;
        let text = format!("{reply:?}");
        assert_eq!(reply.is_err(), refused, "{policy:?} {model}: {text}");
        assert_eq!(text.contains("cloud_escalation"), refused, "{text}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_key_check_asks_for_an_ollama_cloud_model_only_where_the_cloud_is_allowed() {
    let server = ollama().await;
    for (cloud_escalation, status, sent) in [
        (
            CloudEscalationPolicy::Never,
            ApiKeyVerificationStatus::BlockedByPolicy,
            0,
        ),
        (
            CloudEscalationPolicy::Allow,
            ApiKeyVerificationStatus::Valid,
            1,
        ),
    ] {
        let result = verify_api_key(&ApiKeyVerificationRequest {
            provider: "custom".to_string(),
            api_key: "made-up".to_string(),
            model: Some(CLOUD_MODEL.to_string()),
            base_url: Some(server.uri()),
            allow_custom_base_url: true,
            timeout_seconds: Some(5),
            cloud_escalation,
        })
        .await;
        assert_eq!(result.status, status, "{}", result.message);
        assert_eq!(server.received_requests().await.unwrap().len(), sent);
    }
}
