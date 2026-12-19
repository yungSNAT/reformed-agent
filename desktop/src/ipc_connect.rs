//! Loopback gateway connection, atomic client installation, and post-handshake hydration.

use std::env;
use std::path::PathBuf;

use serde_json::Value;
use serde_json::json;
use tauri::AppHandle;
use tauri::Manager;
use tauri::Runtime;

use crate::rpc;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::TOKEN_ENV_VAR;
use crate::sessions;
use crate::sessions::ConnectOutcome;
use crate::sessions::SessionHistory;
use crate::sessions::SessionListPage;
use crate::state::AppState;

use super::disconnect_generation;
use super::spawn_stream_forwarder;

pub(super) async fn connect_gateway_core<R: Runtime>(
    app: AppHandle<R>,
    url: Option<String>,
    credential: Option<rpc::GatewayToken>,
    owned_run: Option<u64>,
) -> Result<Option<(u64, ConnectOutcome)>, String> {
    let state = app.state::<AppState>();
    let candidate = resolve_connect_url(url, state.gateway_status().endpoint)?;
    let target = rpc::resolve_loopback_target(&candidate).map_err(|err| err.to_string())?;
    let token = match credential {
        Some(tok) => Some(tok),
        None => resolve_gateway_credential(&state).await?,
    };
    let (client, events, replay_epoch) =
        RpcClient::connect(&target, token.as_ref(), RpcConfig::default())
            .await
            .map_err(|err| err.to_string())?;

    let Some(generation) = install_connected_client(
        &app,
        &state,
        client.clone(),
        target.normalized_url,
        owned_run,
    )
    .await
    else {
        return Ok(None);
    };
    spawn_stream_forwarder(app.clone(), generation, events);

    match finish_connect_init(&app, &state, &client, generation, replay_epoch).await {
        Ok(outcome) => Ok(Some((generation, outcome))),
        Err(err) => {
            client.close();
            disconnect_generation(&app, &state, generation, err.clone()).await;
            Err(err)
        }
    }
}

async fn install_connected_client<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    client: RpcClient,
    endpoint: String,
    owned_run: Option<u64>,
) -> Option<u64> {
    let mut retired_supervisor = None;
    let installed = state
        .install_client_if(client, endpoint, |generation| match owned_run {
            Some(run) => crate::owned::try_claim_run_generation(app, run, generation),
            None => {
                retired_supervisor = crate::owned::retire_for_explicit_connect(app);
                true
            }
        })
        .await;
    if let Some(mut sup) = retired_supervisor {
        let _ = tokio::task::spawn_blocking(move || sup.stop()).await;
    }
    installed.map(|(generation, _)| generation)
}

pub(super) async fn finish_connect_init<R: Runtime>(
    _app: &AppHandle<R>,
    state: &AppState,
    client: &RpcClient,
    generation: u64,
    replay_epoch: String,
) -> Result<ConnectOutcome, String> {
    refresh_setup_status(client, state, generation).await;
    let page = fetch_sessions_page(client, None, None).await?;
    let active_session = load_latest_session(client, &page.sessions).await?;
    let status = state
        .live_status_for(generation)
        .await
        .ok_or_else(|| "Gateway connection closed during initialization".to_owned())?;
    let onboarding = state.onboarding_status();

    Ok(ConnectOutcome {
        status,
        replay_epoch,
        sessions: page.sessions,
        next_offset: page.next_offset,
        active_session,
        onboarding,
    })
}

fn resolve_connect_url(
    explicit: Option<String>,
    configured: Option<String>,
) -> Result<String, String> {
    explicit
        .filter(|raw| !raw.trim().is_empty())
        .or(configured)
        .ok_or_else(|| "No loopback gateway URL configured".to_owned())
}

async fn resolve_gateway_credential(state: &AppState) -> Result<Option<rpc::GatewayToken>, String> {
    if let Some(ticket) = state.take_pending_ticket().await {
        return Ok(Some(ticket));
    }
    load_gateway_token_async(state.home_dir()).await
}

async fn load_gateway_token_async(
    home: Option<PathBuf>,
) -> Result<Option<rpc::GatewayToken>, String> {
    let env_token = env::var(TOKEN_ENV_VAR).ok();
    tokio::task::spawn_blocking(move || rpc::resolve_token(home.as_deref(), env_token))
        .await
        .expect("token resolution task should not panic")
        .map_err(|err| err.to_string())
}

async fn refresh_setup_status(client: &RpcClient, state: &AppState, generation: u64) {
    if let Ok(reply) = client.request::<Value>("setup.status", json!({})).await
        && let Some((ready, reason, configured)) = sessions::parse_setup_status(&reply)
    {
        let _ = state
            .apply_gateway_setup_for(generation, ready, &reason, configured)
            .await;
    }
}

pub(super) async fn fetch_sessions_page(
    client: &RpcClient,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<SessionListPage, String> {
    let clamped = sessions::clamp_session_limit(limit);
    let reply: Value = client
        .request(
            "session.list",
            json!({ "limit": clamped, "offset": offset.unwrap_or(0) }),
        )
        .await
        .map_err(|err| err.to_string())?;
    sessions::parse_session_list(reply)
}

async fn load_latest_session(
    client: &RpcClient,
    listed: &[sessions::SessionSummary],
) -> Result<Option<SessionHistory>, String> {
    let Some(newest) = listed.first() else {
        return Ok(None);
    };
    match client
        .request::<Value>("session.resume", json!({ "session_id": newest.id }))
        .await
    {
        Ok(reply) => Ok(sessions::parse_session_history(&newest.id, reply).ok()),
        Err(rpc::RpcError::Rpc { .. }) => Ok(None),
        Err(err) => Err(err.to_string()),
    }
}
