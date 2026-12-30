// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeSet;

use super::*;

#[test]
fn luna_default_keeps_explicit_settings_and_other_models() {
    let mut body = serde_json::json!({
        "model": "openai/gpt-6-luna", "reasoning_effort": "high",
        "max_tokens": 32, "max_completion_tokens": 64, "temperature": 0.1, "top_p": 0.5,
    });
    apply_luna_chat_settings(&mut body);
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(body["max_completion_tokens"], 64);
    assert!(body.get("temperature").is_none());
    assert!(body.get("top_p").is_none());
    assert!(body.get("max_tokens").is_none());
    for model in ["gpt-4o", "other/gpt-6-luna", "gpt-6-luna-custom"] {
        let mut body = serde_json::json!({"model": model, "max_tokens": 16});
        let original = body.clone();
        apply_luna_chat_settings(&mut body);
        assert_eq!(body, original);
    }
    let entry = lookup_model_capability("openai/gpt-6-luna").unwrap();
    assert!(entry.supports_tools && entry.modalities.contains(&Modality::Image));
}

#[test]
fn luna_keeps_sampling_settings_only_for_the_plain_name_without_reasoning() {
    // OpenRouter, which uses the qualified name, lists no sampling settings for this model.
    for (model, effort, kept) in [
        ("gpt-6-luna", "none", true),
        ("gpt-6-luna", "low", false),
        ("openai/gpt-6-luna", "none", false),
    ] {
        let mut body = serde_json::json!({
            "model": model, "temperature": 0.1, "top_p": 0.5, "logprobs": true, "top_logprobs": 2,
        });
        if effort != "none" {
            body["reasoning_effort"] = effort.into();
        }
        apply_luna_chat_settings(&mut body);
        assert_eq!(body["reasoning_effort"], effort);
        for field in ["temperature", "top_p", "logprobs", "top_logprobs"] {
            assert_eq!(body.get(field).is_some(), kept, "{model} {effort} {field}");
        }
    }
}

#[test]
fn luna_sends_one_effort_and_a_chosen_one_wins() {
    let (plain, qualified) = ("gpt-6-luna", "openai/gpt-6-luna");
    let high = serde_json::json!({"effort": "high"});
    let off = serde_json::json!({"enabled": false, "effort": "high"});
    let budget = serde_json::json!({"max_tokens": 5});
    let (no_tools, tools) = (
        serde_json::json!([]),
        serde_json::json!([{"type": "function"}]),
    );
    for (model, reasoning, tools, effort, nested, samples) in [
        (plain, &high, &no_tools, "high", false, false),
        (plain, &high, &tools, "none", false, true),
        (plain, &off, &no_tools, "none", false, true),
        (plain, &budget, &no_tools, "low", false, false),
        (plain, &budget, &tools, "none", false, true),
        (qualified, &high, &tools, "", true, false),
        (qualified, &off, &no_tools, "", true, false),
    ] {
        let mut body = serde_json::json!({
            "model": model, "reasoning": reasoning, "reasoning_effort": "low", "temperature": 0.1,
            "tools": tools,
        });
        apply_luna_chat_settings(&mut body);
        let label = format!("{model} {reasoning} {tools}");
        assert_eq!(
            body["reasoning_effort"].as_str().unwrap_or(""),
            effort,
            "{label}"
        );
        assert_eq!(
            body.get("reasoning"),
            nested.then_some(reasoning),
            "{label}"
        );
        assert_eq!(body.get("temperature").is_some(), samples, "{label}");
    }
}

#[test]
fn canonical_ids_and_aliases_are_globally_unique() {
    let mut seen = BTreeSet::new();
    for e in MODEL_CAPABILITIES {
        assert!(
            seen.insert(e.canonical_id.to_ascii_lowercase()),
            "duplicate canonical id: {}",
            e.canonical_id
        );
        for alias in e.aliases {
            assert!(
                seen.insert(alias.to_ascii_lowercase()),
                "duplicate alias: {alias}"
            );
        }
    }
    assert_ne!(
        lookup_model_capability("gpt-5-mini")
            .expect("gpt-5-mini")
            .canonical_id,
        lookup_model_capability("gpt-5.4-mini")
            .expect("gpt-5.4-mini")
            .canonical_id
    );
}

