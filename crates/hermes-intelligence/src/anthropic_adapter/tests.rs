// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn test_normalize_model_name() {
    assert_eq!(
        normalize_model_name("anthropic/claude-opus-4.6", false),
        "claude-opus-4-6"
    );
    assert_eq!(
        normalize_model_name("anthropic/claude-opus-4.6", true),
        "claude-opus-4.6"
    );
    assert_eq!(
        normalize_model_name("claude-sonnet-4", false),
        "claude-sonnet-4"
    );
    assert_eq!(
        normalize_model_name("global.anthropic.claude-opus-4-7", false),
        "global.anthropic.claude-opus-4-7"
    );
    assert_eq!(
        normalize_model_name("claude-opus-4.6", false),
        "claude-opus-4-6"
    );
}

#[test]
fn test_get_anthropic_max_output() {
    assert_eq!(get_anthropic_max_output("claude-opus-4-6"), 128_000);
    assert_eq!(get_anthropic_max_output("claude-opus-4-8-fast"), 128_000);
    assert_eq!(
        get_anthropic_max_output("claude-sonnet-4-6-20260101"),
        64_000
    );
    assert_eq!(get_anthropic_max_output("claude-3-opus-20240229"), 4_096);
    assert_eq!(
        get_anthropic_max_output("unknown-model"),
        ANTHROPIC_DEFAULT_OUTPUT_LIMIT
    );
}

#[test]
fn test_sanitize_tool_id() {
    assert_eq!(sanitize_tool_id("abc-123_def"), "abc-123_def");
    assert_eq!(sanitize_tool_id("abc.123"), "abc_123");
    assert_eq!(sanitize_tool_id(""), "tool_0");
}

#[test]
fn test_is_oauth_token() {
    assert!(!is_oauth_token("sk-ant-api03-xxx"));
    assert!(is_oauth_token("sk-ant-oat-xxx"));
    assert!(is_oauth_token("eyJhbGci..."));
    assert!(is_oauth_token("cc-claude-code-oauth"));
    assert!(!is_oauth_token("sk-proj-xxx"));
    assert!(!is_oauth_token(""));
}

#[test]
fn test_supports_adaptive_thinking() {
    assert!(supports_adaptive_thinking("claude-opus-4-6"));
    assert!(supports_adaptive_thinking("claude-sonnet-4.6"));
    assert!(supports_adaptive_thinking("claude-opus-4-7"));
    assert!(supports_adaptive_thinking("claude-opus-4.8"));
    assert!(!supports_adaptive_thinking("claude-sonnet-4"));
}

#[test]
fn test_sampling_and_fast_mode_predicates_cover_opus_4_8() {
    assert!(supports_xhigh_effort("claude-opus-4-7"));
    assert!(supports_xhigh_effort("claude-opus-4.8-fast"));
    assert!(forbids_sampling_params("claude-opus-4-7"));
    assert!(forbids_sampling_params("claude-opus-4-8-fast"));
    assert!(!forbids_sampling_params("claude-opus-4-6"));
    assert!(supports_fast_mode("claude-opus-4-6"));
    assert!(supports_fast_mode("anthropic/claude-opus-4.6"));
    assert!(!supports_fast_mode("claude-opus-4-7"));
    assert!(!supports_fast_mode("claude-opus-4-8-fast"));
    assert!(!supports_fast_mode("claude-sonnet-4-6"));
}

#[test]
fn test_convert_tools() {
    let tools = vec![serde_json::json!({
        "type": "function",
        "function": {
            "name": "read_file",
            "description": "Read a file",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
        }
    })];
    let result = convert_tools_to_anthropic(&tools);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].name, "read_file");
}

#[test]
fn test_normalize_response() {
    let blocks = vec![
        serde_json::json!({"type": "text", "text": "Hello!"}),
        serde_json::json!({
            "type": "tool_use",
            "id": "toolu_01",
            "name": "read_file",
            "input": {"path": "/tmp/test.txt"}
        }),
    ];
    let (msg, reason) = normalize_anthropic_response(&blocks, "tool_use", false);
    assert_eq!(msg.content, Some("Hello!".to_string()));
    assert_eq!(
        msg.tool_calls
            .as_ref()
            .expect("tool_calls should be populated")
            .len(),
        1
    );
    assert_eq!(reason, "tool_calls");
}

