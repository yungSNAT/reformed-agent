// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::alias_tests::ScopedEnv;
use super::{
    apply_profile_to_body, canonical_provider_profile_id, dashscope_preserve_thinking_extras,
    normalize_runtime_provider_name, profile_auth_type, profile_base_url,
    provider_base_url_from_env, provider_default_base_url, ALIBABA_CN_BASE_URL,
    ALIBABA_TOKEN_PLAN_BASE_URL, ALIBABA_TOKEN_PLAN_CN_BASE_URL, QWEN_BASE_URL,
};
use serde_json::json;

#[test]
fn dashscope_profiles_resolve_canonical_ids_auth_types_and_default_urls() {
    for (raw, profile, expected_url) in [
        ("alibaba", "alibaba", QWEN_BASE_URL),
        ("dashscope", "alibaba", QWEN_BASE_URL),
        ("alibaba-cloud", "alibaba", QWEN_BASE_URL),
        ("qwen-dashscope", "alibaba", QWEN_BASE_URL),
        ("aliyun", "alibaba", QWEN_BASE_URL),
        ("alibaba-cn", "alibaba-cn", ALIBABA_CN_BASE_URL),
        ("dashscope-cn", "alibaba-cn", ALIBABA_CN_BASE_URL),
        ("alibaba-cloud-cn", "alibaba-cn", ALIBABA_CN_BASE_URL),
        (
            "alibaba-token-plan",
            "alibaba-token-plan",
            ALIBABA_TOKEN_PLAN_BASE_URL,
        ),
        (
            "dashscope-token-plan",
            "alibaba-token-plan",
            ALIBABA_TOKEN_PLAN_BASE_URL,
        ),
        (
            "alibaba-token-plan-cn",
            "alibaba-token-plan-cn",
            ALIBABA_TOKEN_PLAN_CN_BASE_URL,
        ),
        (
            "dashscope-token-plan-cn",
            "alibaba-token-plan-cn",
            ALIBABA_TOKEN_PLAN_CN_BASE_URL,
        ),
    ] {
        assert_eq!(canonical_provider_profile_id(raw), Some(profile), "{raw}");
        assert_eq!(profile_auth_type(raw), Some("api_key"), "{raw}");
        assert_eq!(profile_base_url(raw), Some(expected_url), "{raw}");
        assert_eq!(provider_default_base_url(raw), Some(expected_url), "{raw}");
        assert_eq!(normalize_runtime_provider_name(raw), "qwen", "{raw}");
    }
}

#[test]
fn dashscope_base_url_env_overrides_are_isolated_per_profile() {
    let raws = [
        "alibaba",
        "qwen-dashscope",
        "alibaba-cn",
        "dashscope-cn",
        "alibaba-cloud-cn",
        "alibaba-token-plan",
        "dashscope-token-plan",
        "alibaba-token-plan-cn",
        "dashscope-token-plan-cn",
    ];
    let resolved = {
        let _lock = crate::agent_loop::tests::env_test_lock();
        let _intl = ScopedEnv::set("DASHSCOPE_BASE_URL", "https://intl.example/v1");
        let _cn = ScopedEnv::set("DASHSCOPE_CN_BASE_URL", "https://cn.example/v1");
        let _tp = ScopedEnv::set(
            "ALIBABA_TOKEN_PLAN_BASE_URL",
            "https://token-plan.example/v1",
        );
        let _tp_cn = ScopedEnv::set(
            "ALIBABA_TOKEN_PLAN_CN_BASE_URL",
            "https://token-plan-cn.example/v1",
        );
        raws.map(provider_base_url_from_env)
    };
    assert_eq!(
        resolved,
        [
            Some("https://intl.example/v1".to_string()),
            Some("https://intl.example/v1".to_string()),
            Some("https://cn.example/v1".to_string()),
            Some("https://cn.example/v1".to_string()),
            Some("https://cn.example/v1".to_string()),
            Some("https://token-plan.example/v1".to_string()),
            Some("https://token-plan.example/v1".to_string()),
            Some("https://token-plan-cn.example/v1".to_string()),
            Some("https://token-plan-cn.example/v1".to_string()),
        ]
    );
}

#[test]
fn dashscope_preserve_thinking_extras_match_supported_model_families() {
    for model in [
        "qwen3.6-plus",
        "alibaba/qwen3.7-max",
        " QWEN3.8-Turbo ",
        "kimi-k2.6",
        "moonshot/kimi-k2.7-preview",
    ] {
        assert_eq!(
            dashscope_preserve_thinking_extras(model),
            Some(("preserve_thinking", true)),
            "{model}"
        );
    }
    for model in ["glm-5", "GLM-5.1-preview", " glm-5-flash "] {
        assert_eq!(
            dashscope_preserve_thinking_extras(model),
            Some(("clear_thinking", false)),
            "{model}"
        );
    }
    for model in ["qwen3.5-plus", "qwen-max", "zai/glm-5", "deepseek-v4", ""] {
        assert_eq!(dashscope_preserve_thinking_extras(model), None, "{model}");
    }
}

#[test]
fn apply_profile_to_body_sets_dashscope_thinking_flags_per_profile() {
    for profile in [
        "alibaba",
        "alibaba-cn",
        "alibaba-token-plan",
        "alibaba-token-plan-cn",
    ] {
        let mut qwen_body = json!({"model": "qwen3.6-plus", "messages": []});
        apply_profile_to_body(
            Some(profile),
            &mut qwen_body,
            "qwen3.6-plus",
            QWEN_BASE_URL,
            None,
        );
        assert_eq!(qwen_body["preserve_thinking"], json!(true), "{profile}");
        assert!(qwen_body.get("clear_thinking").is_none(), "{profile}");

        let mut glm_body = json!({"model": "glm-5", "messages": []});
        apply_profile_to_body(Some(profile), &mut glm_body, "glm-5", QWEN_BASE_URL, None);
        assert_eq!(glm_body["clear_thinking"], json!(false), "{profile}");
        assert!(glm_body.get("preserve_thinking").is_none(), "{profile}");

        let mut plain_body = json!({"model": "qwen3.5-plus", "messages": []});
        apply_profile_to_body(
            Some(profile),
            &mut plain_body,
            "qwen3.5-plus",
            QWEN_BASE_URL,
            None,
        );
        assert!(plain_body.get("preserve_thinking").is_none(), "{profile}");
        assert!(plain_body.get("clear_thinking").is_none(), "{profile}");
    }
}

#[test]
fn apply_profile_to_body_preserves_explicit_dashscope_thinking_override() {
    let mut overridden = json!({
        "model": "qwen3.6-plus",
        "messages": [],
        "preserve_thinking": false
    });
    apply_profile_to_body(
        Some("alibaba"),
        &mut overridden,
        "qwen3.6-plus",
        QWEN_BASE_URL,
        None,
    );
    assert_eq!(overridden["preserve_thinking"], json!(false));
}
