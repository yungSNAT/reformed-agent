// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn test_get_anthropic_max_output_covers_claude_5_fable_and_mythos() {
    for (model, expected) in [
        ("claude-opus-5-6", 128_000),
        ("claude-opus-5.6", 128_000),
        ("claude-sonnet-5-6", 128_000),
        ("claude-sonnet-5.6", 128_000),
        ("claude-fable-5-2", 128_000),
        ("claude-mythos-5-2", 128_000),
        ("claude-opus-4-6", 128_000),
        ("claude-sonnet-4-6", 64_000),
        ("claude-opus-4", 32_000),
    ] {
        assert_eq!(get_anthropic_max_output(model), expected, "{model}");
    }
}

#[test]
fn test_legacy_claude_2_3_and_4_0_to_4_5_disable_adaptive_and_xhigh() {
    for model in [
        "claude-instant-1.2",
        "claude-2",
        "claude-2.1",
        "claude-3-opus",
        "claude-3-5-sonnet-20241022",
        "claude-3-7-sonnet-20250219",
        "claude-3-haiku",
        "claude-opus-4-0",
        "claude-opus-4.0",
        "claude-opus-4-1",
        "claude-opus-4.1",
        "claude-sonnet-4-0",
        "claude-sonnet-4.0",
        "claude-opus-4-20250514",
        "claude-sonnet-4-20250514",
        "claude-opus-4-5",
        "claude-opus-4.5",
        "claude-sonnet-4-5",
        "claude-sonnet-4.5",
        "claude-haiku-4-5",
        "claude-haiku-4.5",
    ] {
        assert!(!supports_adaptive_thinking(model), "{model}");
        assert!(!supports_xhigh_effort(model), "{model}");
        assert!(!forbids_sampling_params(model), "{model}");
    }
}

#[test]
fn test_bare_claude_4_routes_and_non_claude_disable_adaptive_and_xhigh() {
    for model in [
        "claude-opus-4",
        "  claude-opus-4  ",
        "claude-sonnet-4",
        "claude-haiku-4",
        "anthropic/claude-opus-4",
        "anthropic/claude-sonnet-4",
        "anthropic/claude-sonnet-4:thinking",
        "anthropic:claude-opus-4",
        "anthropic:claude-sonnet-4",
        "anthropic.claude-opus-4",
        "anthropic.claude-opus-4-v1:0",
        "us.anthropic.claude-opus-4",
        "us.anthropic.claude-sonnet-4-v1:0",
        "us.anthropic.claude-opus-4-20260101-v1:0",
        "global.anthropic.claude-sonnet-4-v2:0",
        "claude-sonnet-4-latest",
        "claude-opus-4@20250514",
        "claude-opus-4-20260101",
        "CLAUDE-SONNET-4",
        "minimax",
        "qwen3",
    ] {
        assert!(!supports_adaptive_thinking(model), "{model}");
        assert!(!supports_xhigh_effort(model), "{model}");
        assert!(!forbids_sampling_params(model), "{model}");
    }
}

#[test]
fn test_claude_4_6_supports_adaptive_without_xhigh_or_sampling_ban() {
    for model in [
        "claude-opus-4-6",
        "claude-opus-4.6",
        "claude-sonnet-4-6",
        "claude-sonnet-4.6",
        "anthropic/claude-opus-4.6",
        "US.ANTHROPIC.CLAUDE-SONNET-4-6",
        "claude-opus-4-6-20260205",
    ] {
        assert!(supports_adaptive_thinking(model), "{model}");
        assert!(!supports_xhigh_effort(model), "{model}");
        assert!(!forbids_sampling_params(model), "{model}");
    }
}

#[test]
fn test_modern_and_future_claude_models_enable_adaptive_xhigh_and_sampling_ban() {
    for model in [
        "claude-opus-4-7",
        "claude-opus-4.7",
        "claude-opus-4-8",
        "claude-opus-4.8-fast",
        "claude-opus-4-50",
        "claude-opus-4-60",
        "claude-opus-5",
        "claude-opus-5-5",
        "claude-opus-5.5",
        "claude-opus-5-6",
        "claude-opus-5.6",
        "claude-sonnet-5",
        "claude-sonnet-5-5",
        "claude-sonnet-5.5",
        "claude-sonnet-5-6",
        "claude-sonnet-5.6",
        "claude-haiku-5-5",
        "claude-fable-5-2",
        "claude-mythos-5-2",
        "claude-opus-5-7",
        "claude-opus-6-0",
        "claude-opus-6.0",
        "anthropic/claude-opus-5.6",
        "us.anthropic.claude-sonnet-5-6",
        "CLAUDE-FABLE-5-2",
        "claude-opus-4-202601010",
        "claude-opus-4-abcdefgh",
    ] {
        assert!(supports_adaptive_thinking(model), "{model}");
        assert!(supports_xhigh_effort(model), "{model}");
        assert!(forbids_sampling_params(model), "{model}");
    }
}

#[test]
fn test_mandatory_thinking_models_omit_disabled_payload() {
    for model in [
        "claude-fable",
        "claude-fable-5-2",
        "anthropic/claude-fable-5.2",
        "CLAUDE-FABLE-5-2",
        "claude-mythos",
        "claude-mythos-5-2",
        "us.anthropic.claude-mythos-5-2",
        "claude-opus-5-5",
        "claude-opus-5.5",
        "claude-opus-5-6",
        "claude-opus-5.6",
        "anthropic/CLAUDE-OPUS-5.6",
        "claude-sonnet-5-6",
        "claude-sonnet-5.6",
        "us.anthropic.claude-sonnet-5-6",
    ] {
        assert!(supports_mandatory_thinking(model), "{model}");
        assert!(!uses_between_tools_thinking_off(model), "{model}");
        let payload = anthropic_thinking_disabled_payload(model);
        assert_eq!(payload, None, "{model}");
    }
}

#[test]
fn test_between_tools_and_standard_disabled_payloads() {
    let between_tools = Some(serde_json::json!({"type": "between_tools"}));
    for model in [
        "claude-sonnet-5-5",
        "claude-sonnet-5.5",
        "anthropic/claude-sonnet-5.5",
        "US.ANTHROPIC.CLAUDE-SONNET-5-5",
    ] {
        assert!(!supports_mandatory_thinking(model), "{model}");
        assert!(uses_between_tools_thinking_off(model), "{model}");
        let payload = anthropic_thinking_disabled_payload(model);
        assert_eq!(payload, between_tools, "{model}");
    }

    let disabled = Some(serde_json::json!({"type": "disabled"}));
    for model in [
        "claude-opus-4-6",
        "claude-opus-4-8",
        "claude-sonnet-4-6",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-opus-5-60",
        "claude-sonnet-5-60",
        "claude-sonnet-5-50",
        "minimax",
        "qwen3",
    ] {
        assert!(!supports_mandatory_thinking(model), "{model}");
        assert!(!uses_between_tools_thinking_off(model), "{model}");
        let payload = anthropic_thinking_disabled_payload(model);
        assert_eq!(payload, disabled, "{model}");
    }
}
