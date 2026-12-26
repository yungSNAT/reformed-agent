// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

fn reasoning_display_flag() -> &'static std::sync::atomic::AtomicBool {
    static SHOW_REASONING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    &SHOW_REASONING
}

fn reasoning_full_flag() -> &'static std::sync::atomic::AtomicBool {
    static FULL_REASONING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    &FULL_REASONING
}

fn set_reasoning_display(enabled: bool) {
    reasoning_display_flag().store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn set_reasoning_full(enabled: bool) {
    reasoning_full_flag().store(enabled, std::sync::atomic::Ordering::Relaxed);
}

fn toggle_reasoning_display() -> bool {
    let prev = reasoning_display_flag().fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
    !prev
}

fn reasoning_display_enabled() -> bool {
    reasoning_display_flag().load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn reasoning_full_enabled() -> bool {
    reasoning_full_flag().load(std::sync::atomic::Ordering::Relaxed)
}

fn parse_reasoning_effort(raw: &str) -> Result<Option<&'static str>, AgentError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" | "min" => Ok(Some("minimal")),
        "low" => Ok(Some("low")),
        "medium" | "med" => Ok(Some("medium")),
        "high" => Ok(Some("high")),
        "xhigh" | "max" => Ok(Some("xhigh")),
        "none" => Ok(Some("none")),
        "auto" | "default" | "clear" | "reset" => Ok(None),
        other => Err(AgentError::Config(format!(
            "Unknown reasoning effort '{}'. Use one of: none, minimal, low, medium, high, xhigh, auto.",
            other
        ))),
    }
}

fn resolve_provider_key(cfg: &GatewayConfig, provider: &str) -> String {
    cfg.llm_providers
        .keys()
        .find(|key| key.eq_ignore_ascii_case(provider))
        .cloned()
        .unwrap_or_else(|| provider.trim().to_ascii_lowercase())
}

fn gemini_thinking_level_for_effort(effort: &str) -> &'static str {
    match effort {
        "minimal" | "low" => "low",
        "medium" => "medium",
        "high" | "xhigh" => "high",
        _ => "medium",
    }
}

fn openai_reasoning_effort_for_level(effort: &str) -> &'static str {
    match effort {
        "minimal" => "low",
        "xhigh" => "high",
        "low" => "low",
        "medium" => "medium",
        "high" => "high",
        _ => "medium",
    }
}

fn effective_reasoning_config(body: &serde_json::Value) -> Option<&serde_json::Value> {
    body.get("reasoning_config")
        .or_else(|| body.get("reasoning"))
}

fn target_reasoning_key(body_map: &serde_json::Map<String, serde_json::Value>) -> &'static str {
    if body_map
        .get("reasoning_config")
        .is_some_and(serde_json::Value::is_object)
    {
        "reasoning_config"
    } else {
        "reasoning"
    }
}