#[test]
fn test_normalize_redacted_thinking_in_reasoning_details() {
    let redacted = serde_json::json!({"type": "redacted_thinking", "data": "opaque"});
    let blocks = vec![
        serde_json::json!({"type": "text", "text": "Hi"}),
        redacted.clone(),
    ];
    let (msg, _) = normalize_anthropic_response(&blocks, "end_turn", false);
    assert_eq!(msg.reasoning, None);
    let details = msg
        .reasoning_details
        .expect("reasoning_details should contain redacted block");
    assert_eq!(details.len(), 1);
    assert_eq!(details[0], redacted);
}

#[test]
fn test_default_anthropic_beta_list_oauth_appends() {
    let api = default_anthropic_beta_list(None, false);
    assert!(api.contains(&"fine-grained-tool-streaming-2025-05-14"));

    let oauth = default_anthropic_beta_list(None, true);
    assert!(oauth.contains(&"oauth-2025-04-20"));
    assert!(oauth.len() > api.len());
}

#[test]
fn test_azure_anthropic_endpoint_detection_is_host_and_path_scoped() {
    for valid in [
        "https://example.services.ai.azure.com/models/anthropic",
        "https://example.services.ai.azure.us/anthropic",
        "https://example.services.ai.azure.cn/anthropic/v1",
        "https://my-resource.openai.azure.com/anthropic",
        "https://my-resource.openai.azure.us/models/anthropic/v1",
        "https://my-resource.openai.azure.cn/anthropic/",
    ] {
        assert!(
            is_azure_anthropic_endpoint(Some(valid)),
            "expected valid Azure Anthropic endpoint: {valid}"
        );
    }

    let user = "attacker";
    let userinfo_url = format!("https://{user}@example.services.ai.azure.com/anthropic");
    for invalid in [
        "https://example.openai.azure.com/openai/v1",
        "https://management.azure.com/anthropic",
        "https://services.ai.azure.com/anthropic",
        "https://evil.services.ai.azure.attacker.invalid/anthropic",
        "https://evil.openai.azure.attacker.invalid/anthropic",
        "https://evil.azure.com.attacker.invalid/anthropic",
        "https://example.services.ai.azure.com/anthropic-evil",
        "https://example.services.ai.azure.com./anthropic",
        "http://example.services.ai.azure.com/anthropic",
        " \t ",
        userinfo_url.as_str(),
    ] {
        assert!(
            !is_azure_anthropic_endpoint(Some(invalid)),
            "expected rejected Azure Anthropic endpoint: {invalid}"
        );
    }
    assert!(!is_azure_anthropic_endpoint(None));
    assert!(!is_minimax_anthropic_endpoint(None));
}

#[test]
fn test_azure_endpoint_keeps_context_1m_and_tool_streaming_betas() {
    let betas = common_betas_for_base_url(Some("https://my-resource.openai.azure.com/anthropic"));
    assert!(betas.contains(&CONTEXT_1M_BETA));
    assert!(betas.contains(&TOOL_STREAMING_BETA));

    let us_betas =
        common_betas_for_base_url(Some("https://my-resource.services.ai.azure.us/anthropic"));
    assert!(us_betas.contains(&CONTEXT_1M_BETA));

    let spoofed_betas =
        common_betas_for_base_url(Some("https://evil.azure.com.attacker.invalid/anthropic"));
    assert!(!spoofed_betas.contains(&CONTEXT_1M_BETA));
}

#[test]
fn test_minimax_hosts_drop_the_tool_streaming_beta() {
    for host in ["api.minimax.io", "api-us.minimax.io", "api.minimaxi.com"] {
        let url = format!("https://{host}/anthropic");
        let betas = common_betas_for_base_url(Some(&url));
        assert!(!betas.contains(&TOOL_STREAMING_BETA), "{host}");
        assert!(requires_bearer_auth(Some(&url)), "{host}");
    }
}

