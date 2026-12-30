// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Tauri v2 IPC command handlers and shared builder configuration.

use std::future::Future;

use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::json;
use tauri::AppHandle;
use tauri::Builder;
use tauri::Emitter;
use tauri::Manager;
use tauri::Runtime;
use tauri::State;
use tauri::WebviewWindow;
use tauri::ipc::Invoke;
use tauri::ipc::InvokeBody;
use tauri::ipc::InvokeError;
use tokio::sync::mpsc;

use crate::engine::migration;
use crate::gateway;
use crate::gateway::GatewayStatus;
use crate::gateway::ValidatedGatewayUrl;
use crate::links;
use crate::markdown::MAX_INPUT_BYTES;
use crate::onboarding::OnboardingStatus;
use crate::recovery::RESUME_ERROR;
use crate::recovery::RecoveryView;
use crate::recovery::TurnLedger;
use crate::rpc;
use crate::rpc::RpcClient;
use crate::rpc::RpcError;
use crate::rpc::RpcEvent;
use crate::sessions;
use crate::sessions::CHAT_STREAM_EVENT;
use crate::sessions::CancelTurnAck;
use crate::sessions::ConnectOutcome;
use crate::sessions::SendMessageAck;
use crate::sessions::SessionHistory;
use crate::sessions::SessionListPage;
use crate::sessions::StreamAccumulator;
use crate::sessions::StreamEvent;
use crate::state::AppInfo;
use crate::state::AppState;
use crate::state::FirstFrameAck;
use crate::state::RUNTIME_NAME;
use crate::unsent;

#[path = "ipc_connect.rs"]
mod connect;
#[path = "ipc_settings.rs"]
mod settings;

const ATTACH_MANAGED: &str =
    "The app connects to the shared gateway by itself. You do not need to choose Connect.";
