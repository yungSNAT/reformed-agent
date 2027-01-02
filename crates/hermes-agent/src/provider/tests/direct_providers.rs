// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn direct_provider_body(profile: &str, model: &str, extra_body: Option<&Value>) -> Value {
    let provider = GenericProvider::new("https://example.invalid/v1", "key", model)
        .with_provider_profile(profile);
    let messages = vec![Message::user("hello")];
    provider.chat_request_body(ChatRequestParams {
        messages: &messages,
        tools: &[],
        max_tokens: None,
        temperature: None,
        effective_model: model,
        extra_body,
        stream: false,
    })
}

#[test]
fn aiapi_network_turns_thinking_off_only_for_short_answers() {
    let sent = |profile: &str, model: &str, max_tokens: Option<u32>, extra: Option<&Value>| {
        GenericProvider::new("https://example.invalid/v1", "key", model)
            .with_provider_profile(profile)
            .chat_request_body(ChatRequestParams {
                messages: &[Message::user("hello")],
                tools: &[],
                max_tokens,
                temperature: None,
                effective_model: model,
                extra_body: extra,
                stream: false,
            })
            .get("reasoning_effort")
            .cloned()
    };
    for model in ["deepseek-v4.1-flash", "glm-5.3-flash", "gpt-6.1-terra"] {
        assert_eq!(sent("aiapi-network", model, Some(32), None), Some("none".into()), "{model}");
    }
    let flash = "deepseek-v4.1-flash";
    let high = serde_json::json!({"reasoning_effort": "high"});
    assert_eq!(sent("aiapi-network", flash, Some(32), Some(&high)), Some("high".into()));
    assert_eq!(sent("aiapi-network", flash, None, None), None);
    assert_eq!(sent("aiapi-network", flash, Some(8192), None), None);
    assert_eq!(sent("aiapi-network", "another-model", Some(32), None), None);
    assert_eq!(sent("trustedrouter", flash, Some(32), None), None);
}

#[test]
fn deepinfra_fireworks_and_upstage_resolve_to_their_own_endpoints() {
    use crate::provider_profiles::{normalize_runtime_provider_name, provider_default_base_url};
    const DEEPINFRA_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";
    const FIREWORKS_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";
    const UPSTAGE_BASE_URL: &str = "https://api.upstage.ai/v1";
    let cases = [
        ("deepinfra", "deepinfra", DEEPINFRA_BASE_URL, "DEEPINFRA_API_KEY"),
        ("deep-infra", "deepinfra", DEEPINFRA_BASE_URL, "DEEPINFRA_API_KEY"),
        ("fireworks", "fireworks", FIREWORKS_BASE_URL, "FIREWORKS_API_KEY"),
        ("fw", "fireworks", FIREWORKS_BASE_URL, "FIREWORKS_API_KEY"),
        ("upstage", "upstage", UPSTAGE_BASE_URL, "UPSTAGE_API_KEY"),
        ("solar", "upstage", UPSTAGE_BASE_URL, "UPSTAGE_API_KEY"),
    ];
    for (alias, canonical, base_url, key_var) in cases {
        assert_eq!(normalize_runtime_provider_name(alias), canonical, "{alias}");
        assert_eq!(hermes_core::providers::canonical_provider_id(alias), canonical);
        assert_eq!(provider_default_base_url(alias), Some(base_url), "{alias}");
        assert_eq!(
            hermes_core::providers::provider_api_key_env_vars(alias, canonical),
            &[key_var],
            "{alias}"
        );
    }
    assert_eq!(
        crate::provider_profiles::canonical_provider_profile_id("fireworks-ai"),
        Some("fireworks")
    );
}

#[test]
fn deepinfra_sends_top_level_effort_and_none_to_switch_off() {
    let body = direct_provider_body(
        "deepinfra",
        "deepseek-ai/DeepSeek-V4-Flash",
        Some(&serde_json::json!({"reasoning": {"effort": "ultra"}})),
    );
    assert_eq!(body["reasoning_effort"], "max");
    assert!(body.get("reasoning").is_none());

    let off = direct_provider_body(
        "deepinfra",
        "zai-org/GLM-5.2",
        Some(&serde_json::json!({"reasoning_config": {"enabled": false}})),
    );
    assert_eq!(off["reasoning_effort"], "none");

    let unset = direct_provider_body("deepinfra", "zai-org/GLM-5.2", None);
    assert!(unset.get("reasoning_effort").is_none());
    assert!(unset.get("reasoning").is_none());
}

