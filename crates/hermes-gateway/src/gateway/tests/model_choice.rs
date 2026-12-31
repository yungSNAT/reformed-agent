// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::commands::{ModelSwitchRequest, ModelSwitchScope};

const DEFAULT: &str = "ollama:qwen3:8b";

#[test]
fn a_chat_uses_the_provider_it_chose() {
    for (provider, model, expected) in [
        (None, None, DEFAULT),
        (None, Some("llama3.2"), "ollama:llama3.2"),
        (Some("openai"), None, "openai:qwen3:8b"),
        (Some("openai"), Some("gpt-5.5"), "openai:gpt-5.5"),
        (Some("my-lab"), Some("nova"), "my-lab:nova"),
        (Some("ollama"), Some("mistral:7b"), "ollama:mistral:7b"),
        // A provider in the name of the model comes first.
        (Some("openai"), Some("anthropic:claude"), "anthropic:claude"),
    ] {
        let ctx = GatewayRuntimeContext {
            provider: provider.map(str::to_owned),
            model: model.map(str::to_owned),
            ..Default::default()
        };
        let settings = hermes_config::GatewayConfig::default();
        let resolved = resolve_model_for_gateway(&settings, DEFAULT, &ctx);
        assert_eq!(resolved, expected, "{provider:?} {model:?}");
    }
}

#[tokio::test]
async fn a_chat_keeps_its_provider_until_a_model_names_another() {
    let settings = hermes_config::GatewayConfig {
        model: Some(DEFAULT.into()),
        ..Default::default()
    };
    let gateway = Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        DmManager::with_pair_behavior(),
        GatewayConfig::default(),
    )
    .with_model_settings(Arc::new(settings));
    // `/model name` when the first item is set, and otherwise `/provider name`.
    for (is_model, name, provider, model) in [
        (true, "llama3.2", None, "ollama:llama3.2"),
        (false, "openai", Some("openai"), "openai:llama3.2"),
        (true, "gpt-5.5", Some("openai"), "gpt-5.5"),
        (true, "anthropic:claude", None, "anthropic:claude"),
    ] {
        if is_model {
            let request = ModelSwitchRequest {
                model: name.into(),
                provider: None,
                scope: ModelSwitchScope::Session,
                force_refresh: false,
            };
            let full = gateway.choose_model("chat", &request).await;
            let expected = if name == "gpt-5.5" {
                "openai:gpt-5.5"
            } else {
                model
            };
            assert_eq!(full, expected);
        } else {
            gateway.choose_provider("chat", name.into()).await;
        }
        let states = gateway.runtime_state.read().await;
        let state = &states["chat"];
        assert_eq!(state.provider.as_deref(), provider, "{name}");
        let used = gateway.chat_model(state, Some(DEFAULT.into()));
        assert_eq!(used.as_deref(), Some(model), "{name}");
    }

    gateway.choose_provider("new", "openai".into()).await;
    let states = gateway.runtime_state.read().await;
    let used = gateway.chat_model(&states["new"], Some(DEFAULT.into()));
    assert_eq!(used.as_deref(), Some("openai:qwen3:8b"));
}
