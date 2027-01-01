// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Loopback gateway connection, pre-commit hydration, and atomic client installation.

use std::collections::HashSet;
use std::env;
use std::path::PathBuf;

use serde_json::Value;
use serde_json::json;
use tauri::AppHandle;
use tauri::Manager;
use tauri::Runtime;

use crate::gateway::GatewayStatus;
use crate::onboarding::OnboardingStatus;
use crate::recovery::PendingRecovery;
use crate::recovery::TurnLedger;
use crate::rpc;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::RpcEvent;
use crate::rpc::TOKEN_ENV_VAR;
use crate::sessions;
use crate::sessions::ConnectOutcome;
use crate::sessions::SessionHistory;
use crate::sessions::SessionListPage;
use crate::so_far;
use crate::state::AppState;
use tokio::sync::mpsc;

use super::spawn_stream_forwarder;

struct HydratedGateway {
    setup: Option<(bool, String, bool)>,
    page: SessionListPage,
    active_session: Option<SessionHistory>,
    recovery: Option<PendingRecovery>,
    needs_fallback: bool,
}

pub(super) async fn connect_gateway_core<R: Runtime>(
    app: AppHandle<R>,
    url: Option<String>,
    credential: Option<rpc::GatewayToken>,
    owned_run: Option<u64>,
) -> Result<Option<(u64, ConnectOutcome)>, String> {
    let state = app.state::<AppState>();
    let (normalized_url, client, mut events, replay_epoch) =
        dial_candidate(&state, url, credential).await?;
    let (mut hydrated, pending) = hydrate_or_close(&app, &client, &mut events).await?;
    let so_far = client.replies_so_far().clone();
    let fallback_client = client.clone();
    let Some((generation, status, onboarding)) = commit_connected_client(
        &app,
        &state,
        client,
        normalized_url,
        owned_run,
        &mut hydrated,
    )
    .await
    else {
        return Ok(None);
    };
    spawn_stream_forwarder(
        app.clone(),
        generation,
        pending,
        events,
        replay_epoch.clone(),
        so_far,
    );
    fallback_active_session(&state, &fallback_client, &mut hydrated).await?;
    Ok(Some((
        generation,
        ConnectOutcome {
            status,
            replay_epoch,
            sessions: hydrated.page.sessions,
            next_offset: hydrated.page.next_offset,
            active_session: hydrated.active_session,
            onboarding,
        },
    )))
}

async fn hydrate_or_close<R: Runtime>(
    app: &AppHandle<R>,
    client: &RpcClient,
    events: &mut mpsc::Receiver<RpcEvent>,
) -> Result<(HydratedGateway, Vec<RpcEvent>), String> {
    match hydrate_with_events(
        hydrate_candidate(app, client),
        events,
        RpcConfig::default().max_frame_bytes,
    )
    .await
    {
        Ok(data) => Ok(data),
        Err(err) => {
            client.close();
            Err(err)
        }
    }
}

// A resume can subscribe us before its answer arrives. A full event channel then
// blocks the same socket that reads the answer. Hold at most one frame's worth
// of notifications and publish them only if this client wins the connection.
async fn hydrate_with_events(
    hydration: impl Future<Output = Result<HydratedGateway, String>>,
    events: &mut mpsc::Receiver<RpcEvent>,
    mut remaining: usize,
) -> Result<(HydratedGateway, Vec<RpcEvent>), String> {
    let mut hydration = std::pin::pin!(hydration);
    let mut pending = Vec::new();
    loop {
        tokio::select! {
            biased;
            result = &mut hydration => return Ok((result?, pending)),
            event = events.recv() => {
                let note = match event {
                    Some(RpcEvent::Notification(note)) => note,
                    Some(RpcEvent::Disconnected { reason }) => return Err(reason),
                    None => return Err(rpc::RpcError::Closed.to_string()),
                };
                remaining = serde_json::to_vec(&note)
                    .ok()
                    .and_then(|bytes| remaining.checked_sub(size_of::<RpcEvent>() + bytes.len()))
                    .ok_or_else(|| {
                        rpc::RpcError::Protocol("too many events during connection").to_string()
                    })?;
                pending.push(RpcEvent::Notification(note));
            }
        }
    }
}

async fn dial_candidate(
    state: &AppState,
    url: Option<String>,
    credential: Option<rpc::GatewayToken>,
) -> Result<(String, RpcClient, mpsc::Receiver<RpcEvent>, String), String> {
    let candidate = resolve_connect_url(url, state.gateway_status().endpoint)?;
    let target = rpc::resolve_loopback_target(&candidate).map_err(|err| err.to_string())?;
    let token = match credential {
        Some(tok) => Some(tok),
        None => resolve_gateway_credential(state).await?,
    };
    let (client, events, replay_epoch) =
        RpcClient::connect(&target, token.as_ref(), RpcConfig::default())
            .await
            .map_err(|err| err.to_string())?;
    Ok((target.normalized_url, client, events, replay_epoch))
}

