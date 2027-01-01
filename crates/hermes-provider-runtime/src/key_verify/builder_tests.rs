// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use futures::StreamExt;
use hermes_agent::provider::{GenericProvider, HttpTransportPolicy};
use hermes_config::{GatewayConfig, LlmProviderConfig};
use hermes_core::{AgentError, LlmProvider, Message};
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::builder::build_explicit_api_key_provider;
use super::{
    verification_error_result, verify_api_key, verify_built_provider, verify_transport_policy,
    ApiKeyVerificationRequest, ApiKeyVerificationStatus,
};
use crate::local_policy::{sanitize_url_for_diagnostic, CloudEscalationPolicy};
use crate::{build_provider_with_policy, finish_local_provider};

const MINIMAX_KEY: &str = "mm-fixture-key";

#[test]
fn luna_default_probe_keeps_explicit_models() {
    assert_eq!(super::resolve_probe_model("openai", None), "gpt-6-luna");
    assert_eq!(
        super::resolve_probe_model("openrouter", None),
        "openai/gpt-6-luna"
    );
    assert_eq!(
        super::resolve_probe_model("openai", Some(" gpt-4o ")),
        "gpt-4o"
    );
}

#[test]
fn build_explicit_api_key_provider_covers_all_supported_adapters() {
    let custom_url = Some("http://127.0.0.1:18080/v1".to_string());
    let custom_cloud_url = Some("https://api.example.test/v1".to_string());
    let providers_with_optional_url = [
        "openai",
        "anthropic",
        "openrouter",
        "qwen",
        "qwen-oauth",
        "kimi",
        "moonshot",
        "minimax",
        "gemini",
        "stepfun",
        "nous",
        "nous-api",
        "copilot",
    ];
    for provider in providers_with_optional_url {
        let p_default = build_explicit_api_key_provider(
            provider,
            "sk-builder-test",
            "test-model",
            None,
            10,
            HttpTransportPolicy::NoRedirect,
        );
        assert!(p_default.is_ok(), "{provider} default url failed");

        let p_custom_cloud = build_explicit_api_key_provider(
            provider,
            "sk-builder-test",
            "test-model",
            custom_cloud_url.clone(),
            10,
            HttpTransportPolicy::NoRedirect,
        );
        assert!(p_custom_cloud.is_ok(), "{provider} custom cloud url failed");

        let p_custom = build_explicit_api_key_provider(
            provider,
            "sk-builder-test",
            "test-model",
            custom_url.clone(),
            10,
            HttpTransportPolicy::LocalOnly,
        );
        assert!(p_custom.is_ok(), "{provider} custom url failed");
    }

    // Fallback generic adapter requires an explicit base_url.
    let err = build_explicit_api_key_provider(
        "custom-unknown",
        "sk-builder-test",
        "test-model",
        None,
        10,
        HttpTransportPolicy::NoRedirect,
    );
    assert!(err.is_err());

    let ok_custom_cloud = build_explicit_api_key_provider(
        "custom-unknown",
        "sk-builder-test",
        "test-model",
        custom_cloud_url,
        10,
        HttpTransportPolicy::NoRedirect,
    );
    assert!(ok_custom_cloud.is_ok());

    let ok_custom = build_explicit_api_key_provider(
        "custom-unknown",
        "sk-builder-test",
        "test-model",
        custom_url,
        10,
        HttpTransportPolicy::LocalOnly,
    );
    assert!(ok_custom.is_ok());
}

#[tokio::test]
async fn copilot_key_test_at_a_remote_address_uses_the_responses_api() {
    let server = MockServer::start().await;
    let built = build_explicit_api_key_provider(
        "copilot",
        "sk-builder-test",
        "gpt-5.1",
        Some(server.uri()),
        5,
        HttpTransportPolicy::NoRedirect,
    )
    .unwrap();
    let reply = built
        .chat_completion(&[Message::user("ping")], &[], None, None, None, None)
        .await;
    assert!(reply.is_err(), "the server has no reply to give");
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests[0].url.path(), "/responses");
}

#[tokio::test]
async fn verify_built_provider_maps_builder_error_and_redacts_secret() {
    let secret = "sk-unknown-provider-secret-987";
    let res = verify_built_provider(
        Err(AgentError::Config(format!(
            "transport init failed for {secret}"
        ))),
        "openai".to_string(),
        "gpt-4o-mini".to_string(),
        secret,
        2,
    )
    .await;
    assert_eq!(res.status, ApiKeyVerificationStatus::BlockedByPolicy);
    assert!(!res.message.contains(secret));
}