/// What `reasoning.enabled = false` puts in the request, for each provider and model
/// `/reasoning none` accepts, and that a model it refuses is sent no off switch.
#[test]
fn reasoning_off_reaches_only_the_models_that_take_it() {
    use crate::provider_profiles::{can_turn_reasoning_off, record_reka_reasoning_levels};
    const GO: &str = "https://opencode.ai/zen/go/v1";
    const MINIMAX: &str = "https://api.minimax.io/v1";
    const ANY: &str = "https://example.invalid/v1";
    record_reka_reasoning_levels("fixture-reka-off-no-levels", &[]);
    let body = |provider: &str, model: &str, base_url: &str| {
        GenericProvider::new(base_url, "key", model)
            .with_provider_profile(provider)
            .chat_request_body(ChatRequestParams {
                messages: &[Message::user("hello")],
                tools: &[],
                max_tokens: None,
                temperature: None,
                effective_model: model,
                extra_body: Some(&serde_json::json!({"reasoning": {"enabled": false}})),
                stream: false,
            })
    };
    let controls = |body: &Value| {
        let mut sent = body.clone();
        sent.as_object_mut()
            .unwrap()
            .retain(|key, _| matches!(key.as_str(), "reasoning" | "reasoning_effort" | "thinking"));
        sent
    };
    let thinking_off = serde_json::json!({"thinking": {"type": "disabled"}});
    let effort_none = serde_json::json!({"reasoning_effort": "none"});
    let reasoning_off = serde_json::json!({"reasoning": {"enabled": false}});
    let nothing = serde_json::json!({});
    for (provider, model, base_url, sent) in [
        ("deepseek", "deepseek-v4-flash", ANY, &thinking_off),
        ("deepseek", "deepseek-flash", ANY, &thinking_off),
        ("deepseek", "deepseek-v3.2", ANY, &nothing),
        ("kimi", "kimi-k2.6", ANY, &thinking_off),
        ("minimax", "MiniMax-M3", MINIMAX, &thinking_off),
        ("opencode-go", "kimi-k2.6", GO, &thinking_off),
        ("opencode-go", "deepseek-v4-pro", GO, &thinking_off),
        ("deepinfra", "zai-org/GLM-5.2", ANY, &effort_none),
        ("reka", "qwen3.8-27b", ANY, &effort_none),
        ("fireworks", "accounts/fireworks/models/glm-5p2", ANY, &effort_none),
        ("upstage", "solar-pro-4", ANY, &nothing),
        ("openrouter", "deepseek/deepseek-v4-pro", ANY, &reasoning_off),
        ("openrouter", "google/gemini-3-flash-preview", ANY, &reasoning_off),
        ("openrouter", "google/gemini-3.1-flash-lite", ANY, &reasoning_off),
        ("openrouter", "anthropic/claude-opus-4.7", ANY, &reasoning_off),
        ("openrouter", "anthropic/claude-sonnet-5", ANY, &reasoning_off),
        ("openrouter", "anthropic/claude-opus-5:batch", ANY, &reasoning_off),
    ] {
        assert!(can_turn_reasoning_off(provider, model, Some(base_url)), "{provider}:{model}");
        assert_eq!(controls(&body(provider, model, base_url)), *sent, "{provider}:{model}");
    }

    // A retired name goes out as `deepseek-flash`, which takes the switch.
    assert!(can_turn_reasoning_off("deepseek", "deepseek-chat", None));

    // Off stored for one model must not reach another of the same provider that refuses it.
    for (provider, model, base_url) in [
        ("kimi", "kimi-k3", ANY),
        ("kimi", "kimi-k2.7-code", ANY),
        ("kimi", "k3.1-pro", ANY),
        ("minimax", "MiniMax-M4", MINIMAX),
        ("minimax", "MiniMax-M2.7", MINIMAX),
        ("minimax", "MiniMax-M3", ANY),
        ("opencode-go", "kimi-k2.7-code", GO),
        ("opencode-go", "glm-5.1", GO),
        ("deepinfra", "openai/gpt-oss-120b", ANY),
        ("fireworks", "accounts/fireworks/models/gpt-oss-120b", ANY),
        ("fireworks", "accounts/fireworks/models/minimax-m2p5", ANY),
        ("reka", "fixture-reka-off-no-levels", ANY),
        ("deepseek", "deepseek-coder", ANY),
        ("openrouter", "anthropic/claude-opus-5.5", ANY),
        ("openrouter", "anthropic/claude-sonnet-5.6", ANY),
        ("openrouter", "google/gemini-3.5-flash", ANY),
        ("openrouter", "google/gemini-3.1-pro-preview", ANY),
        ("nous", "nousresearch/hermes-4-70b", ANY),
    ] {
        assert!(!can_turn_reasoning_off(provider, model, Some(base_url)), "{provider}:{model}");
        let sent = controls(&body(provider, model, base_url));
        assert!(sent.get("reasoning").is_none(), "{provider}:{model}: {sent}");
        assert_ne!(sent["reasoning_effort"], "none", "{provider}:{model}");
        assert_ne!(sent["thinking"]["type"], "disabled", "{provider}:{model}");
    }

    // These would be sent the `reasoning` object as it is, or have no switch in this client.
    for provider in [
        "openai", "openai-codex", "anthropic", "bedrock", "gemini", "vertex", "qwen", "copilot",
        "xai", "nvidia", "together", "coreweave", "bf16", "trustedrouter", "aiapi-network", "custom", "ollama-local", "moa",
    ] {
        assert!(!can_turn_reasoning_off(provider, "m", Some(ANY)), "{provider}");
    }
}

