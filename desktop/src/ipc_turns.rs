// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The commands that stop a turn, and that show and clear the notice about an interrupted one.

use serde_json::Value;
use serde_json::json;
use tauri::AppHandle;
use tauri::Manager;
use tauri::Runtime;
use tauri::State;

use crate::recovery::RESUME_ERROR;
use crate::recovery::RecoveryView;
use crate::recovery::TurnLedger;
use crate::sessions::CancelTurnAck;
use crate::state::AppState;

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
pub async fn move_recovery_file<R: Runtime>(
    app: AppHandle<R>,
    _: Value,
) -> Result<RecoveryView, String> {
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
    Ok(view)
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
