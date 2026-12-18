//! Unit tests for custom OpenAI-compatible URL validation and onboarding dismissal state.

use std::collections::BTreeSet;

use super::{
    validate_custom_base_url, CustomEndpointError, OnboardingFlow, OnboardingState, ProviderChoice,
    ProviderVerificationInput, DEFAULT_OLLAMA_BASE_URL,
};

#[test]
fn custom_endpoint_validator_accepts_https_and_loopback_http() {
    let cases = [
        (
            "https://api.example.com/v1",
            false,
            "https://api.example.com/v1",
        ),
        (
            "  HTTPS://API.Example.COM:443/v1  ",
            false,
            "https://api.example.com/v1",
        ),
        (
            "https://192.168.1.10:8443/v1",
            false,
            "https://192.168.1.10:8443/v1",
        ),
        (
            "https://[2001:db8::1]:443/v1",
            false,
            "https://[2001:db8::1]/v1",
        ),
        (
            "http://127.0.0.1:8080/v1",
            false,
            "http://127.0.0.1:8080/v1",
        ),
        ("HTTP://127.0.0.2/v1", true, "http://127.0.0.2/v1"),
        ("http://localhost:1234/v1", true, "http://localhost:1234/v1"),
        (
            "https://LOCALHOST:8443/v1",
            true,
            "https://localhost:8443/v1",
        ),
        ("http://[::1]:8080/v1", true, "http://[::1]:8080/v1"),
        ("https://[::1]:443/v1", true, "https://[::1]/v1"),
    ];
    for (raw, require_loopback, expected) in cases {
        assert_eq!(
            validate_custom_base_url(raw, require_loopback),
            Ok(expected.to_string()),
            "expected valid URL for {raw:?} (require_loopback={require_loopback})"
        );
    }
}

#[test]
fn custom_endpoint_validator_rejects_empty_control_chars_and_schemes() {
    use CustomEndpointError as E;

    let cases = [
        ("", E::Empty),
        ("   ", E::Empty),
        ("\nhttps://api.example.com/v1", E::UnsafeCharacters),
        ("https://api.example.com/v1\r\n", E::UnsafeCharacters),
        ("https://api.example.com/v1\t", E::UnsafeCharacters),
        ("https://api.example.com/v1\0", E::UnsafeCharacters),
        ("https://api.example.com/v1\u{2028}", E::UnsafeCharacters),
        ("\u{2029}https://api.example.com/v1", E::UnsafeCharacters),
        ("https://api.example.com/v1 extra", E::UnsafeCharacters),
        ("https://api.example.com/v1\\bad", E::UnsafeCharacters),
        ("ftp://127.0.0.1/v1", E::UnsupportedScheme),
        ("api.example.com/v1", E::UnsupportedScheme),
        ("éééé", E::UnsupportedScheme),
    ];
    for (raw, expected) in cases {
        assert_eq!(
            validate_custom_base_url(raw, false),
            Err(expected),
            "expected {expected:?} for {raw:?}"
        );
    }
}

#[test]
fn custom_endpoint_validator_rejects_credentials_cleartext_http_and_policy_blocks() {
    use CustomEndpointError as E;

    let cases = [
        (
            "https://u:p@api.example.com/v1",
            false,
            E::CredentialsNotAllowed,
        ),
        (
            "http://u@127.0.0.1:8080/v1",
            false,
            E::CredentialsNotAllowed,
        ),
        ("http://api.example.com/v1", false, E::CleartextRemoteHttp),
        ("http://192.168.1.10:8080/v1", false, E::CleartextRemoteHttp),
        (
            "http://localhost.evil.example/v1",
            false,
            E::CleartextRemoteHttp,
        ),
        (
            "http://[2001:db8::1]:8080/v1",
            false,
            E::CleartextRemoteHttp,
        ),
        (
            "http://[::ffff:127.0.0.1]:8080/v1",
            false,
            E::CleartextRemoteHttp,
        ),
        ("https://api.example.com/v1", true, E::LoopbackRequired),
        ("http://api.example.com/v1", true, E::LoopbackRequired),
        ("https://[2001:db8::1]/v1", true, E::LoopbackRequired),
    ];
    for (raw, require_loopback, expected) in cases {
        assert_eq!(
            validate_custom_base_url(raw, require_loopback),
            Err(expected),
            "expected {expected:?} for {raw:?} (require_loopback={require_loopback})"
        );
    }
}

