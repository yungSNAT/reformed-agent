// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

#[test]
fn native_openai_base_url_accepts_exact_openai_and_codex_hosts() {
    for url in [
        "https://api.openai.com/v1",
        "https://API.OPENAI.COM/v1",
        "  https://api.openai.com/v1  ",
        "https://chatgpt.com/backend-api/codex",
        "https://chatgpt.com/backend-api/codex/",
        "https://chatgpt.com/backend-api/codex/responses",
        "https://CHATGPT.COM/BACKEND-API/CODEX",
    ] {
        assert!(
            is_native_openai_base_url(url),
            "expected native OpenAI host: {url}"
        );
    }
}

#[test]
fn native_openai_base_url_rejects_lookalike_hosts_and_invalid_urls() {
    for url in [
        "https://api.openai.com.example/v1",
        "https://proxy.example.test/api.openai.com/v1",
        "https://chatgpt.com/backend-api/codex-other",
        "https://chatgpt.com/v1",
        "https://chatgpt.com.example/backend-api/codex",
        "https://evil.example/chatgpt.com/backend-api/codex",
        "",
        "not-a-url",
        "mailto:api.openai.com",
    ] {
        assert!(
            !is_native_openai_base_url(url),
            "expected non-native OpenAI host: {url}"
        );
    }
}

#[test]
fn chatgpt_codex_base_url_rejects_lookalike_hosts_and_invalid_urls() {
    for url in [
        "https://chatgpt.com/backend-api/codex",
        "https://chatgpt.com/backend-api/codex/",
        "https://chatgpt.com/backend-api/codex/responses",
        "https://CHATGPT.COM/BACKEND-API/CODEX",
    ] {
        assert!(
            is_chatgpt_codex_base_url(url),
            "expected ChatGPT Codex host: {url}"
        );
    }
    for url in [
        "https://api.openai.com/v1",
        "https://chatgpt.com/backend-api/codex-other",
        "https://chatgpt.com/v1",
        "https://chatgpt.com.example/backend-api/codex",
        "https://evil.example/chatgpt.com/backend-api/codex",
        "",
        "not-a-url",
        "mailto:chatgpt.com",
    ] {
        assert!(
            !is_chatgpt_codex_base_url(url),
            "expected non-Codex host: {url}"
        );
    }
}

#[test]
fn dynamic_wire_model_does_not_rewrite_for_lookalike_openai_host() {
    assert_eq!(
        resolve_openai_compatible_dynamic_wire_model(
            "dynamic",
            "sk-standard-api-key",
            "https://api.openai.com.example/v1",
        ),
        "dynamic"
    );
    assert_eq!(
        resolve_openai_compatible_dynamic_wire_model(
            "dynamic",
            "sk-standard-api-key",
            "https://api.openai.com/v1",
        ),
        OPENAI_CODEX_DYNAMIC_WIRE_MODEL
    );
}