#[test]
fn fireworks_never_sends_a_nested_reasoning_object() {
    let body = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning": {"effort": "high"}})),
    );
    assert_eq!(body["reasoning_effort"], "high");
    assert!(body.get("reasoning").is_none());

    let off = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/glm-5p2",
        Some(&serde_json::json!({"reasoning": {"enabled": false, "effort": "high"}})),
    );
    assert_eq!(off["reasoning_effort"], "none");
    assert!(off.get("reasoning_config").is_none());

    // Upstream passes Fireworks the effort as written.
    let verbatim = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning_config": {"effort": " Future "}})),
    );
    assert_eq!(verbatim["reasoning_effort"], " Future ");
    assert!(verbatim.get("reasoning_config").is_none());

    let empty = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning_config": {"effort": ""}})),
    );
    assert!(empty.get("reasoning_effort").is_none());

    // The port-level `reasoning_effort` extra still applies when the
    // nested config sets no effort.
    let top_level = direct_provider_body(
        "fireworks",
        "accounts/fireworks/models/kimi-k2p6",
        Some(&serde_json::json!({"reasoning_config": {}, "reasoning_effort": "high"})),
    );
    assert_eq!(top_level["reasoning_effort"], "high");
    assert!(top_level.get("reasoning_config").is_none());
}

#[test]
fn upstage_defaults_reasoning_on_and_skips_models_without_it() {
    let unset = direct_provider_body("upstage", "solar-pro3", None);
    assert_eq!(unset["reasoning_effort"], "medium");

    let strongest = direct_provider_body(
        "solar",
        "solar-pro3",
        Some(&serde_json::json!({"reasoning": {"effort": "xhigh"}})),
    );
    assert_eq!(strongest["reasoning_effort"], "high");
    assert!(strongest.get("reasoning").is_none());

    let unknown = direct_provider_body(
        "upstage",
        "solar-pro3",
        Some(&serde_json::json!({"reasoning_effort": "turbo"})),
    );
    assert_eq!(unknown["reasoning_effort"], "high");

    for extra in [
        serde_json::json!({"reasoning": {"effort": "minimal"}}),
        serde_json::json!({"reasoning_config": {"enabled": false}}),
    ] {
        let body = direct_provider_body("upstage", "solar-pro3", Some(&extra));
        assert!(body.get("reasoning_effort").is_none(), "{extra}");
    }
    for model in ["solar-mini", "solar-mini-250127", "SYN-PRO"] {
        let body = direct_provider_body("upstage", model, None);
        assert!(body.get("reasoning_effort").is_none(), "{model}");
    }
    let not_mini = direct_provider_body("upstage", "solar-minix", None);
    assert_eq!(not_mini["reasoning_effort"], "medium");
}

#[test]
fn fireworks_requests_carry_upstreams_attribution_headers() {
    let header_of = |profile: &str, name: &str| {
        let provider = GenericProvider::new("https://example.invalid/v1", "key", "m")
            .with_provider_profile(profile);
        let request = provider
            .build_request(
                &Client::new(),
                "https://example.invalid/v1/chat/completions",
                "key",
                &serde_json::json!({}),
            )
            .build()
            .expect("request");
        request
            .headers()
            .get(name)
            .map(|value| value.to_str().unwrap().to_string())
    };
    for profile in ["fireworks", "fw"] {
        assert_eq!(
            header_of(profile, "HTTP-Referer").as_deref(),
            Some("https://hermes-agent.nousresearch.com")
        );
        assert_eq!(header_of(profile, "X-Title").as_deref(), Some("Hermes Agent"));
        assert_eq!(
            header_of(profile, "User-Agent"),
            Some(format!("HermesAgent/{}", env!("CARGO_PKG_VERSION")))
        );
    }
    for profile in ["deepinfra", "upstage", "openrouter"] {
        assert_eq!(header_of(profile, "X-Title"), None, "{profile}");
    }
    // TrustedRouter gets this app's own name and nothing else.
    for profile in ["trustedrouter", "trusted-router"] {
        assert_eq!(header_of(profile, "X-Title").as_deref(), Some("Reformed Agent"));
        assert_eq!(header_of(profile, "HTTP-Referer"), None);
        assert_eq!(header_of(profile, "User-Agent"), None);
    }
}

