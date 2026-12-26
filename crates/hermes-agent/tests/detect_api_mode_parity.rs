// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Parity contract tests for `detect_api_mode_for_url` covering direct
//! Anthropic, OpenAI, xAI, third-party `/anthropic` gateways and lookalike host rejection.

use hermes_agent::smart_model_routing::{detect_api_mode_for_url, ApiMode};

#[test]
fn detects_direct_anthropic_host_and_rejects_lookalike_subdomains() {
    for url in [
        "https://api.anthropic.com",
        "https://api.anthropic.com/v1",
        "https://API.ANTHROPIC.COM/v1/messages",
    ] {
        assert_eq!(
            detect_api_mode_for_url(url),
            Some(ApiMode::AnthropicMessages),
            "expected AnthropicMessages for {url}"
        );
    }

    for url in [
        "https://api.anthropic.com.attacker.test/v1",
        "https://proxy.example.test/api.anthropic.com/v1",
        "http://localhost:11434/v1",
    ] {
        assert_eq!(
            detect_api_mode_for_url(url),
            None,
            "expected None for {url}"
        );
    }
}

#[test]
fn detects_direct_openai_xai_and_gateway_anthropic_paths() {
    assert_eq!(
        detect_api_mode_for_url("https://api.openai.com/v1"),
        Some(ApiMode::CodexResponses)
    );
    assert_eq!(
        detect_api_mode_for_url("https://api.x.ai/v1"),
        Some(ApiMode::CodexResponses)
    );
    assert_eq!(
        detect_api_mode_for_url("https://api.minimax.io/anthropic"),
        Some(ApiMode::AnthropicMessages)
    );
}