fn set_provider_reasoning_effort(cfg: &mut GatewayConfig, provider: &str, effort: Option<&str>) {
    let provider_key = resolve_provider_key(cfg, provider);
    let provider_cfg = cfg.llm_providers.entry(provider_key.clone()).or_default();

    let mut body_map = provider_cfg
        .extra_body
        .take()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    // Providers read `reasoning_config` before `reasoning`, so clear the off switch
    // and any stale effort from both objects before applying the new setting.
    for key in ["reasoning", "reasoning_config"] {
        if let Some(obj) = body_map
            .get_mut(key)
            .and_then(|value| value.as_object_mut())
        {
            if obj.get("enabled") == Some(&serde_json::Value::Bool(false)) {
                obj.remove("enabled");
            }
            obj.remove("effort");
            if obj.is_empty() {
                body_map.remove(key);
            }
        }
    }

    let target_key = target_reasoning_key(&body_map);
    match effort {
        Some(level) if level != "none" => {
            // Keep request payloads OpenAI-compatible for Nous/OpenRouter/OpenAI routes:
            // use `reasoning.effort` (`low|medium|high`) instead of legacy top-level
            // `reasoning_effort` which can trigger schema validation errors.
            body_map.remove("reasoning_effort");
            let mut reasoning_obj = body_map
                .get(target_key)
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            // These providers' request profiles map each level onto their own scale.
            let mapped_reasoning = if ["opencode-go", "deepseek"]
                .iter()
                .any(|own_scale| provider_key.eq_ignore_ascii_case(own_scale))
            {
                level
            } else {
                openai_reasoning_effort_for_level(level)
            };
            reasoning_obj.insert(
                "effort".to_string(),
                serde_json::Value::String(mapped_reasoning.to_string()),
            );
            body_map.insert(
                target_key.to_string(),
                serde_json::Value::Object(reasoning_obj),
            );

            if provider_key.contains("gemini") || provider_key == "google" {
                let level_mapped = gemini_thinking_level_for_effort(level);
                let mut google_obj = body_map
                    .get("google")
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let mut thinking_cfg = google_obj
                    .get("thinking_config")
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                thinking_cfg.insert(
                    "thinking_level".to_string(),
                    serde_json::Value::String(level_mapped.to_string()),
                );
                google_obj.insert(
                    "thinking_config".to_string(),
                    serde_json::Value::Object(thinking_cfg.clone()),
                );
                body_map.insert("google".to_string(), serde_json::Value::Object(google_obj));
                body_map.insert(
                    "thinking_config".to_string(),
                    serde_json::Value::Object(thinking_cfg),
                );
            }
        }
        _ => {
            body_map.remove("reasoning_effort");
            body_map.remove("thinking_config");
            if let Some(google_obj) = body_map
                .get_mut("google")
                .and_then(|value| value.as_object_mut())
            {
                google_obj.remove("thinking_config");
                if google_obj.is_empty() {
                    body_map.remove("google");
                }
            }
            if effort.is_some() {
                let mut reasoning_obj = body_map
                    .get(target_key)
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                reasoning_obj.insert("enabled".to_string(), serde_json::Value::Bool(false));
                body_map.insert(
                    target_key.to_string(),
                    serde_json::Value::Object(reasoning_obj),
                );
            }
        }
    }

    provider_cfg.extra_body = if body_map.is_empty() {
        None
    } else {
        Some(serde_json::Value::Object(body_map))
    };
}

fn provider_reasoning_effort(cfg: &GatewayConfig, provider: &str) -> Option<String> {
    let provider_key = resolve_provider_key(cfg, provider);
    cfg.llm_providers
        .get(&provider_key)
        .and_then(|entry| entry.extra_body.as_ref())
        .and_then(|body| {
            effective_reasoning_config(body)
                .and_then(|value| value.get("effort"))
                .and_then(|value| value.as_str())
                .map(ToString::to_string)
                .or_else(|| {
                    body.get("reasoning_effort")
                        .and_then(|value| value.as_str())
                        .map(ToString::to_string)
                })
        })
}

/// Whether a request to `provider` for `model` can carry a switch that turns reasoning off.
fn can_turn_reasoning_off(cfg: &GatewayConfig, provider: &str, model: &str) -> bool {
    let target =
        hermes_provider_runtime::provider_runtime_diagnostic(cfg, &format!("{provider}:{model}"));
    hermes_agent::provider_profiles::can_turn_reasoning_off(
        &target.runtime_provider,
        &hermes_agent::model_normalize::normalize_model_for_provider(
            &target.model,
            &target.runtime_provider,
        ),
        target.base_url.as_deref(),
    )
}

/// The `/reasoning status` effort: `off` only when requests for `model` turn reasoning off.
fn reasoning_effort_status(cfg: &GatewayConfig, provider: &str, model: &str) -> String {
    let stored_off = cfg
        .llm_providers
        .get(&resolve_provider_key(cfg, provider))
        .and_then(|entry| effective_reasoning_config(entry.extra_body.as_ref()?)?.get("enabled"))
        == Some(&serde_json::Value::Bool(false));
    if stored_off && can_turn_reasoning_off(cfg, provider, model) {
        return "off (reasoning is turned off)".to_string();
    }
    provider_reasoning_effort(cfg, provider).unwrap_or_else(|| "auto".to_string())
}

