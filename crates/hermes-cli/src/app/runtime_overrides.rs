// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

fn apply_cli_runtime_overrides(config: &mut GatewayConfig, cli: &Cli) {
    if let Some(ref model) = cli.model {
        config.model = Some(model.clone());
    }
    if let Some(ref personality) = cli.personality {
        config.personality = Some(personality.clone());
    }
    if let Some(provider) = cli
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        // The runtime name is `minimax` for both MiniMax services, so MiniMax China
        // keeps its own name here or it would run the global service.
        let provider = if hermes_agent::provider_profiles::is_minimax_china(provider) {
            hermes_core::providers::canonical_provider_id(provider)
        } else {
            normalize_runtime_provider_name(provider)
        };
        let existing_model = config.model.as_deref().unwrap_or("dynamic").trim();
        let model_name = existing_model
            .split_once(':')
            .map(|(_, name)| name.trim())
            .unwrap_or(existing_model);
        config.model = Some(format!("{provider}:{model_name}"));
    }
}

