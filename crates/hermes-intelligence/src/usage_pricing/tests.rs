// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn anthropic_model_snapshot_ids_select_the_whole_version() {
    for (model, expected_read) in [
        ("claude-fable-5-2", 0.20),
        ("global.anthropic.claude-fable-5-2", 0.20),
        ("claude-fable-5-2@20261001", 0.20),
        ("anthropic/claude-mythos-5.1", 0.25),
        ("claude-fable-5-1-20261001", 0.25),
        ("claude-fable-5-20260101", 1.00),
        ("anthropic:claude-sonnet-5.5", 0.10),
        ("claude-sonnet-5", 0.20),
        ("claude-sonnet-4-latest", 0.30),
        ("anthropic.claude-haiku-4-5-20251001-v1:0", 0.10),
        ("us.anthropic.claude-haiku-4-5-20251001-v1:0", 0.10),
        ("ap.anthropic.claude-3-5-sonnet-20241022-v2:0", 0.30),
        ("apac.anthropic.claude-haiku-4-5-20251001-v1:0", 0.10),
        ("anthropic.claude-3-5-sonnet-20241022-v2:0", 0.30),
        ("claude-opus-5-5", 0.20),
        ("claude-opus-5", 0.50),
    ] {
        let entry = get_pricing_entry(model, Some("anthropic"), None)
            .unwrap_or_else(|| panic!("missing pricing for {model}"));
        assert_eq!(
            entry.cache_read_cost_per_million,
            Some(expected_read),
            "{model}"
        );
    }
    for model in [
        "claude-fable-5-20",
        "claude-opus-5-50",
        "other-claude-opus-5",
        "mars.anthropic.claude-opus-5",
    ] {
        assert!(
            get_pricing_entry(model, Some("anthropic"), None).is_none(),
            "{model}"
        );
    }
}

#[test]
fn anthropic_opus_and_sonnet_5_6_pricing_matches_official_rates() {
    for (model, expected) in [
        ("claude-opus-5-6", [4.0, 20.0, 0.20, 5.0]),
        ("us.anthropic.claude-opus-5-6", [4.0, 20.0, 0.20, 5.0]),
        (
            "us.anthropic.claude-opus-5-6-20261201-v1:0",
            [4.0, 20.0, 0.20, 5.0],
        ),
        ("global.anthropic.claude-opus-5-6", [4.0, 20.0, 0.20, 5.0]),
        ("claude-opus-5-6@20261201", [4.0, 20.0, 0.20, 5.0]),
        ("anthropic/claude-opus-5.6", [4.0, 20.0, 0.20, 5.0]),
        ("claude-opus-5.6", [4.0, 20.0, 0.20, 5.0]),
        ("claude-sonnet-5-6", [2.0, 10.0, 0.10, 2.50]),
        ("us.anthropic.claude-sonnet-5-6", [2.0, 10.0, 0.10, 2.50]),
        (
            "global.anthropic.claude-sonnet-5-6",
            [2.0, 10.0, 0.10, 2.50],
        ),
        ("claude-sonnet-5-6@20261201", [2.0, 10.0, 0.10, 2.50]),
        ("anthropic/claude-sonnet-5.6", [2.0, 10.0, 0.10, 2.50]),
        ("claude-sonnet-5.6", [2.0, 10.0, 0.10, 2.50]),
    ] {
        let entry = get_pricing_entry(model, Some("anthropic"), None)
            .unwrap_or_else(|| panic!("missing pricing for {model}"));
        let actual = [
            entry.input_cost_per_million,
            entry.output_cost_per_million,
            entry.cache_read_cost_per_million,
            entry.cache_write_cost_per_million,
        ];
        assert_eq!(actual, expected.map(Some), "{model}");
    }
    for model in ["claude-opus-5-60", "claude-sonnet-5-60"] {
        assert!(
            get_pricing_entry(model, Some("anthropic"), None).is_none(),
            "{model}"
        );
    }
}

#[test]
fn haiku_prompt_size_includes_all_cached_tokens_in_the_rate_tier() {
    let mut usage = CanonicalUsage {
        input_tokens: 10_000,
        cache_read_tokens: 80_000,
        cache_write_tokens: 10_000,
        output_tokens: 10_000,
        ..CanonicalUsage::default()
    };
    let estimate = |usage: &CanonicalUsage| {
        calculate_cost("claude-haiku-5-5", usage, Some("anthropic"), None)
            .amount_usd
            .expect("known Haiku pricing")
    };
    assert!((estimate(&usage) - 0.00805).abs() < 1e-9);
    usage.cache_read_tokens += 1;
    assert!((estimate(&usage) - 0.040_250_05).abs() < 1e-9);
}