const ATTACH_RESTARTED: &str =
    "Reconnecting to the shared gateway. This window connects when it answers.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectGatewayArgs {
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListSessionsArgs {
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    offset: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIdArgs {
    session_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ApprovalArgs {
    session_id: String,
    request_id: String,
    allow: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageArgs {
    #[serde(default)]
    session_id: Option<String>,
    text: String,
    #[serde(default)]
    waited: bool,
    #[serde(default)]
    unsent: Option<unsent::Kept>,
}

#[derive(Deserialize)]
struct OpenLinkArgs {
    address: String,
}

/// Returns desktop version, licence, motto, and active launch metadata.
#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    let mut info = state.app_info();
    // A reloaded WebView needs the next launch's choice, not this supervisor's startup mode.
    if info.background.is_some() {
        info.background = state.home_dir().as_deref().map(crate::background::read);
    }
    info
}

/// Saves the next launch's choice. This command never starts or stops a gateway.
#[tauri::command]
fn save_background(state: State<'_, AppState>, keep: bool) -> Result<(), &'static str> {
    let home = state
        .home_dir()
        .filter(|_| state.background.is_some())
        .ok_or("Background settings are unavailable for this launch.")?;
    crate::background::save(&home, keep).map_err(
        |_| "Could not save the background choice. Check profile permissions and try again.",
    )
}

/// Returns the current loopback gateway status snapshot.
#[tauri::command]
pub fn gateway_status(state: State<'_, AppState>) -> GatewayStatus {
    state.gateway_status()
}

/// Validates that a candidate gateway URL is strictly loopback-only.
#[tauri::command]
pub fn validate_gateway_url(url: String) -> Result<ValidatedGatewayUrl, String> {
    gateway::validate_gateway_url(&url).map_err(|err| err.to_string())
}

/// Records first-frame readiness and closes the window when `--exit-after-first-frame` is armed.
#[tauri::command]
pub fn first_frame_ready<R: Runtime>(
    window: WebviewWindow<R>,
    state: State<'_, AppState>,
) -> FirstFrameAck {
    let will_exit = state.mark_first_frame_ready();
    if will_exit {
        eprintln!("reformed-desktop: first frame ready ({RUNTIME_NAME})");
        let _ = window.close();
    }
    FirstFrameAck {
        acknowledged: true,
        will_exit,
        runtime: RUNTIME_NAME.to_owned(),
    }
}

/// Returns the current non-blocking onboarding status (`blocking` is always `false`).
#[tauri::command]
pub fn onboarding_status(state: State<'_, AppState>) -> OnboardingStatus {
    state.onboarding_status()
}

/// Dismisses the non-blocking onboarding banner for this session.
#[tauri::command]
pub fn dismiss_onboarding(state: State<'_, AppState>) -> OnboardingStatus {
    state.dismiss_onboarding()
}

/// Connects to a validated loopback gateway WebSocket endpoint using Rust-only credentials,
/// retiring any owned-gateway auto-recovery once the replacement connection is committed,
/// loads onboarding status, lists sessions and restores the active chat.
pub async fn connect_gateway<R: Runtime>(
    app: AppHandle<R>,
    url: Option<String>,
) -> Result<ConnectOutcome, String> {
    // The attach loop's endpoint takes one-use tickets, never the profile's long-lived token.
    match crate::owned::attach_loop_takes_connect(&app) {
        Some(false) => return Err(ATTACH_MANAGED.to_owned()),
        Some(true) => return Err(ATTACH_RESTARTED.to_owned()),
        None => {}
    }
    connect_gateway_with_credential(app, url, None)
        .await
        .map(|(_, outcome)| outcome)
}

pub(crate) async fn connect_gateway_with_credential<R: Runtime>(
    app: AppHandle<R>,
    url: Option<String>,
    credential: Option<rpc::GatewayToken>,
) -> Result<(u64, ConnectOutcome), String> {
    connect::connect_gateway_core(app, url, credential, None)
        .await
        .map(|opt| opt.expect("explicit gateway connect always accepts install"))
}

pub(crate) async fn connect_owned_gateway<R: Runtime>(
    app: AppHandle<R>,
    url: String,
    credential: rpc::GatewayToken,
    run: u64,
) -> Result<Option<(u64, ConnectOutcome)>, String> {
    connect::connect_gateway_core(app, Some(url), Some(credential), Some(run)).await
}

/// Lists stored gateway sessions for the accessible session sidebar.
pub async fn list_sessions<R: Runtime>(
    app: AppHandle<R>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<SessionListPage, String> {
    let client = app.state::<AppState>().active_client().await?;
    connect::fetch_sessions_page(&client, limit, offset).await
}

/// Restores a missed connection event without changing the selection or settling a turn twice.
pub async fn restore_session<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<SessionHistory>, String> {
    let state = app.state::<AppState>();
    let client = state.active_client().await?;
    let page = connect::fetch_sessions_page(&client, None, None).await?;
    connect::load_latest_session(&state, &client, &page.sessions).await
}

/// Resumes a saved or live session and returns its full Rust-sanitised transcript.
pub async fn load_session_history<R: Runtime>(
    app: AppHandle<R>,
    session_id: String,
) -> Result<SessionHistory, String> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err("session_id must not be empty".to_owned());
    }
    let state = app.state::<AppState>();
    let ledger = app.state::<TurnLedger>();
    let selection = ledger.start_selection();
    let client = state.active_client().await?;
    let reply: Value = client
        .request("session.resume", json!({ "session_id": trimmed }))
        .await
        .map_err(|err| err.to_string())?;
    let history = sessions::parse_session_history(trimmed, reply)?;
    ledger.confirm_selection(&state, &client, selection, trimmed);
    Ok(history)
}

fn check_text(text: &str) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("message text must not be empty".to_owned());
    }
    if text.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "This message is too long to send. The limit is {} KB.",
            MAX_INPUT_BYTES / 1024
        ));
    }
    Ok(())
}