#[test]
fn rejects_unknown_nested_and_conflicting_provider_prefixes() {
    assert_eq!(lookup_model_capability(""), None);
    assert_eq!(lookup_model_capability("invalid/gpt-5.4"), None);
    assert_eq!(lookup_model_capability("anthropic/gpt-5.4"), None);
    assert_eq!(lookup_model_capability("openai/nested/gpt-5.4"), None);
    assert!(!is_model_available_on_provider("invalid/gpt-5.4", "openai"));
    assert!(!is_model_available_on_provider(
        "anthropic/gpt-5.4",
        "openai"
    ));
    assert!(!is_model_available_on_provider(
        "openai/nested/gpt-5.4",
        "openai"
    ));
    assert!(is_model_available_on_provider("openai/gpt-5.4", "openai"));
    assert!(is_model_available_on_provider(
        "claude-opus-4.6",
        "anthropic"
    ));
    assert!(!is_model_available_on_provider("unknown-model", "openai"));

    assert!(matches!(
        validate_reasoning_effort("invalid/gpt-5.4", "openai", "high", true),
        Err(ReasoningEffortError::MalformedModelId { .. })
    ));
    assert!(matches!(
        validate_reasoning_effort("anthropic/gpt-5.4", "openai", "high", true),
        Err(ReasoningEffortError::ConflictingProviderPrefix { .. })
    ));
}

#[test]
fn enforces_provider_specific_reasoning_scales_and_verification_modes() {
    // Bedrock supports "max" on Claude 4.6, OpenRouter supports "xhigh" on GPT-5.4,
    // and per-provider capability slices enforce distinct reasoning scales where they differ.
    let ok_anth = validate_reasoning_effort("anthropic/claude-opus-4.6", "anthropic", "max", true)
        .expect("anthropic supports max");
    assert_eq!(ok_anth.entry.canonical_id, "claude-opus-4-6");
    assert!(ok_anth.verified);
    assert!(validate_reasoning_effort("claude-opus-4-6", "bedrock", "max", true).is_ok());
    assert!(validate_reasoning_effort("gpt-5.4", "openrouter", "xhigh", true).is_ok());

    assert!(validate_reasoning_effort("qwen3-235b", "ollama", "on", false).is_ok());
    let err_ollama = validate_reasoning_effort("qwen3-235b", "ollama", "xhigh", false)
        .expect_err("ollama qwen slice rejects xhigh");
    assert!(matches!(
        err_ollama,
        ReasoningEffortError::UnsupportedEffort { .. }
    ));

    // Unverified model: rejected under strict mode, marked verified=false under advisory mode.
    let strict_err = validate_reasoning_effort("qwen3-235b", "qwen", "on", true)
        .expect_err("strict rejects unverified");
    assert!(matches!(
        strict_err,
        ReasoningEffortError::UnverifiedMetadata { .. }
    ));
    let adv_ok = validate_reasoning_effort("qwen3-235b", "qwen", "on", false)
        .expect("advisory allows unverified");
    assert!(!adv_ok.verified);

    let unknown =
        validate_reasoning_effort("no-such-model", "openai", "high", true).expect_err("unknown");
    let unavail =
        validate_reasoning_effort("gpt-5.4", "anthropic", "high", true).expect_err("unavailable");

    for err in [
        ReasoningEffortError::MalformedModelId {
            model: "bad/x".into(),
        },
        ReasoningEffortError::ConflictingProviderPrefix {
            model: "anthropic/gpt-5.4".into(),
            prefix: "anthropic".into(),
            provider: "openai".into(),
        },
        unknown,
        unavail,
        err_ollama,
        strict_err,
    ] {
        assert!(!err.to_string().is_empty());
    }
}