/// Loads the gateway's state and asks it about any turn this profile recorded before
/// `prompt.submit`. Its recovered transcript takes priority over the saved selection.
async fn hydrate_candidate<R: Runtime>(
    app: &AppHandle<R>,
    client: &RpcClient,
) -> Result<HydratedGateway, String> {
    let setup = query_setup_status(client).await;
    let page = fetch_sessions_page(client, None, None).await?;
    let state = app.state::<AppState>();
    let recovery = app
        .state::<TurnLedger>()
        .check_recovery(&state, client)
        .await;
    let active_session = if recovery
        .as_ref()
        .is_some_and(|check| check.history.is_some())
    {
        None
    } else {
        load_latest_session(&state, client, &page.sessions).await?
    };
    // The optional prefix request can fail because the gateway disconnected.
    if client.is_closed() {
        return Err(rpc::RpcError::Closed.to_string());
    }
    Ok(HydratedGateway {
        setup,
        page,
        active_session,
        recovery,
        needs_fallback: false,
    })
}

async fn commit_connected_client<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    client: RpcClient,
    endpoint: String,
    owned_run: Option<u64>,
    hydrated: &mut HydratedGateway,
) -> Option<(u64, GatewayStatus, OnboardingStatus)> {
    let mut retired_supervisor = None;
    let committed = state
        .install_client_with_setup(
            client,
            endpoint,
            hydrated.setup.as_ref(),
            |generation, client| {
                match owned_run {
                    Some(run) if !crate::owned::try_claim_run_generation(app, run, generation) => {
                        return false;
                    }
                    None => retired_supervisor = crate::owned::retire_for_explicit_connect(app),
                    Some(_) => {}
                }
                state.set_profile_gateway(owned_run.is_some());
                if let Some(check) = hydrated.recovery.take() {
                    let had_history = check.history.is_some();
                    if let Some(history) = app.state::<TurnLedger>().apply_recovery(check) {
                        client.set_recovery(&history.session_id);
                        hydrated.active_session = Some(history);
                    } else if had_history {
                        hydrated.needs_fallback = true;
                    }
                }
                true
            },
        )
        .await;
    if let Some(mut sup) = retired_supervisor {
        let _ = tokio::task::spawn_blocking(move || sup.stop()).await;
    }
    committed
}

async fn fallback_active_session(
    state: &AppState,
    client: &RpcClient,
    hydrated: &mut HydratedGateway,
) -> Result<(), String> {
    if hydrated.needs_fallback {
        match load_latest_session(state, client, &hydrated.page.sessions).await {
            Ok(history) if !client.is_closed() => hydrated.active_session = history,
            Ok(_) => return Err(rpc::RpcError::Closed.to_string()),
            Err(err) => {
                client.close();
                return Err(err);
            }
        }
    }
    Ok(())
}

fn resolve_connect_url(
    explicit: Option<String>,
    configured: Option<String>,
) -> Result<String, String> {
    explicit
        .filter(|raw| !raw.trim().is_empty())
        .or(configured)
        .ok_or_else(|| "No gateway address is set. Enter one, then choose Connect.".to_owned())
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

pub(super) async fn query_setup_status(client: &RpcClient) -> Option<(bool, String, bool)> {
    let reply = client
        .request::<Value>("setup.status", json!({}))
        .await
        .ok()?;
    sessions::parse_setup_status(&reply)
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

pub(super) async fn load_latest_session(
    state: &AppState,
    client: &RpcClient,
    listed: &[sessions::SessionSummary],
) -> Result<Option<SessionHistory>, String> {
    let saved = TurnLedger::last_session(state.home_dir().as_deref())
        .filter(|id| client.has_session_authority() || listed.iter().any(|s| s.id == *id));
    let newest = listed.first().map(|s| s.id.as_str());
    let mut tried = HashSet::new();
    for id in [client.initial_recovery(), saved.as_deref(), newest]
        .into_iter()
        .flatten()
        .filter(|id| tried.insert(*id))
    {
        match so_far::open_chat(client, id).await {
            Ok(reply) => {
                if let Ok(history) = sessions::parse_session_history(id, reply) {
                    return Ok(Some(history));
                }
            }
            Err(rpc::RpcError::Rpc { .. }) => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Ok(None)
}

#[cfg(test)]
#[path = "ipc_connect_tests.rs"]
mod tests;