#[test]
fn test_calculate_cost_openai_subscription_and_unknown() {
    let usage = CanonicalUsage {
        input_tokens: 1000,
        output_tokens: 500,
        request_count: 1,
        ..Default::default()
    };
    let luna = calculate_cost("gpt-6-luna", &usage, Some("openai"), None);
    assert!((luna.amount_usd.unwrap() - 0.00035).abs() < 1e-12);

    let openai = calculate_cost("gpt-4o", &usage, Some("openai"), None);
    assert_eq!(openai.status, CostStatus::Estimated);
    assert!(openai.amount_usd.expect("openai cost should exist") > 0.0);

    let sub = calculate_cost("gpt-4o", &usage, Some("openai-codex"), None);
    assert_eq!(sub.status, CostStatus::Included);
    assert_eq!(sub.amount_usd, Some(0.0));

    let unknown = calculate_cost(
        "unknown-model",
        &CanonicalUsage::default(),
        Some("unknown"),
        None,
    );
    assert_eq!(unknown.status, CostStatus::Unknown);
}

#[test]
fn test_format_cost_and_compact_labels() {
    assert_eq!(format_cost(0.0), "included");
    assert_eq!(format_cost(0.005), "~$0.0050");
    assert_eq!(format_cost(1.50), "~$1.50");

    assert_eq!(format_token_count_compact(500), "500");
    assert_eq!(format_token_count_compact(1500), "1.50K");
    assert_eq!(format_token_count_compact(15_000), "15.0K");
    assert_eq!(format_token_count_compact(150_000), "150K");
    assert_eq!(format_token_count_compact(1_500_000), "1.5M");
    assert_eq!(format_token_count_compact(1_000_000_000), "1.0B");

    for (seconds, label) in [
        (59.0, "59s"),
        (60.0, "1m"),
        (3600.0, "1h"),
        (3660.0, "1h 1m"),
        (86400.0, "1.0d"),
    ] {
        assert_eq!(format_duration_compact(seconds), label);
    }
}

#[test]
fn billing_routes_preserve_subscription_and_reject_openrouter_spoofs() {
    let model = "fixture-family/fixture-model";
    let route = resolve_billing_route(model, Some(" OpenAI-Codex "), None);
    assert_eq!(route.billing_mode, BillingMode::SubscriptionIncluded);
    assert_eq!(route.model, model);
    assert!(has_known_pricing(model, Some("openai-codex"), None));
    assert_eq!(get_pricing(model, Some("openai-codex"), None), (0.0, 0.0));

    for relay in [
        " HTTPS://OPENROUTER.AI/API/V1 ",
        "https://api.openrouter.ai/v1",
    ] {
        let route = resolve_billing_route(model, None, Some(relay));
        assert_eq!(route.provider, "openrouter");
        assert_eq!(route.billing_mode, BillingMode::ProviderModelsApi);
        assert_eq!(route.model, model);
        assert!(get_pricing_entry(model, None, Some(relay)).is_none());
        assert_eq!(get_pricing(model, None, Some(relay)), (0.0, 0.0));
    }

    let attacker = "attacker";
    let userinfo_relay = format!("https://{attacker}@openrouter.ai/api/v1");
    for spoof in [
        "https://evil.example/openrouter.ai",
        "https://openrouter.ai.evil.example/api/v1",
        "https://notopenrouter.ai/api/v1",
        "https://openrouter.ai./api/v1",
        "http://openrouter.ai/api/v1",
        userinfo_relay.as_str(),
    ] {
        let route = resolve_billing_route(model, None, Some(spoof));
        assert_eq!(
            route.billing_mode,
            BillingMode::Unknown,
            "spoofed OpenRouter URL must not route as OpenRouter: {spoof}"
        );
        assert_eq!(route.provider, "unknown");
    }
}

