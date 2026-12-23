//! Model and reasoning-effort settings for a chat, read from and written to the gateway.

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use tauri::AppHandle;
use tauri::Manager;
use tauri::Runtime;

use crate::rpc::RpcClient;
use crate::state::AppState;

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

/// The `model.options` reply, with the chat's own settings when there is a chat.
#[derive(Deserialize, Serialize)]
pub(super) struct SessionSettings {
    providers: Vec<ProviderModels>,
    provider: String,
    model: String,
    session: Option<SessionDefaults>,
}

#[derive(Deserialize, Serialize)]
struct ProviderModels {
    slug: String,
    source: String,
    models: Vec<String>,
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

/// Lists the gateway's models and default, and the settings of `session_id` when given.
pub(super) async fn session_settings<R: Runtime>(
    app: AppHandle<R>,
    args: SessionSettingsArgs,
) -> Result<SessionSettings, String> {
    let client = app.state::<AppState>().active_client().await?;
    let mut settings: SessionSettings = client
        .request("model.options", json!({}))
        .await
        .map_err(|err| err.to_string())?;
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
pub(super) async fn update_session_settings<R: Runtime>(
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
        error: changed.err().map(|err| err.to_string()),
    })
}

async fn session_defaults(client: &RpcClient, sid: &str) -> Result<SessionDefaults, String> {
    client
        .request("session.defaults.get", json!({ "session_id": sid }))
        .await
        .map_err(|err| err.to_string())
}

#[cfg(test)]
#[path = "ipc_settings_tests.rs"]
mod tests;