#[test]
fn custom_endpoint_validator_rejects_malformed_and_ambiguous_hosts() {
    let malformed = [
        "https:///v1",
        "https://",
        "https://api.example.com:/v1",
        "https://%61pi.example.com/v1",
        "https://[::1/v1",
        "https://api.example.com:99999/v1",
        "https://api.example.com/v1?key=1",
        "https://api.example.com/v1#frag",
        "https://./v1",
        "https://b\u{00fc}cher.example/v1",
        "https://127.1/v1",
        "http://127.1:8080/v1",
        "https://0x7f000001/v1",
    ];
    for raw in malformed {
        assert_eq!(
            validate_custom_base_url(raw, false),
            Err(CustomEndpointError::InvalidEndpoint),
            "expected InvalidEndpoint for {raw:?}"
        );
    }
}

#[test]
fn custom_endpoint_error_messages_are_distinct_and_non_empty() {
    let all = [
        CustomEndpointError::Empty,
        CustomEndpointError::UnsafeCharacters,
        CustomEndpointError::UnsupportedScheme,
        CustomEndpointError::CredentialsNotAllowed,
        CustomEndpointError::CleartextRemoteHttp,
        CustomEndpointError::LoopbackRequired,
        CustomEndpointError::InvalidEndpoint,
    ];
    let mut messages = BTreeSet::new();
    for err in all {
        let msg = err.message();
        assert!(!msg.is_empty(), "message must not be empty for {err:?}");
        assert!(messages.insert(msg), "duplicate message for {err:?}: {msg}");
    }
    assert_eq!(messages.len(), all.len());
}

#[test]
fn provider_choice_metadata_and_complete_flow_dismiss_noop() {
    assert_eq!(ProviderChoice::ALL.len(), 5);
    assert_eq!(ProviderChoice::ALL[0], ProviderChoice::Ollama);
    assert_eq!(ProviderChoice::ALL[4], ProviderChoice::Custom);
    assert_eq!(ProviderChoice::Custom.id(), "custom");
    assert_eq!(ProviderChoice::Custom.label(), "Custom OpenAI-compatible");
    assert!(!ProviderChoice::Custom.is_local());
    assert!(ProviderChoice::Custom.uses_custom_base_url());
    assert_eq!(ProviderChoice::Custom.default_base_url(), "");
    assert_eq!(
        ProviderChoice::Ollama.default_base_url(),
        DEFAULT_OLLAMA_BASE_URL
    );
    assert!(!ProviderChoice::OpenAi.uses_custom_base_url());

    let mut complete = OnboardingFlow::open_if_needed(true, false);
    let initial_gen = complete.generation();
    assert!(!complete.is_active());
    assert!(!complete.is_dismissed());
    complete.dismiss();
    assert_eq!(complete.state(), &OnboardingState::Complete);
    assert_eq!(complete.generation(), initial_gen);
    assert!(!complete.is_dismissed());
}

#[test]
fn dismiss_clears_secret_invalidates_in_flight_and_is_idempotent() {
    let mut flow = OnboardingFlow::open_if_needed(false, false);
    assert!(flow.is_active());
    assert!(!flow.is_dismissed());
    flow.select_provider(ProviderChoice::OpenAi);
    flow.set_api_key("sk-dismiss-secret");
    let Some(req) = flow.begin_verify() else {
        panic!("expected in-flight verification request");
    };
    assert!(flow.can_dispatch_request(&req));

    let gen_before_dismiss = flow.generation();
    flow.dismiss();
    assert_eq!(flow.generation(), gen_before_dismiss + 1);
    assert!(!flow.is_active());
    assert!(flow.is_dismissed());
    assert_eq!(flow.state(), &OnboardingState::SelectProvider);
    assert!(flow.api_key().is_empty());
    assert!(!flow.can_verify());
    assert!(flow.begin_verify().is_none());
    assert!(!flow.can_dispatch_request(&req));
    assert!(!flow.apply_verification_result(req.request_id(), Ok(())));

    let gen_after_dismiss = flow.generation();
    flow.dismiss();
    assert_eq!(flow.generation(), gen_after_dismiss);
}