#[test]
fn gemini_helium_and_gemini_3x_4x_snapshot_catalog_prices() {
    let one_million_each = CanonicalUsage {
        input_tokens: 1_000_000,
        output_tokens: 1_000_000,
        cache_read_tokens: 1_000_000,
        request_count: 1,
        ..Default::default()
    };

    for (model, provider, base_url) in [
        ("gemini-helium", Some("google"), None),
        ("gemini-4-helium", Some("gemini"), None),
        ("google/gemini-helium", Some("vertex"), None),
        ("google/gemini-helium", Some("google-gemini"), None),
        ("google/gemini-helium", Some("google-vertex"), None),
        ("google/gemini-helium", Some("vertex-ai"), None),
        ("google/gemini-helium", Some("google-ai-studio"), None),
        ("google/gemini-helium", None, None),
        (
            "gemini-helium",
            None,
            Some("https://generativelanguage.googleapis.com/v1beta/openai"),
        ),
        (
            "google/gemini-helium",
            None,
            Some("https://aiplatform.googleapis.com/v1"),
        ),
        (
            "gemini-4-helium",
            None,
            Some("https://us-central1-aiplatform.googleapis.com/v1"),
        ),
    ] {
        let result = calculate_cost(model, &one_million_each, provider, base_url);
        assert_eq!(result.status, CostStatus::Estimated, "{model} {provider:?}");
        let usd = result
            .amount_usd
            .expect("Gemini Helium cost should resolve");
        assert!((usd - 9.075).abs() < 1e-9, "{model} got {usd}");
    }
}

#[test]
fn gemini_4_and_3x_models_resolve_exact_and_longest_substring_rates() {
    for (model, expected_in, expected_out, expected_cache) in [
        ("gemini-4-neon", 3.00, 15.0, 0.15),
        ("gemini-4-hydrogen", 1.50, 7.50, 0.075),
        ("gemini-4-carbon", 4.00, 20.0, 0.20),
        ("gemini-4-argon", 4.00, 20.0, 0.20),
        ("gemini-3.8-flash", 0.75, 3.75, 0.075),
        ("gemini-3.7-flash", 0.75, 3.75, 0.075),
        ("gemini-3.6-flash", 0.75, 3.75, 0.075),
        ("gemini-3.5-flash", 0.75, 3.75, 0.075),
        ("gemini-3.5-flash-lite", 0.30, 2.50, 0.03),
        ("gemini-3.1-pro", 2.00, 12.0, 0.20),
        ("gemini-3.1-pro-preview", 2.00, 12.0, 0.20),
        ("gemini-3.1-flash-lite", 0.25, 1.50, 0.025),
        ("gemini-3.1-flash-lite-preview", 0.25, 1.50, 0.025),
        ("gemini-3-pro-preview", 2.00, 12.0, 0.20),
        ("gemini-3-flash-preview", 0.50, 3.0, 0.05),
    ] {
        let entry = get_pricing_entry(model, Some("google"), None)
            .unwrap_or_else(|| panic!("missing pricing for {model}"));
        assert_eq!(entry.input_cost_per_million, Some(expected_in), "{model}");
        assert_eq!(entry.output_cost_per_million, Some(expected_out), "{model}");
        assert_eq!(
            entry.cache_read_cost_per_million,
            Some(expected_cache),
            "{model}"
        );
    }

    let lite_snapshot = get_pricing_entry("gemini-3.5-flash-lite-001", Some("google"), None)
        .expect("longest substring should pick flash-lite");
    assert_eq!(lite_snapshot.input_cost_per_million, Some(0.30));

    let spoof_route = resolve_billing_route(
        "google/gemini-helium",
        None,
        Some("https://evil.example/aiplatform.googleapis.com"),
    );
    assert_eq!(spoof_route.billing_mode, BillingMode::Unknown);
    assert_eq!(spoof_route.provider, "unknown");
}

#[test]
fn gemini_standard_text_cost_counts_cached_input_once() {
    let usage = normalize_usage(
        &serde_json::json!({
            "prompt_tokens": 1_000_000,
            "prompt_tokens_details": {"cached_tokens": 800_000},
            "completion_tokens": 100_000
        }),
        Some("google"),
        Some("chat_completions"),
    );
    for (model, usd) in [
        ("google/gemini-4-neon", 2.22),
        ("google/gemini-helium", 1.11),
        ("google/gemini-4-carbon", 2.96),
        ("google/gemini-4-argon", 2.96),
        ("google/gemini-3.6-flash", 0.585),
        ("google/gemini-3.5-flash", 0.585),
    ] {
        let result = calculate_cost(model, &usage, None, None);
        assert_eq!(result.status, CostStatus::Estimated, "{model}");
        assert!((result.amount_usd.unwrap() - usd).abs() < 1e-9, "{model}");
    }
}