/// Submits a user prompt to an existing session or creates a new canonical session first. One that
/// has `waited` goes by itself, so its chat does not become the last one that the person used. The
/// profile then keeps `unsent`, which no longer holds this message.
pub(crate) async fn send_message<R: Runtime>(
    app: AppHandle<R>,
    session_id: Option<String>,
    text: String,
    waited: bool,
    unsent: Option<unsent::Kept>,
) -> Result<SendMessageAck, String> {
    check_text(&text)?;
    let state = app.state::<AppState>();
    let client = state.active_client().await?;
    let ledger = app.state::<TurnLedger>();
    let selection = (!waited).then(|| ledger.start_selection()).flatten();
    let sid = resolve_or_create_session(&client, &state, session_id).await?;
    let submission_id = state.next_op_id("sub");
    let canonical = client.has_session_authority();
    let epoch = canonical.then(|| client.replay_epoch());
    if let Err(err) = ledger.begin(&state, &sid, &submission_id, epoch) {
        let status = match ledger.replying_chat() {
            Some(chat) if chat == sid => sessions::HELD,
            Some(_) => sessions::HELD_ELSEWHERE,
            None => return Err(err),
        };
        let held = json!({ "status": status });
        return Ok(sessions::parse_submit_ack(sid, submission_id, &held));
    }
    let mut params = json!({ "session_id": sid, "text": text });
    if canonical {
        params["submission_id"] = json!(submission_id);
        params["approval_cards"] = json!(true);
    }
    unsent::before_send(&app, unsent).await;
    let mut reply = client.request::<Value>("prompt.submit", params).await;
    ledger.settle_submit(&submission_id, &reply);
    if canonical && matches!(reply, Err(RpcError::Timeout | RpcError::Protocol(_))) {
        // A message that the gateway holds was sent, so the page must not offer it again.
        let held = ledger.check_unanswered(&client, sid.clone(), submission_id.clone());
        if let Some(ack) = held.await {
            reply = Ok(ack);
        }
    }
    let reply = match reply {
        Ok(ack) => ack,
        // Refused, so the page offers the text again.
        Err(err @ RpcError::Rpc { .. }) => return Err(err.to_string()),
        // The gateway may hold the message, so the page keeps it in the chat it was sent to.
        Err(_) => json!({ "status": sessions::UNCONFIRMED }),
    };
    let ack = sessions::parse_submit_ack(sid, submission_id, &reply);
    if ack.status != sessions::UNCONFIRMED {
        ledger.confirm_selection(&state, &client, selection, &ack.session_id);
    }
    Ok(ack)
}

/// Returns the recovered-turn notice as the window shows it.
#[tauri::command]
pub fn recovery_notice(state: State<'_, AppState>, ledger: State<'_, TurnLedger>) -> RecoveryView {
    ledger.view(state.is_connected())
}

/// Dismisses the recovered-turn notice, removing its record unless the turn may still finish,
/// and returns what still shows, with the reason when the record stays.
#[tauri::command]
pub fn dismiss_recovery(state: State<'_, AppState>, ledger: State<'_, TurnLedger>) -> RecoveryView {
    let failed = ledger.dismiss().err();
    let mut view = ledger.view(state.is_connected());
    view.lines.extend(failed);
    view
}

/// Moves aside a turn record that cannot be read, and returns what still shows, with the reason
/// when the record stays. A record that can be read by now is checked instead.
#[tauri::command]
pub async fn move_recovery_file<R: Runtime>(app: AppHandle<R>) -> RecoveryView {
    let (state, ledger) = (app.state::<AppState>(), app.state::<TurnLedger>());
    let mut failed = ledger.set_aside();
    if failed == Ok(true) {
        match state.active_client().await {
            Ok(client) => drop(ledger.recover(&state, &client).await),
            Err(_) => failed = Err(RESUME_ERROR.to_owned()),
        }
    }
    let mut view = ledger.view(state.is_connected());
    view.lines.extend(failed.err());
    view
}

