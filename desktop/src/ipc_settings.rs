// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A chat's name, model and reasoning effort, and provider keys, held by the gateway.

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use sha2::Sha256;
use tauri::AppHandle;
use tauri::Manager;
use tauri::Runtime;
use tauri::ipc::Invoke;

use crate::onboarding::OnboardingStatus;
use crate::rpc::RpcClient;
use crate::rpc::RpcError;
use crate::state::AppState;

use super::connect::query_setup_status;
use super::dispatch_async;
use super::resolve_or_create_session;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionSettingsArgs {
    #[serde(default)]
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpdateSessionSettingsArgs {
    #[serde(default)]
    session_id: Option<String>,
    setting: Setting,
    /// The new choice, or `None` to follow the gateway's default.
    value: Option<String>,
}

/// The settings the page may change, spelt as `session.defaults.update` names them.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Setting {
    Model,
    ReasoningEffort,
}

/// Has no `Debug`, so the key cannot reach a log line.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SaveProviderKeyArgs {
    provider: String,
    /// Empty for a provider that needs no key.
    api_key: String,
    model: Option<String>,
    /// Also save `model` as the profile's default.
    #[serde(default)]
    make_default: bool,
}

/// The `model.options` reply, with the chat's own settings when there is a chat.
#[derive(Deserialize, Serialize)]
pub(super) struct SessionSettings {
    providers: Vec<ProviderModels>,
    provider: String,
    model: String,
    session: Option<SessionDefaults>,
    /// Namespace for device preferences. Never send the profile path to the page.
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    picker_scope: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct ProviderModels {
    slug: String,
    source: String,
    models: Vec<String>,
    #[serde(default, skip_serializing)]
    authenticated: bool,
    #[serde(skip_deserializing, skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<&'static str>,
}

// The terminal includes its offline catalogue with these names for the aggregate route.
const MOA_PROVIDER: &str = "moa";
const MOA_DEFAULT_PRESET: &str = "default";
include!("../../crates/hermes-cli/src/model_switch/curated_models.rs");

impl ProviderModels {
    fn suggest_models(&mut self) {
        if self.source != "env" || !self.authenticated || !self.models.is_empty() {
            return;
        }
        if let Some((_, models)) = CURATED_PROVIDER_MODELS
            .iter()
            .find(|(id, _)| *id == self.slug)
        {
            self.suggestions.extend_from_slice(models);
            // Put the setup wizard's choice first where it has one.
            for preset in [GEMINI_SETUP_DEFAULT_MODEL, VERTEX_SETUP_DEFAULT_MODEL] {
                if let Some((slug, model)) = preset.split_once(':')
                    && slug == self.slug
                {
                    self.suggestions.sort_by_key(|&name| name != model);
                }
            }
        }
    }
}

/// The part of the `session.defaults.get` reply that the page shows.
#[derive(Deserialize, Serialize)]
struct SessionDefaults {
    session_id: String,
    #[serde(rename = "override")]
    own: OwnSettings,
    supported_efforts: Vec<String>,
}

/// The chat's own choices; `None` follows the gateway's default.
#[derive(Deserialize, Serialize)]
struct OwnSettings {
    model: Option<String>,
    reasoning_effort: Option<String>,
}

/// What the gateway holds after a change, and why it refused the change if it did.
#[derive(Serialize)]
pub(super) struct SettingsUpdate {
    session: SessionDefaults,
    error: Option<String>,
}

/// The `provider.verify_key` reply.
#[derive(Deserialize)]
struct KeyCheck {
    valid: bool,
}

/// Whether the provider accepted the key, and the setup notice as the gateway now reports it.
#[derive(Serialize)]
pub(super) struct ProviderKeyOutcome {
    valid: bool,
    /// Why the default model that the page asked for was not saved.
    default_error: Option<String>,
    onboarding: OnboardingStatus,
}

/// Runs `session_settings`, `update_session_settings`, `chat_name` or `save_provider_key`.
pub(super) fn dispatch<R: Runtime>(invoke: Invoke<R>) {
    match invoke.message.command() {
        "session_settings" => dispatch_async(invoke, session_settings),
        "update_session_settings" => dispatch_async(invoke, update_session_settings),
        "chat_name" => dispatch_async(invoke, chat_name),
        _ => dispatch_async(invoke, save_provider_key),
    }
}

/// Lists the gateway's models and default, and the settings of `session_id` when given.
async fn session_settings<R: Runtime>(
    app: AppHandle<R>,
    args: SessionSettingsArgs,
) -> Result<SessionSettings, String> {
    use sha2::Digest;

    let state = app.state::<AppState>();
    let client = state.active_client().await?;
    let mut settings: SessionSettings = client
        .request("model.options", json!({}))
        .await
        .map_err(reason)?;
    // Only the profile's own managed gateway shares local picker preferences.
    if state.is_profile_gateway() {
        settings.picker_scope = state.home_dir().map(|home| {
            let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
            format!("{digest:x}")
        });
    }
    for provider in &mut settings.providers {
        provider.suggest_models();
    }
    settings.session = match args.session_id {
        Some(sid) => Some(session_defaults(&client, &sid).await?),
        None => None,
    };
    Ok(settings)
}

/// Changes one setting, creating the chat first when there is none.
///
/// A refused change is reported beside the settings, not as a failed command, so the page still
/// learns the new chat's id and what the gateway holds.
async fn update_session_settings<R: Runtime>(
    app: AppHandle<R>,
    args: UpdateSessionSettingsArgs,
) -> Result<SettingsUpdate, String> {
    let state = app.state::<AppState>();
    let client = state.active_client().await?;
    let sid = resolve_or_create_session(&client, &state, args.session_id).await?;
    let mut params = json!({ "session_id": sid });
    let field = match args.setting {
        Setting::Model => "model",
        Setting::ReasoningEffort => "reasoning_effort",
    };
    params[field] = json!(args.value);
    let changed = client
        .request::<Value>("session.defaults.update", params)
        .await;
    Ok(SettingsUpdate {
        session: session_defaults(&client, &sid).await?,
        error: changed.err().map(reason),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ChatNameArgs {
    session_id: String,
    title: Option<String>,
}

/// The name of a chat that this window has opened, after changing it when there is a title. It is
/// empty when the chat has none.
async fn chat_name<R: Runtime>(app: AppHandle<R>, args: ChatNameArgs) -> Result<String, String> {
    let client = app.state::<AppState>().active_client().await?;
    let mut params = json!({ "session_id": args.session_id });
    if let Some(title) = args.title {
        params["title"] = title.into();
    }
    let reply: Value = client
        .request("session.title", params)
        .await
        .map_err(reason)?;
    reply["title"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "The gateway did not give the chat's name.".to_owned())
}

/// Checks a key with its provider and saves it in the profile once the provider accepts it, then
/// the default model if the page asked for one.
async fn save_provider_key<R: Runtime>(
    app: AppHandle<R>,
    args: SaveProviderKeyArgs,
) -> Result<ProviderKeyOutcome, String> {
    let state = app.state::<AppState>();
    let (generation, client) = state.active_connection().await?;
    let provider = args.provider;
    // The check ignores spaces around a key, so save the same text that it checked.
    let api_key = args.api_key.trim();
    let check: KeyCheck = client
        .request(
            "provider.verify_key",
            json!({ "provider": provider, "api_key": api_key, "model": args.model }),
        )
        .await
        .map_err(|err| format!("Could not finish the check: {}", reason(err)))?;
    if check.valid && !api_key.is_empty() {
        let _: Value = client
            .request(
                "model.save_key",
                json!({ "slug": provider, "api_key": api_key }),
            )
            .await
            .map_err(|err| {
                format!(
                    "The key works, but saving it did not finish: {}",
                    reason(err)
                )
            })?;
    }
    let default = args.model.filter(|_| check.valid && args.make_default);
    let default_error = save_default_model(&client, &provider, default).await;
    let setup = query_setup_status(&client).await;
    let mut outcome = None;
    state
        .with_current_connection(generation, || {
            let onboarding = match setup {
                Some((ready, reason, configured)) => {
                    state.apply_gateway_setup(ready, &reason, configured)
                }
                None => state.onboarding_status(),
            };
            outcome = Some(ProviderKeyOutcome {
                valid: check.valid,
                default_error,
                onboarding,
            });
        })
        .await;
    outcome.ok_or_else(|| {
        "The gateway changed. Check the provider again on this connection.".to_owned()
    })
}

/// Saves `model`, if there is one, as the profile's default. Returns why it was not saved.
async fn save_default_model(
    client: &RpcClient,
    provider: &str,
    model: Option<String>,
) -> Option<String> {
    let params = json!({ "slug": provider, "model": model? });
    let saved = client.request::<Value>("model.save_default", params).await;
    saved.err().map(reason)
}

async fn session_defaults(client: &RpcClient, sid: &str) -> Result<SessionDefaults, String> {
    client
        .request("session.defaults.get", json!({ "session_id": sid }))
        .await
        .map_err(reason)
}

/// Returns the gateway's own words when it refuses a request, without the error code.
pub(super) fn reason(err: RpcError) -> String {
    match err {
        RpcError::Rpc { message, .. } => message,
        other => other.to_string(),
    }
}

#[cfg(test)]
#[path = "ipc_settings_tests.rs"]
mod tests;