#[test]
fn sanitize_url_for_diagnostic_rejects_hostless_file_localhost_url() {
    assert_eq!(
        sanitize_url_for_diagnostic("file://localhost/etc/passwd"),
        "<invalid-url>"
    );
}

#[test]
fn verify_transport_policy_and_error_result_helpers_work() {
    assert_eq!(
        verify_transport_policy(
            CloudEscalationPolicy::Allow,
            Some("https://api.openai.com/v1")
        ),
        HttpTransportPolicy::NoRedirect
    );
    assert_eq!(
        verify_transport_policy(
            CloudEscalationPolicy::Allow,
            Some("http://127.0.0.1:11434/v1")
        ),
        HttpTransportPolicy::Loopback
    );
    assert_eq!(
        verify_transport_policy(CloudEscalationPolicy::Never, None),
        HttpTransportPolicy::LocalOnly
    );

    let secret = "sk-secret-err-999";
    let res = verification_error_result(
        "openai".to_string(),
        "gpt-4o-mini".to_string(),
        secret,
        &AgentError::Config(format!("transport init failed for {secret}")),
    );
    assert_eq!(res.status, ApiKeyVerificationStatus::BlockedByPolicy);
    assert!(!res.message.contains(secret));
}

#[tokio::test]
async fn finish_local_provider_maps_err_to_blocked_provider() {
    let provider = finish_local_provider::<GenericProvider>(
        Err(AgentError::Config("simulated transport failure".into())),
        "local-model".to_string(),
    );
    let err = provider
        .chat_completion(&[], &[], None, None, None, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("simulated transport failure"));
}

/// Answers both MiniMax formats, each only at its own path.
async fn minimax_server() -> MockServer {
    let server = MockServer::start().await;
    for (route, reply, events) in [
        (
            "/anthropic/v1/messages",
            json!({
                "role": "assistant",
                "model": "MiniMax-M3",
                "content": [{"type": "text", "text": "pong"}],
                "stop_reason": "end_turn"
            }),
            concat!(
                "event: content_block_delta\n",
                "data: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pong\"}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            ),
        ),
        (
            "/v1/chat/completions",
            json!({"choices": [{
                "message": {"role": "assistant", "content": "pong"},
                "finish_reason": "stop"
            }]}),
            concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pong\"}}]}\n\n",
                "data: [DONE]\n\n"
            ),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .and(body_partial_json(json!({"stream": true})))
            .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .with_priority(2)
            .mount(&server)
            .await;
    }
    server
}

fn minimax_key_test(provider: &str, base_url: Option<String>) -> ApiKeyVerificationRequest {
    ApiKeyVerificationRequest {
        provider: provider.to_string(),
        api_key: MINIMAX_KEY.to_string(),
        model: Some("MiniMax-M3".to_string()),
        base_url,
        allow_custom_base_url: true,
        timeout_seconds: Some(5),
        cloud_escalation: CloudEscalationPolicy::Never,
    }
}

async fn assert_chats_and_streams(provider: &dyn LlmProvider) {
    let messages = [Message::user("ping")];
    let reply = provider
        .chat_completion(&messages, &[], None, None, None, None)
        .await
        .unwrap();
    assert_eq!(reply.message.content.as_deref(), Some("pong"));
    let streamed: String = provider
        .chat_completion_stream(&messages, &[], None, None, None, None)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .filter_map(|chunk| chunk.unwrap().delta?.content)
        .collect();
    assert_eq!(streamed, "pong");
}

/// Chats, streams and tests the key at `<server><saved>`, and checks that
/// every request went to `route` with the key as a bearer token.
async fn assert_minimax_requests(saved: &str, route: &str) {
    for provider in [
        "minimax",
        "mini-max",
        "minimax-cn",
        "minimax_cn",
        "minimax-china",
        "minimax-oauth",
        "minimax_oauth",
    ] {
        let server = minimax_server().await;
        let address = format!("{}{saved}", server.uri());
        let mut config = GatewayConfig::default();
        config.llm_providers.insert(
            provider.to_string(),
            LlmProviderConfig {
                api_key: Some(MINIMAX_KEY.to_string()),
                base_url: Some(address.clone()),
                ..Default::default()
            },
        );
        for policy in [CloudEscalationPolicy::Allow, CloudEscalationPolicy::Never] {
            let model = format!("{provider}:MiniMax-M3");
            let built = build_provider_with_policy(&config, &model, None, policy);
            assert_chats_and_streams(built.as_ref()).await;
        }

        let result = verify_api_key(&minimax_key_test(provider, Some(address.clone()))).await;
        assert_eq!(result.status, ApiKeyVerificationStatus::Valid, "{provider}");
        // A key test at a remote address uses this transport instead.
        let built = build_explicit_api_key_provider(
            "minimax",
            MINIMAX_KEY,
            "MiniMax-M3",
            Some(address),
            5,
            HttpTransportPolicy::NoRedirect,
        )
        .unwrap();
        assert_chats_and_streams(built.as_ref()).await;

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 7);
        for request in requests {
            assert_eq!(request.url.path(), route, "{provider}");
            assert_eq!(
                request.headers["authorization"],
                format!("Bearer {MINIMAX_KEY}").as_str()
            );
            assert!(!request.headers.contains_key("x-api-key"));
        }
    }
}