#[test]
fn gmi_and_xai_requests_carry_upstreams_user_agents() {
    let user_agent = |profile: &str| {
        let provider = GenericProvider::new("https://example.invalid/v1", "key", "m")
            .with_provider_profile(profile);
        let request = provider
            .build_request(
                &Client::new(),
                "https://example.invalid/v1/chat/completions",
                "key",
                &serde_json::json!({}),
            )
            .build()
            .expect("request");
        request
            .headers()
            .get("User-Agent")
            .map(|value| value.to_str().unwrap().to_string())
    };
    for profile in ["gmi", "gmi-cloud", "gmicloud"] {
        assert_eq!(
            user_agent(profile),
            Some(format!("HermesAgent/{}", env!("CARGO_PKG_VERSION"))),
            "{profile}"
        );
    }
    for profile in ["xai", "grok", "x-ai", "x.ai"] {
        assert_eq!(
            user_agent(profile),
            Some(format!("Hermes-Agent/{}", env!("CARGO_PKG_VERSION"))),
            "{profile}"
        );
    }
    for profile in ["together", "together-ai", "togetherai"] {
        assert_eq!(
            user_agent(profile).as_deref(),
            Some("HermesAgent (hermes-together-provider)"),
            "{profile}"
        );
    }
    assert_eq!(user_agent("deepinfra"), None);
    assert_eq!(user_agent("coreweave"), None);
    assert_eq!(user_agent("reka"), None);
    assert_eq!(user_agent("bf16"), None);
    assert_eq!(user_agent("bf16.ai"), None);
}

