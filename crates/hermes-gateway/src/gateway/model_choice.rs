// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

/// The model for a request in the chat that `ctx` describes. A name without a provider gets
/// the chat's, or else the one in `default_model`.
pub fn resolve_model_for_gateway(
    config: &hermes_config::GatewayConfig,
    default_model: &str,
    ctx: &GatewayRuntimeContext,
) -> String {
    if let Some(model) = &ctx.model {
        return match &ctx.provider {
            Some(provider) if !model.contains(':') => format!("{provider}:{model}"),
            Some(provider) => config.keep_settings_provider(Some(&format!("{provider}:")), model),
            None => config.keep_settings_provider(Some(default_model), model),
        };
    }

    if let Some(provider) = &ctx.provider {
        return config.replace_provider(provider, default_model);
    }

    default_model.to_string()
}

impl Gateway {
    /// Resolve the models that people choose in a chat with the settings that requests use.
    pub fn with_model_settings(mut self, settings: Arc<hermes_config::GatewayConfig>) -> Self {
        self.model_settings = settings;
        self
    }

    /// Switches the chat to the model in `request` and returns its full name, which the chat's
    /// requests and a saved default both use.
    pub(super) async fn choose_model(
        &self,
        session_key: &str,
        request: &ModelSwitchRequest,
    ) -> String {
        let default = self.default_model.read().await.clone();
        let default = default.or_else(|| self.model_settings.model.clone());
        let mut states = self.runtime_state.write().await;
        let state = states.entry(session_key.to_string()).or_default();
        let ctx = GatewayRuntimeContext {
            model: Some(request.model.clone()),
            provider: request.provider.clone().or_else(|| state.provider.take()),
            ..Default::default()
        };
        let default = default.unwrap_or_default();
        let full = resolve_model_for_gateway(&self.model_settings, &default, &ctx);
        // A name that starts with a provider replaces the one chosen for the chat.
        let has_own = request.provider.is_none() && full == request.model && full.contains(':');
        state.provider = ctx.provider.filter(|_| !has_own);
        // Without a provider of its own, a later default must not move this chat to another.
        let is_chosen = state.provider.is_some();
        state.model = Some(if is_chosen {
            ctx.model.unwrap_or_default()
        } else {
            full.clone()
        });
        full
    }

    /// Switches the chat to `provider`, which replaces the one in the name of its model.
    pub(super) async fn choose_provider(&self, session_key: &str, provider: String) {
        let mut states = self.runtime_state.write().await;
        let state = states.entry(session_key.to_string()).or_default();
        if let Some(model) = &mut state.model {
            *model = self.model_settings.replace_provider(&provider, model);
        }
        state.provider = Some(provider);
    }

    /// The model that the chat in `state` uses: its own, or else `default` with its provider.
    pub(super) fn chat_model(
        &self,
        state: &SessionRuntimeState,
        default: Option<String>,
    ) -> Option<String> {
        let own = state.model.clone();
        own.or_else(|| match &state.provider {
            Some(provider) => Some(self.model_settings.replace_provider(provider, &default?)),
            None => default,
        })
    }
}