#[test]
fn prefix_inference_supports_openai_and_anthropic_without_custom_base_url() {
    let openai = resolve_billing_route("openai/gpt-4o", None, None);
    assert_eq!(openai.provider, "openai");
    assert_eq!(openai.model, "gpt-4o");
    assert_eq!(openai.billing_mode, BillingMode::OfficialDocsSnapshot);

    let anthropic = resolve_billing_route("anthropic/claude-sonnet-4", None, None);
    assert_eq!(anthropic.provider, "anthropic");
    assert_eq!(anthropic.model, "claude-sonnet-4");
    assert_eq!(anthropic.billing_mode, BillingMode::OfficialDocsSnapshot);

    let unknown_prefix = resolve_billing_route("custom/model-x", None, None);
    assert_eq!(unknown_prefix.provider, "unknown");
    assert_eq!(unknown_prefix.model, "model-x");
    assert_eq!(unknown_prefix.billing_mode, BillingMode::Unknown);

    let api_slug = resolve_billing_route("gpt-4o", Some("openai-api"), None);
    assert_eq!(api_slug.provider, "openai");
    assert_eq!(api_slug.billing_mode, BillingMode::OfficialDocsSnapshot);

    let bare_unknown = resolve_billing_route("bare-unknown-model", None, None);
    assert_eq!(bare_unknown.provider, "unknown");
    assert_eq!(bare_unknown.model, "bare-unknown-model");
    assert_eq!(bare_unknown.billing_mode, BillingMode::Unknown);
}

#[test]
fn codex_responses_keep_cached_tokens_separate_from_uncached_input() {
    let raw = serde_json::json!({
        "input_tokens": 100,
        "output_tokens": 8,
        "input_tokens_details": { "cached_tokens": 12, "cache_creation_tokens": 5 }
    });
    let usage = normalize_usage(&raw, None, Some(" CODEX_RESPONSES "));
    assert_eq!(usage.input_tokens, 83);
    assert_eq!(usage.output_tokens, 8);
    assert_eq!(usage.cache_read_tokens, 12);
    assert_eq!(usage.cache_write_tokens, 5);
    assert_eq!(usage.request_count, 1);

    let raw = serde_json::json!({ "input_tokens": 21, "output_tokens": 3 });
    let usage = normalize_usage(&raw, None, Some("codex_responses"));
    assert_eq!(usage.input_tokens, 21);
    assert_eq!(usage.cache_read_tokens, 0);
    assert_eq!(usage.cache_write_tokens, 0);
}

#[test]
fn inconsistent_cache_totals_cannot_overflow_uncached_input_accounting() {
    for (mode, raw) in [
        (
            "codex_responses",
            serde_json::json!({
                "input_tokens": 10,
                "output_tokens": 2,
                "input_tokens_details": { "cached_tokens": u64::MAX, "cache_creation_tokens": 1 }
            }),
        ),
        (
            "chat_completions",
            serde_json::json!({
                "prompt_tokens": 10,
                "completion_tokens": 2,
                "prompt_tokens_details": { "cached_tokens": u64::MAX, "cache_write_tokens": 1 }
            }),
        ),
    ] {
        let usage = normalize_usage(&raw, None, Some(mode));
        assert_eq!(usage.input_tokens, 0, "{mode}");
        assert_eq!(usage.cache_read_tokens, u64::MAX, "{mode}");
        assert_eq!(usage.cache_write_tokens, 1, "{mode}");
        assert_eq!(usage.output_tokens, 2, "{mode}");
        assert_eq!(usage.prompt_tokens(), u64::MAX, "{mode}");
        assert_eq!(usage.total_tokens(), u64::MAX, "{mode}");
    }
}