async fn answer_approval<R: Runtime>(
    app: AppHandle<R>,
    args: ApprovalArgs,
) -> Result<Value, String> {
    let client = app.state::<AppState>().active_client().await?;
    let choice = if args.allow { "once" } else { "deny" };
    let params = json!({
        "session_id": args.session_id,
        "request_id": args.request_id,
        "choice": choice,
    });
    let reply = client
        .request::<Value>("approval.respond", params)
        .await
        .map_err(|err| err.to_string())?;
    match reply["status"].as_str() {
        Some(status @ ("allowed" | "refused" | "ended")) => Ok(json!({"status":status})),
        _ => Err("The gateway did not confirm the answer.".to_owned()),
    }
}

/// Requests interruption (`session.interrupt`) of the active turn for `session_id`, naming the
/// message when the turn is this window's own.
pub async fn cancel_turn<R: Runtime>(
    app: AppHandle<R>,
    session_id: String,
) -> Result<CancelTurnAck, String> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err("session_id must not be empty".to_owned());
    }
    // Before the wait, in which this reply may end and the next one start.
    let target = app.state::<TurnLedger>().stop_target(trimmed);
    let client = app.state::<AppState>().active_client().await?;
    let mut params = json!({ "session_id": trimmed });
    if let Some(submission_id) = target {
        params["submission_id"] = json!(submission_id);
    }
    let reply: Value = client
        .request("session.interrupt", params)
        .await
        .map_err(|err| err.to_string())?;
    Ok(CancelTurnAck {
        session_id: trimmed.to_owned(),
        cancelled: reply["stop_requested"] != json!(false),
    })
}

fn parse_json_args<T: DeserializeOwned>(body: &InvokeBody) -> Result<T, String> {
    match body {
        InvokeBody::Json(value) => {
            serde_json::from_value(value.clone()).map_err(|err| format!("invalid arguments: {err}"))
        }
        InvokeBody::Raw(_) => Err("expected JSON IPC payload".to_owned()),
    }
}

fn dispatch_async<R, A, T, F, Fut>(invoke: Invoke<R>, handler: F)
where
    R: Runtime,
    A: DeserializeOwned + Send + 'static,
    T: Serialize + Send + 'static,
    F: FnOnce(AppHandle<R>, A) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, String>> + Send + 'static,
{
    let app = invoke.message.webview().app_handle().clone();
    let parsed = parse_json_args::<A>(invoke.message.payload());
    invoke.resolver.respond_async(async move {
        let args = parsed.map_err(InvokeError::from)?;
        handler(app, args).await.map_err(InvokeError::from)
    });
}

async fn resolve_or_create_session(
    client: &RpcClient,
    state: &AppState,
    session_id: Option<String>,
) -> Result<String, String> {
    if let Some(existing) = session_id.filter(|s| !s.trim().is_empty()) {
        return Ok(existing.trim().to_owned());
    }
    let params = if client.has_session_authority() {
        json!({ "request_id": state.next_op_id("req"), "source": "gui" })
    } else {
        json!({})
    };
    let created: Value = client
        .request("session.create", params)
        .await
        .map_err(settings::reason)?;
    created["session_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "The gateway did not start a new chat. Try again.".to_owned())
}

fn spawn_stream_forwarder<R: Runtime>(
    app: AppHandle<R>,
    generation: u64,
    mut events: mpsc::Receiver<RpcEvent>,
    replay_epoch: String,
) {
    tokio::spawn(async move {
        let mut accumulator = StreamAccumulator::for_connection(replay_epoch);
        while let Some(event) = events.recv().await {
            forward_rpc_event(&app, generation, &mut accumulator, event).await;
        }
    });
}

async fn forward_rpc_event<R: Runtime>(
    app: &AppHandle<R>,
    generation: u64,
    accumulator: &mut StreamAccumulator,
    event: RpcEvent,
) {
    let state = app.state::<AppState>();
    match event {
        RpcEvent::Notification(note) => {
            if let Some(stream_event) = accumulator.translate(&note) {
                state
                    .with_current_connection(generation, || {
                        match stream_event {
                            StreamEvent::MessageStart { .. } => {
                                app.state::<TurnLedger>().started(&note);
                            }
                            StreamEvent::MessageComplete { .. } => {
                                app.state::<TurnLedger>().complete(&note);
                            }
                            _ => {}
                        }
                        let _ = app.emit(CHAT_STREAM_EVENT, &stream_event);
                    })
                    .await;
            }
        }
        RpcEvent::Disconnected { reason } => {
            disconnect_generation(app, &state, generation, reason).await;
        }
    }
}

async fn disconnect_generation<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    generation: u64,
    reason: String,
) {
    state
        .disconnect_and_emit(generation, || {
            let _ = app.emit(CHAT_STREAM_EVENT, &StreamEvent::GatewayDisconnected);
            crate::owned::notify_connection_lost(app, generation, reason);
        })
        .await;
}