#[test]
fn test_requires_bearer_auth_and_context_1m_reject_spoofed_hosts() {
    assert!(requires_bearer_auth(Some(
        "https://api.minimax.io/anthropic"
    )));
    assert!(requires_bearer_auth(Some(
        "https://api.minimaxi.com/anthropic/v1"
    )));
    assert!(requires_bearer_auth(Some(
        "https://my-resource.openai.azure.com/anthropic"
    )));
    assert!(requires_bearer_auth(Some(
        "https://example.services.ai.azure.us/anthropic"
    )));
    assert!(requires_bearer_auth(Some("https://azure.com/anthropic")));

    let u = "u";
    let azure_userinfo = format!("https://{u}@my-resource.openai.azure.com/anthropic");
    let minimax_userinfo = format!("https://{u}@api.minimax.io/anthropic");
    for rejected in [
        "https://api.anthropic.com",
        "https://api.minimax.io/anthropic-evil",
        "https://api.minimax.io/v1/anthropic",
        "https://api.minimax.io./anthropic",
        "http://api.minimax.io/anthropic",
        "https://evil.example/azure.com",
        "https://evil.azure.com.attacker.invalid/anthropic",
        "https://notazure.com/anthropic",
        "https://my-resource.openai.azure.com./anthropic",
        "http://my-resource.openai.azure.com/anthropic",
        azure_userinfo.as_str(),
        minimax_userinfo.as_str(),
    ] {
        assert!(
            !requires_bearer_auth(Some(rejected)),
            "bearer auth must reject: {rejected}"
        );
        assert!(
            !base_url_needs_context_1m_beta(Some(rejected)),
            "context-1m beta must reject: {rejected}"
        );
    }
    assert!(!requires_bearer_auth(None));
    assert!(!base_url_needs_context_1m_beta(None));
}

#[test]
fn test_third_party_endpoint_accepts_native_anthropic() {
    for native in [
        None,
        Some(""),
        Some("   "),
        Some(" /// "),
        Some("https://anthropic.com"),
        Some("https://api.anthropic.com"),
        Some(" https://api.anthropic.com/v1 "),
        Some("HTTPS://SUB.API.ANTHROPIC.COM/v1"),
    ] {
        assert!(
            !is_third_party_endpoint(native),
            "expected native Anthropic endpoint: {native:?}"
        );
    }
    assert!(fast_mode_request_beta_list(None, false).is_some());
}

#[test]
fn test_third_party_endpoint_rejects_anthropic_spoofs() {
    let user = "user";
    let empty = "";
    let userinfo = format!("https://{user}@api.anthropic.com/v1");
    let bare_at = format!("https://{empty}@api.anthropic.com/v1");
    for third_party in [
        "https://example.com/v1",
        "https://evil.example/anthropic.com",
        "https://anthropic.com.evil.example/v1",
        "https://notanthropic.com/v1",
        "https://api.anthropic.com./v1",
        "https://.anthropic.com/v1",
        "https://api..anthropic.com/v1",
        "http://api.anthropic.com/v1",
        "ftp://api.anthropic.com/v1",
        "https://api.anthropic.com\\@evil.example",
        "https://api.anthro\tpic.com/v1",
        "https://api.anthro\r\npic.com/v1",
        "https://api.anthropic.com/v1\0",
        "api.anthropic.com/v1",
        "https:///v1",
        "https://api.anthropic.com:999999/v1",
        userinfo.as_str(),
        bare_at.as_str(),
    ] {
        assert!(
            is_third_party_endpoint(Some(third_party)),
            "expected third-party classification for spoofed/invalid URL: {third_party:?}"
        );
        assert!(
            fast_mode_request_beta_list(Some(third_party), false).is_none(),
            "fast mode must fail closed for: {third_party:?}"
        );
    }
}

#[test]
fn test_third_party_endpoint_trims_surrounding_whitespace_like_request_url() {
    for native in [
        "https://api.anthropic.com/v1\r\n",
        "  https://api.anthropic.com/v1\n",
    ] {
        assert!(
            !is_third_party_endpoint(Some(native)),
            "trailing whitespace must not demote the official endpoint: {native:?}"
        );
    }
}