fn apply_reasoning_effort(app: &mut App, raw: &str) -> Result<(), AgentError> {
    let effort = parse_reasoning_effort(raw)?;
    let current_model = app.current_model.clone();
    let (provider, model) = split_provider_model(&current_model);
    let off = effort == Some("none");
    if off && !can_turn_reasoning_off(&app.config, provider, model) {
        let status = reasoning_effort_status(&app.config, provider, model);
        emit_command_output(
            app,
            format!(
                "Reasoning can't be turned off for provider `{provider}` (model `{model}`): \
                 there is no off setting to send. The effort is still `{status}`."
            ),
        );
        return Ok(());
    }
    app.config = Arc::new({
        let mut cfg = (*app.config).clone();
        set_provider_reasoning_effort(&mut cfg, provider, effort);
        cfg
    });
    app.switch_model(&current_model);
    let mut reply = if off {
        format!("Reasoning is off for provider `{provider}` (model `{current_model}`).")
    } else {
        format!(
            "Reasoning effort set to `{}` for provider `{provider}` (model `{current_model}`).",
            effort.unwrap_or("auto")
        )
    };
    if off && provider.eq_ignore_ascii_case("openrouter") {
        reply.push_str(
            " OpenRouter refuses this for models that always reason: if requests fail, \
             run `/reasoning auto`.",
        );
    }
    emit_command_output(app, reply);
    Ok(())
}

fn handle_reasoning_command(app: &mut App, args: &[&str]) -> Result<CommandResult, AgentError> {
    if args.is_empty() {
        let enabled = toggle_reasoning_display();
        if enabled {
            emit_command_output(
                app,
                "Reasoning display: ON — model reasoning will be shown.",
            );
        } else {
            emit_command_output(
                app,
                "Reasoning display: OFF — model reasoning will be hidden.",
            );
        }
        return Ok(CommandResult::Handled);
    }

    match args[0].trim().to_ascii_lowercase().as_str() {
        "status" => {
            let (provider, model) = split_provider_model(&app.current_model);
            let effort = reasoning_effort_status(&app.config, provider, model);
            emit_command_output(
                app,
                format!(
                    "Reasoning status\n- display: {}\n- mode: {}\n- effort: {}\n- provider: {}",
                    if reasoning_display_enabled() {
                        "ON"
                    } else {
                        "OFF"
                    },
                    if reasoning_full_enabled() {
                        "full"
                    } else {
                        "clamp"
                    },
                    effort,
                    provider
                ),
            );
        }
        "toggle" => {
            let enabled = toggle_reasoning_display();
            emit_command_output(
                app,
                format!(
                    "Reasoning display: {} — model reasoning will be {}.",
                    if enabled { "ON" } else { "OFF" },
                    if enabled { "shown" } else { "hidden" }
                ),
            );
        }
        "on" | "show" => {
            set_reasoning_display(true);
            emit_command_output(
                app,
                "Reasoning display: ON — model reasoning will be shown.",
            );
        }
        "off" | "hide" => {
            set_reasoning_display(false);
            emit_command_output(
                app,
                "Reasoning display: OFF — model reasoning will be hidden.",
            );
        }
        "full" => {
            set_reasoning_full(true);
            emit_command_output(
                app,
                "Reasoning mode: full — live thinking previews keep complete text.",
            );
        }
        "clamp" => {
            set_reasoning_full(false);
            emit_command_output(
                app,
                "Reasoning mode: clamp — live thinking previews use compact caps.",
            );
        }
        "set" | "level" | "effort" => {
            if args.len() < 2 {
                emit_command_output(
                    app,
                    "Usage: /reasoning set <none|minimal|low|medium|high|xhigh|auto>",
                );
                return Ok(CommandResult::Handled);
            }
            apply_reasoning_effort(app, args[1])?;
        }
        "help" => {
            emit_command_output(
                app,
                "Reasoning controls:\n\
                 - /reasoning                 Toggle reasoning display\n\
                 - /reasoning status          Show display + mode + effort state\n\
                 - /reasoning on|off          Explicitly show/hide reasoning\n\
                 - /reasoning full|clamp      Keep full thinking previews or compact them\n\
                 - /reasoning set <level>     Set provider reasoning effort\n\
                 Levels: none (turns reasoning off), minimal, low, medium, high, xhigh, auto",
            );
        }
        shorthand => {
            apply_reasoning_effort(app, shorthand)?;
        }
    }
    Ok(CommandResult::Handled)
}