#[tokio::test]
async fn minimax_at_a_saved_anthropic_address_sends_messages_requests() {
    for saved in ["/anthropic", "/anthropic/v1", "/anthropic/v1/"] {
        assert_minimax_requests(saved, "/anthropic/v1/messages").await;
    }
}

#[tokio::test]
async fn minimax_at_a_saved_v1_address_keeps_chat_completions() {
    assert_minimax_requests("/v1", "/v1/chat/completions").await;
}

#[tokio::test]
async fn minimax_key_test_without_an_address_uses_the_documented_host() {
    // The local-only policy names the address and sends nothing.
    for (provider, host) in [
        ("minimax", "'https://api.minimax.io'"),
        ("minimax-cn", "'https://api.minimaxi.com'"),
        ("minimax-oauth", "'https://api.minimax.io'"),
    ] {
        let result = verify_api_key(&minimax_key_test(provider, None)).await;
        assert_eq!(result.status, ApiKeyVerificationStatus::BlockedByPolicy);
        assert!(result.message.contains(host), "{provider}");
    }
}

#[tokio::test]
async fn default_url_path_case_requires_custom_opt_in() {
    let result = verify_api_key(&ApiKeyVerificationRequest {
        provider: "qwen".to_string(),
        api_key: "sk-test".to_string(),
        model: Some("qwen-test".to_string()),
        base_url: Some("https://dashscope-intl.aliyuncs.com/compatible-mode/V1".to_string()),
        allow_custom_base_url: false,
        timeout_seconds: Some(1),
        cloud_escalation: CloudEscalationPolicy::Never,
    })
    .await;

    assert_eq!(result.status, ApiKeyVerificationStatus::InvalidInput);
    assert!(result
        .message
        .contains("Custom base_url requires explicit opt-in"));
}

#[tokio::test]
async fn verification_rejects_control_characters_in_the_endpoint() {
    let mut request = ApiKeyVerificationRequest {
        provider: "qwen".to_string(),
        api_key: "test-only".to_string(),
        model: None,
        base_url: Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1\0".to_string()),
        allow_custom_base_url: false,
        timeout_seconds: Some(1),
        cloud_escalation: CloudEscalationPolicy::Never,
    };

    for allow_custom in [false, true] {
        request.allow_custom_base_url = allow_custom;
        let result = verify_api_key(&request).await;
        assert_eq!(result.status, ApiKeyVerificationStatus::InvalidInput);
        assert!(result
            .message
            .contains("Rejected unsafe verification endpoint"));
    }
}

#[test]
fn default_endpoint_comparison_uses_url_component_semantics() {
    let default = "https://dashscope-intl.aliyuncs.com/compatible-mode/v1";
    assert!(!super::is_default_endpoint("invalid", default));
    assert!(!super::is_default_endpoint(default, "invalid"));
    assert!(super::is_default_endpoint(
        default,
        "HTTPS://DASHSCOPE-INTL.ALIYUNCS.COM/compatible-mode/v1"
    ));
    assert!(!super::is_default_endpoint(
        default,
        "https://dashscope-intl.aliyuncs.com/compatible-mode/V1"
    ));
    assert!(!super::is_default_endpoint(
        default,
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1?mode=1"
    ));
    assert!(!super::is_default_endpoint(
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1?mode=A",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1?mode=a"
    ));
}