#[test]
fn custom_remote_endpoint_enforces_https_api_key_and_dispatch_match() {
    let mut flow = OnboardingFlow::open_if_needed(false, false);
    assert!(flow.custom_base_url_error().is_none());
    flow.select_provider(ProviderChoice::Custom);
    assert_eq!(
        flow.custom_base_url_error(),
        Some(CustomEndpointError::Empty)
    );
    assert!(!flow.can_verify());

    flow.set_base_url("http://api.example.com/v1");
    flow.set_api_key("sk-custom");
    assert_eq!(
        flow.custom_base_url_error(),
        Some(CustomEndpointError::CleartextRemoteHttp)
    );
    assert!(!flow.can_verify());

    flow.set_base_url("https://API.Example.com:443/v1");
    flow.set_api_key("   ");
    assert!(flow.custom_base_url_error().is_none());
    assert!(!flow.can_verify());
    flow.set_api_key("sk-custom");
    let Some(req) = flow.begin_verify() else {
        panic!("expected remote custom verification request");
    };
    assert_eq!(req.provider(), "custom");
    assert_eq!(req.base_url(), Some("https://api.example.com/v1"));
    assert_eq!(req.api_key(), Some("sk-custom"));
    assert!(flow.can_dispatch_request(&req));

    flow.set_cloud_escalation_blocked(true);
    assert!(flow.is_destination_blocked());
    assert_eq!(
        flow.custom_base_url_error(),
        Some(CustomEndpointError::LoopbackRequired)
    );
    assert!(!flow.can_dispatch_request(&req));
    assert!(!flow.apply_verification_result(req.request_id(), Ok(())));
}

#[test]
fn can_dispatch_request_rejects_tampered_urls_and_providers_for_custom_flow() {
    let mut custom_flow = OnboardingFlow::open_if_needed(false, false);
    custom_flow.select_provider(ProviderChoice::Custom);
    custom_flow.set_base_url("https://api.example.com/v1");
    custom_flow.set_api_key("sk-custom");
    let Some(req) = custom_flow.begin_verify() else {
        panic!("expected custom verification request");
    };
    let wrong_url = ProviderVerificationInput {
        request_id: req.request_id(),
        provider: "custom".to_string(),
        base_url: Some("https://evil.example/v1".to_string()),
        model: None,
        api_key: None,
    };
    assert!(!custom_flow.can_dispatch_request(&wrong_url));
    let missing_url = ProviderVerificationInput {
        base_url: None,
        ..wrong_url
    };
    assert!(!custom_flow.can_dispatch_request(&missing_url));
    let spoofed_provider = ProviderVerificationInput {
        request_id: req.request_id(),
        provider: "ollama".to_string(),
        base_url: Some("https://api.example.com/v1".to_string()),
        model: None,
        api_key: None,
    };
    assert!(!custom_flow.can_dispatch_request(&spoofed_provider));
    let wrong_id = ProviderVerificationInput {
        request_id: req.request_id() + 1,
        provider: "custom".to_string(),
        base_url: Some("https://api.example.com/v1".to_string()),
        model: None,
        api_key: None,
    };
    assert!(!custom_flow.can_dispatch_request(&wrong_id));
}

#[test]
fn can_dispatch_request_rejects_tampered_url_and_provider_for_builtin_flow() {
    let mut openai_flow = OnboardingFlow::open_if_needed(false, false);
    openai_flow.select_provider(ProviderChoice::OpenAi);
    openai_flow.set_api_key("sk-openai");
    let Some(openai_req) = openai_flow.begin_verify() else {
        panic!("expected openai verification request");
    };
    assert!(openai_flow.can_dispatch_request(&openai_req));
    let forged_url = ProviderVerificationInput {
        request_id: openai_req.request_id(),
        provider: "openai".to_string(),
        base_url: Some("https://evil.example/v1".to_string()),
        model: None,
        api_key: None,
    };
    assert!(!openai_flow.can_dispatch_request(&forged_url));
    let spoofed_provider = ProviderVerificationInput {
        request_id: openai_req.request_id(),
        provider: "anthropic".to_string(),
        base_url: None,
        model: None,
        api_key: None,
    };
    assert!(!openai_flow.can_dispatch_request(&spoofed_provider));
}

#[test]
fn custom_loopback_endpoint_allows_unauthenticated_verify_under_cloud_policy() {
    let mut flow = OnboardingFlow::open_if_needed(false, true);
    flow.select_provider(ProviderChoice::Custom);
    assert!(!flow.is_destination_blocked());
    assert!(!flow.can_verify());

    flow.set_base_url("http://127.0.0.1:8080/v1");
    assert!(!flow.is_destination_blocked());
    assert!(flow.custom_base_url_error().is_none());
    assert!(flow.can_verify());

    let Some(req) = flow.begin_verify() else {
        panic!("expected loopback custom verification request");
    };
    assert_eq!(req.provider(), "custom");
    assert_eq!(req.base_url(), Some("http://127.0.0.1:8080/v1"));
    assert!(req.api_key().is_none());
    assert!(flow.can_dispatch_request(&req));
    assert!(flow.apply_verification_result(req.request_id(), Ok(())));
    assert_eq!(flow.state(), &OnboardingState::Complete);
    assert!(!flow.is_active());
    assert!(!flow.is_dismissed());
}