#[cfg(test)]
mod reasoning_controls_unit_tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn reasoning_effort_fallbacks_and_google_cleanup_work() {
        assert_eq!(gemini_thinking_level_for_effort("other"), "medium");
        assert_eq!(openai_reasoning_effort_for_level("other"), "medium");

        let mut cfg = GatewayConfig::default();
        set_provider_reasoning_effort(&mut cfg, "google", Some("high"));
        set_provider_reasoning_effort(&mut cfg, "google", None);
        assert!(cfg.llm_providers["google"].extra_body.is_none());

        set_provider_reasoning_effort(&mut cfg, "openrouter", Some("high"));
        set_provider_reasoning_effort(&mut cfg, "openrouter", None);
        assert!(cfg.llm_providers["openrouter"].extra_body.is_none());
        cfg.llm_providers.get_mut("openrouter").unwrap().extra_body =
            Some(serde_json::json!({"reasoning": {"effort": "high", "keep": true}}));
        set_provider_reasoning_effort(&mut cfg, "openrouter", None);
        assert!(cfg.llm_providers["openrouter"].extra_body.is_some());
        cfg.llm_providers.get_mut("openrouter").unwrap().extra_body =
            Some(serde_json::json!({"other": 1}));
        set_provider_reasoning_effort(&mut cfg, "openrouter", None);
        assert!(cfg.llm_providers["openrouter"].extra_body.is_some());
    }

    #[test]
    fn reasoning_config_precedence_and_updates_match_provider_profiles() {
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers.insert(
            "deepseek".into(),
            hermes_config::LlmProviderConfig {
                api_key: Some("reasoning-fixture".into()),
                extra_body: Some(serde_json::json!({
                    "reasoning_config": {"effort": "high", "keep": true},
                    "reasoning": {"enabled": false}
                })),
                ..Default::default()
            },
        );
        // `reasoning_config` shadows `reasoning` in provider request profiles.
        assert_eq!(
            reasoning_effort_status(&cfg, "deepseek", "deepseek-v4-flash"),
            "high"
        );
        set_provider_reasoning_effort(&mut cfg, "deepseek", Some("none"));
        assert_eq!(
            cfg.llm_providers["deepseek"].extra_body,
            Some(serde_json::json!({
                "reasoning_config": {"enabled": false, "keep": true}
            }))
        );
        assert_eq!(
            reasoning_effort_status(&cfg, "deepseek", "deepseek-v4-flash"),
            "off (reasoning is turned off)"
        );
        set_provider_reasoning_effort(&mut cfg, "deepseek", Some("low"));
        assert_eq!(
            cfg.llm_providers["deepseek"].extra_body,
            Some(serde_json::json!({
                "reasoning_config": {"effort": "low", "keep": true}
            }))
        );
        assert_eq!(
            reasoning_effort_status(&cfg, "deepseek", "deepseek-v4-flash"),
            "low"
        );
        set_provider_reasoning_effort(&mut cfg, "deepseek", None);
        assert_eq!(
            cfg.llm_providers["deepseek"].extra_body,
            Some(serde_json::json!({
                "reasoning_config": {"keep": true}
            }))
        );
        assert_eq!(
            reasoning_effort_status(&cfg, "deepseek", "deepseek-v4-flash"),
            "auto"
        );

        // An empty `reasoning_config` is dropped so it cannot shadow `reasoning`.
        cfg.llm_providers.get_mut("deepseek").unwrap().extra_body =
            Some(serde_json::json!({"reasoning_config": {"effort": "high"}}));
        set_provider_reasoning_effort(&mut cfg, "deepseek", Some("none"));
        assert_eq!(
            cfg.llm_providers["deepseek"].extra_body,
            Some(serde_json::json!({"reasoning": {"enabled": false}}))
        );
        assert_eq!(
            reasoning_effort_status(&cfg, "deepseek", "deepseek-v4-flash"),
            "off (reasoning is turned off)"
        );
    }

    /// `/reasoning none` turns reasoning off where the provider can, a level or `auto` turns
    /// it back on, and a provider with no off setting is left as it was.
    #[tokio::test]
    async fn reasoning_none_turns_reasoning_off_or_says_it_cannot() {
        if !crate::isolated_test_profile::enter(
            "commands::reasoning_controls_unit_tests::reasoning_none_turns_reasoning_off_or_says_it_cannot",
        ) {
            return;
        }
        fn run(app: &mut App, args: &[&str]) -> String {
            app.ui_messages.clear();
            handle_reasoning_command(app, args).unwrap();
            app.ui_messages
                .last()
                .and_then(|row| row.message.content.clone())
                .unwrap_or_default()
        }
        fn sent(app: &App) -> serde_json::Value {
            app.agent
                .config
                .extra_body
                .as_ref()
                .and_then(|body| body.get("reasoning"))
                .cloned()
                .unwrap_or_default()
        }

        let dir = tempfile::tempdir().unwrap();
        let cli = crate::cli::Cli::try_parse_from([
            "hermes",
            "-C",
            &dir.path().display().to_string(),
            "--ignore-user-config",
            "--ignore-rules",
        ])
        .unwrap();
        let mut app = App::new(cli).await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.set_stream_handle(Some(tx.into()));
        for provider in ["deepseek", "minimax", "openai", "openrouter"] {
            Arc::make_mut(&mut app.config).llm_providers.insert(
                provider.into(),
                hermes_config::LlmProviderConfig {
                    api_key: Some("reasoning-fixture".into()),
                    ..Default::default()
                },
            );
        }

        app.try_switch_model("deepseek:deepseek-v4-flash").unwrap();
        let off = serde_json::json!({"enabled": false});
        for (back_on, stored) in [
            ("high", serde_json::json!({"effort": "high"})),
            ("auto", serde_json::Value::Null),
        ] {
            let reply = run(&mut app, &["none"]);
            assert!(
                reply.starts_with("Reasoning is off for provider `deepseek`"),
                "{reply}"
            );
            assert_eq!(sent(&app), off);
            let status = run(&mut app, &["status"]);
            assert!(
                status.contains("- effort: off (reasoning is turned off)"),
                "{status}"
            );
            run(&mut app, &["set", back_on]);
            assert_eq!(sent(&app), stored);
        }
        // `off` keeps its meaning: it hides the reasoning display.
        assert!(run(&mut app, &["off"]).starts_with("Reasoning display: OFF"));
        assert_eq!(sent(&app), serde_json::Value::Null);

        app.try_switch_model("openai:gpt-5.5").unwrap();
        run(&mut app, &["low"]);
        let reply = run(&mut app, &["none"]);
        assert!(
            reply.starts_with("Reasoning can't be turned off for provider `openai`"),
            "{reply}"
        );
        assert!(reply.ends_with("The effort is still `low`."), "{reply}");
        assert_eq!(sent(&app), serde_json::json!({"effort": "low"}));

        // MiniMax's default address takes the switch for M3.
        app.try_switch_model("minimax:MiniMax-M3").unwrap();
        let reply = run(&mut app, &["none"]);
        assert!(
            reply.starts_with("Reasoning is off for provider `minimax`"),
            "{reply}"
        );
        assert_eq!(sent(&app), off);

        // Off stored for one model is not claimed for another that always reasons.
        app.try_switch_model("openrouter:deepseek/deepseek-v4-pro")
            .unwrap();
        assert!(run(&mut app, &["none"]).contains("OpenRouter refuses this for models"));
        app.try_switch_model("openrouter:google/gemini-3.5-flash")
            .unwrap();
        assert!(run(&mut app, &["status"]).contains("- effort: auto"));
    }

    #[tokio::test]
    async fn reasoning_status_reports_on_when_display_enabled() {
        if !crate::isolated_test_profile::enter(
            "commands::reasoning_controls_unit_tests::reasoning_status_reports_on_when_display_enabled",
        ) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config");
        std::fs::create_dir_all(&cfg).unwrap();
        let cli = crate::cli::Cli::try_parse_from([
            "hermes",
            "-C",
            &cfg.display().to_string(),
            "--ignore-user-config",
            "--ignore-rules",
        ])
        .unwrap();
        let mut app = App::new(cli).await.unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        app.set_stream_handle(Some(tx.into()));

        set_reasoning_display(true);
        let _ = handle_reasoning_command(&mut app, &["status"]).unwrap();
        assert!(app.ui_messages.iter().any(|m| m
            .message
            .content
            .as_deref()
            .unwrap_or_default()
            .contains("display: ON")));
    }
}
