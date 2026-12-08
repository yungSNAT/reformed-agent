use hermes_agent::provider::{GenericProvider, HttpTransportPolicy};
use hermes_core::AgentError;

use super::builder::build_explicit_api_key_provider;
use super::{verification_error_result, verify_transport_policy, ApiKeyVerificationStatus};
use crate::finish_local_provider;
use crate::local_policy::CloudEscalationPolicy;

#[test]
fn build_explicit_api_key_provider_covers_all_supported_adapters() {
    let custom_url = Some("http://127.0.0.1:18080/v1".to_string());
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
        HttpTransportPolicy::LocalOnly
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