#[test]
fn test_normalize_usage_anthropic_and_openai_variants() {
    let ant = serde_json::json!({
        "input_tokens": 1000,
        "output_tokens": 500,
        "cache_read_input_tokens": 2000,
        "cache_creation_input_tokens": 400,
    });
    let usage = normalize_usage(&ant, Some("anthropic"), Some("anthropic_messages"));
    assert_eq!(usage.input_tokens, 1000);
    assert_eq!(usage.output_tokens, 500);
    assert_eq!(usage.cache_read_tokens, 2000);
    assert_eq!(usage.cache_write_tokens, 400);
    assert_eq!(usage.prompt_tokens(), 3400);

    let oai = serde_json::json!({
        "prompt_tokens": 3000,
        "completion_tokens": 700,
        "prompt_tokens_details": { "cached_tokens": 1800 }
    });
    let usage = normalize_usage(&oai, Some("openai"), Some("chat_completions"));
    assert_eq!(usage.input_tokens, 1200);
    assert_eq!(usage.cache_read_tokens, 1800);
    assert_eq!(usage.output_tokens, 700);

    let top_level = serde_json::json!({
        "prompt_tokens": 1000,
        "completion_tokens": 200,
        "cache_read_input_tokens": 500,
        "cache_creation_input_tokens": 300
    });
    let usage = normalize_usage(&top_level, Some("openrouter"), Some("chat_completions"));
    assert_eq!(usage.cache_read_tokens, 500);
    assert_eq!(usage.cache_write_tokens, 300);
    assert_eq!(usage.input_tokens, 200);

    let nested = serde_json::json!({
        "prompt_tokens": 1000,
        "completion_tokens": 200,
        "prompt_tokens_details": { "cached_tokens": 600, "cache_write_tokens": 150 },
        "cache_read_input_tokens": 999,
        "cache_creation_input_tokens": 999
    });
    let usage = normalize_usage(&nested, Some("openrouter"), Some("chat_completions"));
    assert_eq!(usage.cache_read_tokens, 600);
    assert_eq!(usage.cache_write_tokens, 150);
    assert_eq!(usage.input_tokens, 250);
}

#[test]
fn test_pinned_gemini_2_5_pro_and_deepseek_v4_pro() {
    for (cache_read_tokens, cache_write_tokens) in [(100, 0), (0, 100)] {
        let usage = CanonicalUsage {
            input_tokens: 1000,
            output_tokens: 500,
            cache_read_tokens,
            cache_write_tokens,
            request_count: 1,
            ..Default::default()
        };
        let result = calculate_cost("gemini-2.5-pro", &usage, Some("google"), None);
        assert_eq!(result.status, CostStatus::Unknown);
        assert_eq!(result.amount_usd, None);
    }

    let ds = get_pricing_entry("deepseek-v4-pro", Some("deepseek"), None)
        .expect("deepseek-v4-pro should exist");
    assert_eq!(ds.input_cost_per_million, Some(1.32));
    assert_eq!(ds.output_cost_per_million, Some(3.96));
    assert_eq!(ds.cache_read_cost_per_million, Some(0.044));
    assert!(has_known_pricing("deepseek-flash", Some("deepseek"), None));

    let ds_usage = CanonicalUsage {
        input_tokens: 1_000_000,
        output_tokens: 500_000,
        request_count: 1,
        ..Default::default()
    };
    let ds_cost = calculate_cost("deepseek-v4-pro", &ds_usage, Some("deepseek"), None);
    assert_eq!(ds_cost.status, CostStatus::Estimated);
    assert_eq!(ds_cost.amount_usd, Some(3.30));
}

#[test]
fn nodecode_cyber_is_priced_at_its_higher_cached_rate() {
    let entry = get_pricing_entry("nodecode-cyber-v1", Some("nodecode"), None)
        .expect("nodecode-cyber-v1 should exist");
    assert_eq!(entry.input_cost_per_million, Some(0.33));
    assert_eq!(entry.output_cost_per_million, Some(1.32));
    assert_eq!(entry.cache_read_cost_per_million, Some(0.036));
}

#[test]
fn test_has_known_pricing_and_per_request_fee() {
    assert!(has_known_pricing("gpt-4o", Some("openai"), None));
    assert!(has_known_pricing(
        "claude-sonnet-4-20250514",
        Some("anthropic"),
        None
    ));
    assert!(!has_known_pricing("unknown-model", Some("unknown"), None));

    let fee_entry = PricingEntry {
        input_cost_per_million: None,
        output_cost_per_million: None,
        cache_read_cost_per_million: None,
        cache_write_cost_per_million: None,
        request_cost: Some(0.05),
        source: CostSource::OfficialDocsSnapshot,
    };
    let fee_usage = CanonicalUsage {
        request_count: 2,
        ..Default::default()
    };
    let fee_result = calculate_cost_for_entry(&fee_entry, &fee_usage);
    assert_eq!(fee_result.status, CostStatus::Estimated);
    assert_eq!(fee_result.amount_usd, Some(0.1));
}