fn dispatch_sync_command<R: Runtime>(invoke: Invoke<R>) -> bool {
    let handler: fn(Invoke<R>) -> bool = tauri::generate_handler![
        app_info,
        save_background,
        gateway_status,
        validate_gateway_url,
        first_frame_ready,
        onboarding_status,
        dismiss_onboarding,
        recovery_notice,
        dismiss_recovery,
        move_recovery_file,
    ];
    handler(invoke)
}

/// Wires managed state and all Phase 1 and Phase 2 IPC commands onto a real or mock builder.
#[must_use]
pub fn configure_builder<R: Runtime>(builder: Builder<R>, state: AppState) -> Builder<R> {
    builder
        .manage(state)
        .manage(crate::owned::OwnedGateway::new())
        .manage(TurnLedger::default())
        .manage(migration::Migration::default())
        .plugin(links::guard())
        .invoke_handler(move |invoke| {
            match invoke.message.command() {
                "connect_gateway" => dispatch_async(invoke, |app, args: ConnectGatewayArgs| {
                    connect_gateway(app, args.url)
                }),
                "list_sessions" => {
                    dispatch_async(invoke, |app, args: ListSessionsArgs| {
                        list_sessions(app, args.limit, args.offset)
                    });
                }
                "plan_migration" => dispatch_async(invoke, migration::plan),
                "apply_migration" => dispatch_async(invoke, migration::apply),
                "answer_approval" => dispatch_async(invoke, answer_approval),
                "load_unsent" => dispatch_async(invoke, unsent::load),
                "save_unsent" => dispatch_async(invoke, unsent::save),
                "restore_session" => dispatch_async(invoke, |app, _: Value| restore_session(app)),
                "load_session_history" => {
                    dispatch_async(invoke, |app, args: SessionIdArgs| {
                        load_session_history(app, args.session_id)
                    });
                }
                "send_message" => {
                    dispatch_async(invoke, |app, args: SendMessageArgs| {
                        send_message(app, args.session_id, args.text, args.waited, args.unsent)
                    });
                }
                "cancel_turn" => {
                    dispatch_async(invoke, |app, args: SessionIdArgs| {
                        cancel_turn(app, args.session_id)
                    });
                }
                "open_link" => dispatch_async(invoke, |_, args: OpenLinkArgs| async move {
                    links::open(&args.address, links::browser_command).await
                }),
                "session_settings" => dispatch_async(invoke, settings::session_settings),
                "update_session_settings" => {
                    dispatch_async(invoke, settings::update_session_settings);
                }
                "chat_name" => dispatch_async(invoke, settings::chat_name),
                "save_provider_key" => dispatch_async(invoke, settings::save_provider_key),
                _ => return dispatch_sync_command(invoke),
            }
            true
        })
}

#[cfg(test)]
#[path = "ipc_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "background_ipc_tests.rs"]
mod background_tests;

#[cfg(test)]
#[path = "ipc_mode_tests.rs"]
mod mode_tests;

#[cfg(test)]
#[path = "ipc_approval_tests.rs"]
mod approval_tests;

#[cfg(test)]
#[path = "ipc_recovery_tests.rs"]
mod recovery_tests;

#[cfg(test)]
#[path = "ipc_restore_tests.rs"]
mod restore_tests;
