// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn apply_cli_runtime_overrides(config: &mut GatewayConfig, cli: &Cli) {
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
        config.model = Some(if let Some(model) = &cli.model {
            config.replace_provider(&provider, model)
        } else {
            let existing_model = config.model.as_deref().unwrap_or("dynamic").trim();
            let model_name = existing_model
                .split_once(':')
                .map(|(_, name)| name.trim())
                .unwrap_or(existing_model);
            format!("{provider}:{model_name}")
        });
    } else if let Some(model) = &cli.model {
        config.model = Some(config.keep_startup_provider(config.model.as_deref(), model));
    }
}