#[test]
fn auxiliary_gmi_and_xai_requests_carry_upstreams_user_agents() {
    let user_agent = |label: &str| {
        let provider = crate::auxiliary_builder::direct_key_provider(
            label,
            "https://example.invalid/v1",
            "key",
            "m",
        );
        let request = provider
            .build_request(
                &Client::new(),
                "https://example.invalid/v1/chat/completions",
                "key",
                &serde_json::json!({}),
            )
            .build()
            .expect("request");
        request
            .headers()
            .get("User-Agent")
            .map(|value| value.to_str().unwrap().to_string())
    };
    assert_eq!(
        user_agent("gmi"),
        Some(format!("HermesAgent/{}", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(
        user_agent("xai"),
        Some(format!("Hermes-Agent/{}", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(
        user_agent("together").as_deref(),
        Some("HermesAgent (hermes-together-provider)")
    );
    // Other profiles' request shaping stays off in the auxiliary chain.
    assert_eq!(user_agent("fireworks"), None);
}

#[test]
fn nvidia_tool_messages_drop_name_and_tool_name() {
    let tool_result = Message {
        name: Some("terminal".to_string()),
        ..Message::tool_result("call-1", "done")
    };
    let messages = vec![
        Message {
            name: Some("ryan".to_string()),
            ..Message::user("hello")
        },
        tool_result,
    ];
    let body_for = |profile: &str| {
        GenericProvider::new("https://example.invalid/v1", "key", "m")
            .with_provider_profile(profile)
            .chat_request_body(ChatRequestParams {
                messages: &messages,
                tools: &[],
                max_tokens: None,
                temperature: None,
                effective_model: "nvidia/llama-3.3-70b-instruct",
                extra_body: None,
                stream: false,
            })
    };
    for profile in ["nvidia", "nvidia-nim", "nim", "build-nvidia", "nemotron"] {
        let body = body_for(profile);
        let tool = &body["messages"][1];
        assert_eq!(tool["role"], "tool", "{profile}");
        assert_eq!(tool["tool_call_id"], "call-1", "{profile}");
        assert!(tool.get("name").is_none(), "{profile}: {tool}");
        assert!(tool.get("tool_name").is_none(), "{profile}: {tool}");
        assert_eq!(body["messages"][0]["name"], "ryan", "{profile}");
    }
    assert_eq!(body_for("openrouter")["messages"][1]["name"], "terminal");
}

#[test]
fn reka_sends_a_top_level_effort_only_for_hermes_levels() {
    let body = |extra: serde_json::Value| {
        direct_provider_body("reka", "qwen3.8-27b", Some(&extra))
    };
    for (extra, expected) in [
        (serde_json::json!({"reasoning_config": {"effort": " High "}}), "high"),
        (serde_json::json!({"reasoning": {"effort": "minimal"}}), "minimal"),
        (serde_json::json!({"reasoning_config": {"effort": "xhigh"}}), "xhigh"),
        (serde_json::json!({"reasoning_config": {"effort": "max"}}), "max"),
        // Reka has no `ultra`; its strongest level goes instead.
        (serde_json::json!({"reasoning_config": {"effort": "ultra"}}), "max"),
        (serde_json::json!({"reasoning_config": {"effort": "none"}}), "none"),
        (serde_json::json!({"reasoning_config": {"enabled": false, "effort": "high"}}), "none"),
        (serde_json::json!({"reasoning_effort": "low"}), "low"),
    ] {
        let sent = body(extra.clone());
        assert_eq!(sent["reasoning_effort"], expected, "{extra}");
        assert!(sent.get("reasoning").is_none(), "{extra}");
        assert!(sent.get("reasoning_config").is_none(), "{extra}");
    }
    for extra in [
        serde_json::json!({}),
        serde_json::json!({"reasoning_config": {"enabled": true}}),
        serde_json::json!({"reasoning_config": {"effort": "turbo"}}),
        serde_json::json!({"reasoning_config": {"effort": ""}}),
    ] {
        let sent = body(extra.clone());
        assert!(sent.get("reasoning_effort").is_none(), "{extra}");
        assert!(sent.get("reasoning").is_none(), "{extra}");
    }
    let unset = direct_provider_body("reka-ai", "qwen3.8-27b", None);
    assert!(unset.get("reasoning_effort").is_none());
}

#[test]
fn coreweave_and_together_pass_reasoning_through_unchanged() {
    let extra = serde_json::json!({"reasoning_effort": "high"});
    for profile in ["coreweave", "together", "bf16", "bf16.ai", "bf16-ai", "trustedrouter", "aiapi-network"] {
        let sent = direct_provider_body(profile, "m", Some(&extra));
        assert_eq!(sent["reasoning_effort"], "high", "{profile}");
    }
    let nested = serde_json::json!({"reasoning": {"effort": "high"}});
    let sent = direct_provider_body("trustedrouter", "m", Some(&nested));
    assert_eq!(sent["reasoning"], nested["reasoning"]);
}

#[test]
fn reka_sends_no_effort_to_a_model_that_declares_no_levels() {
    use crate::provider_profiles::record_reka_reasoning_levels;
    let extra = serde_json::json!({"reasoning_config": {"effort": "high"}});
    let sent = |model: &str| direct_provider_body("reka", model, Some(&extra));
    // Fixture model ids unique to this test: the record is process-wide.
    record_reka_reasoning_levels("fixture-reka-no-levels", &[]);
    record_reka_reasoning_levels("fixture-reka-unknown-levels", &["turbo"]);
    record_reka_reasoning_levels("fixture-reka-levels", &["low", "high"]);
    assert!(sent("fixture-reka-no-levels").get("reasoning_effort").is_none());
    assert!(sent("fixture-reka-no-levels").get("reasoning").is_none());
    assert!(sent("fixture-reka-unknown-levels")
        .get("reasoning_effort")
        .is_none());
    assert_eq!(sent("fixture-reka-levels")["reasoning_effort"], "high");
    // A later listing that declares levels lifts the rule.
    record_reka_reasoning_levels("fixture-reka-unknown-levels", &["none"]);
    assert_eq!(sent("fixture-reka-unknown-levels")["reasoning_effort"], "high");
    // DeepInfra never consults Reka's record.
    let deepinfra = direct_provider_body("deepinfra", "fixture-reka-no-levels", Some(&extra));
    assert_eq!(deepinfra["reasoning_effort"], "high");
}

#[test]
fn dashscope_profiles_shape_preserve_thinking_request_body() {
    let qwen_model = "qwen3.7-plus";
    let qwen = direct_provider_body("dashscope-token-plan", qwen_model, None);
    assert_eq!(qwen["preserve_thinking"], true);
    assert!(qwen.get("clear_thinking").is_none());

    let glm_model = "glm-5";
    let glm = direct_provider_body("alibaba-token-plan-cn", glm_model, None);
    assert_eq!(glm["clear_thinking"], false);
    assert!(glm.get("preserve_thinking").is_none());

    let override_extra = serde_json::json!({"preserve_thinking": false});
    let overridden = direct_provider_body("alibaba-cn", "qwen3.6-plus", Some(&override_extra));
    assert_eq!(overridden["preserve_thinking"], false);
}