#[test]
fn strip_stale_thinking_treats_spoofed_anthropic_urls_as_third_party() {
    let build_history = || {
        vec![AnthropicMessage {
            role: "assistant".to_string(),
            content: AnthropicContent::Blocks(vec![
                AnthropicContentBlock::Thinking {
                    thinking: "reasoning".to_string(),
                    signature: Some("sig".to_string()),
                },
                AnthropicContentBlock::Text {
                    text: "answer".to_string(),
                    cache_control: None,
                },
            ]),
        }]
    };

    let mut native = build_history();
    strip_stale_thinking_blocks(&mut native, Some("https://api.anthropic.com/v1"));
    assert!(
        matches!(&native[0].content, AnthropicContent::Blocks(blocks) if blocks.len() == 2),
        "native Anthropic URL keeps latest thinking block"
    );

    for spoofed in [
        "https://evil.example/anthropic.com",
        "https://anthropic.com.evil.example",
        "https://api.anthropic.com./v1",
    ] {
        let mut msgs = build_history();
        strip_stale_thinking_blocks(&mut msgs, Some(spoofed));
        assert!(
            matches!(&msgs[0].content, AnthropicContent::Blocks(blocks) if blocks.len() == 1),
            "spoofed URL must strip thinking block: {spoofed}"
        );
    }
}

#[test]
fn google_gemini_endpoint_validator_accepts_official_and_rejects_spoofs() {
    for valid in [
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "https://aiplatform.googleapis.com/v1/projects/p/locations/global",
        "https://us-central1-aiplatform.googleapis.com/v1",
        "https://australia-southeast1-aiplatform.googleapis.com/v1",
    ] {
        assert!(
            is_google_gemini_endpoint(Some(valid)),
            "expected official Google Gemini host: {valid}"
        );
    }
    for invalid in [
        "https://evil.example/generativelanguage.googleapis.com",
        "https://aiplatform.googleapis.com.evil.example/v1",
        "https://-aiplatform.googleapis.com/v1",
        "https://bad.region-aiplatform.googleapis.com/v1",
        "https://generativelanguage.googleapis.com./v1",
        "http://aiplatform.googleapis.com/v1",
        "https://generativelanguage.googleapis.com\\v1beta\\openai",
        "https://generativelanguage.googleapis.com/v1 beta",
    ] {
        assert!(
            !is_google_gemini_endpoint(Some(invalid)),
            "expected rejected Google Gemini host: {invalid}"
        );
    }
    assert!(!is_google_gemini_endpoint(None));
}

#[test]
fn convert_and_cleanup_handle_non_block_assistant_and_non_tool_user_blocks() {
    let messages = vec![
        serde_json::json!({
            "role": "user",
            "content": [{"type": "text", "text": "hello"}]
        }),
        serde_json::json!({
            "role": "tool",
            "tool_call_id": "orphan_1",
            "content": "result"
        }),
        serde_json::json!({
            "role": "assistant",
            "content": null
        }),
    ];
    let (_system, converted) = convert_messages_to_anthropic(&messages, None);
    assert_eq!(converted.len(), 2);
    assert_eq!(converted[0].role, "user");
    assert_eq!(converted[1].role, "assistant");

    let leading_tool = vec![serde_json::json!({
        "role": "tool",
        "tool_call_id": "first_tool",
        "content": "ok"
    })];
    let (_system, converted_tool) = convert_messages_to_anthropic(&leading_tool, None);
    assert_eq!(converted_tool.len(), 1);
    assert_eq!(converted_tool[0].role, "user");

    let mut plain_assistant = vec![AnthropicMessage {
        role: "assistant".to_string(),
        content: AnthropicContent::Text("plain".to_string()),
    }];
    strip_orphaned_blocks(&mut plain_assistant);
    strip_stale_thinking_blocks(&mut plain_assistant, Some("https://example.com/v1"));
    assert!(matches!(
        plain_assistant[0].content,
        AnthropicContent::Text(ref t) if t == "plain"
    ));
}
