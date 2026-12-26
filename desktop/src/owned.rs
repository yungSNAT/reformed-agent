// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Tauri v2 managed lifecycle glue for an owned child `reformed desktop-gateway --private`.

use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use tauri::AppHandle;
use tauri::Emitter;
use tauri::Manager;
use tauri::Runtime;

use crate::background::Choice;
use crate::engine::Clock;
use crate::engine::Config;
use crate::engine::EngineState;
use crate::engine::Resolve;
use crate::engine::Supervisor;
use crate::engine::SystemClock;
use crate::ipc;
use crate::rpc::GatewayToken;
use crate::sessions::ConnectOutcome;
use crate::state::AppState;

/// Tauri event emitted whenever the owned child engine transitions lifecycle states.
pub const GATEWAY_STATUS_EVENT: &str = "desktop://gateway-status";
/// Tauri event emitted once the owned child gateway finishes WebSocket handshake and hydration.
pub const GATEWAY_CONNECTED_EVENT: &str = "desktop://gateway-connected";

struct OwnedSlot {
    supervisor: Option<Supervisor>,
    active_run: u64,
    connected_gen: u64,
    stopped: bool,
    /// The attach loop's resolver and clock, kept so Connect can restart a loop that stopped.
    attach: Option<(Resolve, Arc<dyn Clock>)>,
}

impl OwnedSlot {
    /// Reserve the slot until the previous thread has finished its last callback.
    fn begin_start<R: Runtime>(&mut self, app: &AppHandle<R>) -> Option<Supervisor> {
        self.active_run = 0;
        self.connected_gen = 0;
        publish_locked_status(app, "starting", None, Some(EngineState::Starting.message()));
        self.supervisor.take()
    }
}

/// Managed Tauri state owning the child gateway supervisor and its clean shutdown path.
pub struct OwnedGateway {
    inner: Mutex<OwnedSlot>,
}

impl Default for OwnedGateway {
    fn default() -> Self {
        Self::new()
    }
}

impl OwnedGateway {
    /// Creates an idle owned-gateway slot; no child process starts until explicitly configured.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(OwnedSlot {
                supervisor: None,
                active_run: 0,
                connected_gen: 0,
                stopped: false,
                attach: None,
            }),
        }
    }

    /// Stops and joins any active child supervisor so no orphan engine process remains.
    pub fn shutdown_supervisor(&self) {
        if let Some(mut sup) = self.retire_supervisor_slot() {
            sup.stop();
        }
    }

    /// Marks owned recovery retired under lock and returns any supervisor to stop outside locks.
    pub(crate) fn retire_supervisor_slot(&self) -> Option<Supervisor> {
        let mut slot = self
            .inner
            .lock()
            .expect("owned gateway lock should not be poisoned");
        slot.stopped = true;
        slot.attach = None;
        slot.active_run = 0;
        slot.connected_gen = 0;
        slot.supervisor.take()
    }

    /// Install before the new thread's first callback can observe an empty slot.
    fn install_supervisor(&self, start: impl FnOnce() -> Supervisor) -> bool {
        let mut slot = self
            .inner
            .lock()
            .expect("owned gateway lock should not be poisoned");
        if slot.stopped || slot.supervisor.is_some() {
            return false;
        }
        slot.supervisor = Some(start());
        true
    }
}

/// Starts the owned child gateway during Tauri `setup`, or with `--attach-gateway` attaches to
/// the profile's shared gateway, unless an explicit `--gateway-url` override was given.
pub fn start_owned_for_app<R: Runtime>(app: &AppHandle<R>) {
    start_owned_with_discovery(app, &mut Config::discover);
}

pub(crate) fn start_owned_with_discovery<R: Runtime>(
    app: &AppHandle<R>,
    discover: &mut dyn FnMut(&Path) -> Result<Config, String>,
) {
    let state = app.state::<AppState>();
    // A smoke run (`--exit-after-first-frame`) neither starts nor attaches to a gateway.
    if state.gateway_status().endpoint.is_some() || state.app_info().exit_after_first_frame {
        return;
    }
    let Some(home) = state.home_dir() else {
        return;
    };
    if !state.is_owned_mode() {
        let config = if state.background == Some(Choice::Keep) {
            match discover(&home) {
                Ok(config) => Some(config),
                Err(reason) => {
                    publish_if_active(app, "stopped", None, Some(reason));
                    return;
                }
            }
        } else {
            None
        };
        let resolve: Resolve = Arc::new(move || crate::attach::resolve(&home));
        start_attached_with_clock(app, resolve, None, config);
        return;
    }
    match discover(&home) {
        Ok(config) => match joinable(state.background, home) {
            Some(resolve) => start_private_or_join(app, config, resolve, None),
            None => start_owned_with_config(app, config),
        },
        Err(reason) => publish_if_active(app, "stopped", None, Some(reason)),
    }
}

/// How to find a running gateway that this window may join. `--private-engine` leaves no choice
/// in `background`, and it never joins.
fn joinable(background: Option<Choice>, home: PathBuf) -> Option<Resolve> {
    background.map(|_| -> Resolve { Arc::new(move || crate::attach::resolve(&home)) })
}

/// Starts supervising an explicit engine `Config` and wires auto-connect on `Running`.
pub fn start_owned_with_config<R: Runtime>(app: &AppHandle<R>, config: Config) {
    start_owned_with_clock(app, config, None);
}

pub(crate) fn start_owned_with_clock<R: Runtime>(
    app: &AppHandle<R>,
    config: Config,
    clock: Option<Arc<dyn Clock>>,
) {
    start_supervised(app, None, |on_change| match clock {
        Some(custom) => Supervisor::start_with_clock(config, custom, on_change),
        None => Supervisor::start(config, on_change),
    });
}

/// Attaches to the shared gateway `resolve` finds; closing the app never stops that gateway.
pub(crate) fn start_attached_with_clock<R: Runtime>(
    app: &AppHandle<R>,
    resolve: Resolve,
    clock: Option<Arc<dyn Clock>>,
    config: Option<Config>,
) {
    let clock = clock.unwrap_or_else(|| Arc::new(SystemClock(std::time::Instant::now())));
    let attach = Some((Arc::clone(&resolve), Arc::clone(&clock)));
    let home = app.state::<AppState>().home_dir();
    start_supervised(app, attach, |on_change| {
        let Some(config) = config else {
            return Supervisor::attach(home, resolve, clock, on_change);
        };
        let handle = app.clone();
        Supervisor::background(
            config,
            resolve,
            clock,
            on_change,
            Box::new(move |reason| {
                let owned = handle.state::<OwnedGateway>();
                let mut slot = owned
                    .inner
                    .lock()
                    .expect("owned gateway lock should not be poisoned");
                slot.attach = None;
                handle.state::<AppState>().fall_back(reason);
            }),
        )
    });
}

/// Starts a private gateway, or joins the profile's shared gateway when that already runs.
/// Closing the app never stops a gateway that it joined.
pub(crate) fn start_private_or_join<R: Runtime>(
    app: &AppHandle<R>,
    config: Config,
    resolve: Resolve,
    clock: Option<Arc<dyn Clock>>,
) {
    let clock = clock.unwrap_or_else(|| Arc::new(SystemClock(std::time::Instant::now())));
    let attach = (Arc::clone(&resolve), Arc::clone(&clock));
    let handle = app.clone();
    let joined = Box::new(move || record_join(&handle, attach));
    start_supervised(app, None, |on_change| {
        Supervisor::private_or_join(config, resolve, clock, on_change, joined)
    });
}

/// Records that this window joined a running gateway, unless the person connected elsewhere or
/// closed the app during the look-up.
fn record_join<R: Runtime>(app: &AppHandle<R>, attach: (Resolve, Arc<dyn Clock>)) {
    let owned = app.state::<OwnedGateway>();
    let mut slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    if slot.stopped {
        return;
    }
    slot.attach = Some(attach);
    app.state::<AppState>().join_shared();
}

fn start_supervised<R: Runtime>(
    app: &AppHandle<R>,
    attach: Option<(Resolve, Arc<dyn Clock>)>,
    start: impl FnOnce(Arc<dyn Fn(&EngineState) + Send + Sync>) -> Supervisor,
) {
    let previous = {
        let owned = app.state::<OwnedGateway>();
        let mut slot = owned
            .inner
            .lock()
            .expect("owned gateway lock should not be poisoned");
        slot.stopped = false;
        app.state::<AppState>().set_can_reattach(attach.is_some());
        slot.attach = attach;
        slot.begin_start(app)
    };
    replace_supervisor(app, previous, start);
}

fn replace_supervisor<R: Runtime>(
    app: &AppHandle<R>,
    previous: Option<Supervisor>,
    start: impl FnOnce(Arc<dyn Fn(&EngineState) + Send + Sync>) -> Supervisor,
) -> bool {
    if let Some(mut old) = previous {
        old.stop();
    }

    let handle = app.clone();
    app.state::<OwnedGateway>()
        .install_supervisor(|| start(Arc::new(move |state| handle_engine_state(&handle, state))))
}

/// Gracefully closes the active RPC connection and stops/reaps the child gateway on exit.
pub fn shutdown<R: Runtime>(app: &AppHandle<R>) {
    app.state::<AppState>().close_active_client_now();
    app.state::<OwnedGateway>().shutdown_supervisor();
}

/// Publishes why the active WebSocket closed and, when it was the supervisor's, has it reconnect.
pub(crate) fn notify_connection_lost<R: Runtime>(
    app: &AppHandle<R>,
    generation: u64,
    reason: String,
) {
    let owned = app.state::<OwnedGateway>();
    let mut slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    if slot.stopped || generation == 0 || slot.connected_gen != generation {
        publish_failure(app, "connected", "disconnected", reason);
        return;
    }
    publish_failure(app, "connected", "restarting", reason);
    let run = slot.active_run;
    slot.connected_gen = 0;
    if let Some(sup) = slot.supervisor.as_ref() {
        sup.connection_lost(run);
    }
}

fn handle_engine_state<R: Runtime>(app: &AppHandle<R>, engine_state: &EngineState) {
    let pending_connect = {
        let owned = app.state::<OwnedGateway>();
        let mut slot = owned
            .inner
            .lock()
            .expect("owned gateway lock should not be poisoned");
        if slot.stopped {
            return;
        }
        match engine_state {
            EngineState::Starting => {
                publish_locked_status(app, "starting", None, Some(engine_state.message()));
                None
            }
            EngineState::Running(_) | EngineState::Attached(_) => {
                begin_connect(app, &mut slot, engine_state)
            }
            EngineState::Restarting { .. } => {
                publish_locked_status(app, "restarting", None, Some(engine_state.message()));
                None
            }
            EngineState::Stopped { .. } => {
                publish_locked_status(app, "stopped", None, Some(engine_state.message()));
                None
            }
        }
    };
    if let Some((url, token, run)) = pending_connect {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            connect_owned_run(handle, url, token, run).await;
        });
    }
}

/// Records the ready gateway's run as active and publishes `connecting` before the dial.
fn begin_connect<R: Runtime>(
    app: &AppHandle<R>,
    slot: &mut OwnedSlot,
    engine_state: &EngineState,
) -> Option<(String, GatewayToken, u64)> {
    let (addr, token, run) = engine_state.dial_target()?;
    slot.active_run = run;
    slot.connected_gen = 0;
    let url = format!("ws://{addr}/api/ws");
    let detail = Some(engine_state.message());
    publish_locked_status(app, "connecting", Some(url.clone()), detail);
    Some((url, token, run))
}

/// Atomically verifies `run` is still active and records `generation` while the caller holds
/// `AppState`'s connection lock so obsolete runs can never replace a newer live client.
pub(crate) fn try_claim_run_generation<R: Runtime>(
    app: &AppHandle<R>,
    run: u64,
    generation: u64,
) -> bool {
    let owned = app.state::<OwnedGateway>();
    let mut slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    if slot.stopped || slot.active_run != run {
        return false;
    }
    slot.connected_gen = generation;
    if slot.attach.is_some()
        && let Some(supervisor) = &slot.supervisor
    {
        supervisor.connection_established(run);
    }
    true
}

/// Whether the attach loop, not the user, connects this window to the shared gateway: `None`
/// when it does not, `Some(true)` when a stopped loop was started again with its resolver.
pub(crate) fn attach_loop_takes_connect<R: Runtime>(app: &AppHandle<R>) -> Option<bool> {
    if app.state::<AppState>().is_owned_mode() {
        return None;
    }
    let (resolve, clock, previous) = {
        let owned = app.state::<OwnedGateway>();
        let mut slot = owned
            .inner
            .lock()
            .expect("owned gateway lock should not be poisoned");
        let (resolve, clock) = slot.attach.clone()?;
        // No supervisor here means that another window is already restarting it.
        if !matches!(
            slot.supervisor.as_ref().map(Supervisor::state),
            Some(EngineState::Stopped { .. })
        ) {
            return Some(false);
        }
        (resolve, clock, slot.begin_start(app))
    };
    let home = app.state::<AppState>().home_dir();
    Some(replace_supervisor(app, previous, |on_change| {
        Supervisor::attach(home, resolve, clock, on_change)
    }))
}

/// Retires owned automatic recovery when the user commits an explicit gateway connection,
/// returning any active supervisor to stop outside the connection lock.
pub(crate) fn retire_for_explicit_connect<R: Runtime>(app: &AppHandle<R>) -> Option<Supervisor> {
    app.state::<OwnedGateway>().retire_supervisor_slot()
}

pub(crate) async fn connect_owned_run<R: Runtime>(
    app: AppHandle<R>,
    url: String,
    token: GatewayToken,
    run: u64,
) {
    if !is_active_run(&app, run) {
        return;
    }
    match ipc::connect_owned_gateway(app.clone(), url, token, run).await {
        Ok(Some((generation, outcome))) => {
            finalize_owned_connect(&app, run, generation, outcome).await;
        }
        Ok(None) => {}
        Err(err) => {
            handle_connect_failure(&app, run, err);
        }
    }
}

async fn finalize_owned_connect<R: Runtime>(
    app: &AppHandle<R>,
    run: u64,
    generation: u64,
    outcome: ConnectOutcome,
) {
    let mut published = false;
    let _ = app
        .state::<AppState>()
        .with_current_connection(generation, || {
            if is_active_connected_run(app, run, generation) {
                let _ = app.emit(GATEWAY_STATUS_EVENT, &outcome.status);
                let _ = app.emit(GATEWAY_CONNECTED_EVENT, &outcome);
                published = true;
            }
        })
        .await;
    if !published {
        let _ = app
            .state::<AppState>()
            .close_client_for_generation(generation)
            .await;
    }
}

fn handle_connect_failure<R: Runtime>(app: &AppHandle<R>, run: u64, err: String) {
    let notify = {
        let owned = app.state::<OwnedGateway>();
        let slot = owned
            .inner
            .lock()
            .expect("owned gateway lock should not be poisoned");
        if slot.stopped || slot.active_run != run {
            return;
        }
        publish_failure(app, "connecting", "restarting", err);
        slot.supervisor.as_ref().map(Supervisor::lost_notifier)
    };
    if let Some(lost) = notify {
        lost(run);
    }
}

fn publish_if_active<R: Runtime>(
    app: &AppHandle<R>,
    state_label: &str,
    endpoint: Option<String>,
    detail: Option<String>,
) {
    let owned = app.state::<OwnedGateway>();
    let slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    if slot.stopped {
        return;
    }
    publish_locked_status(app, state_label, endpoint, detail);
}

/// Publishes a failure whilst `from` is still the state, so that a late one never replaces what
/// the supervisor has said since.
fn publish_failure<R: Runtime>(app: &AppHandle<R>, from: &str, to: &str, reason: String) {
    let status = app.state::<AppState>().gateway_status();
    if status.state == from {
        publish_locked_status(app, to, status.endpoint, Some(reason));
    }
}

fn publish_locked_status<R: Runtime>(
    app: &AppHandle<R>,
    state_label: &str,
    endpoint: Option<String>,
    detail: Option<String>,
) {
    let status = app
        .state::<AppState>()
        .update_owned_status(state_label, endpoint, detail);
    let _ = app.emit(GATEWAY_STATUS_EVENT, &status);
}

#[cfg(test)]
fn record_active_run<R: Runtime>(app: &AppHandle<R>, run: u64) {
    let owned = app.state::<OwnedGateway>();
    let mut slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    slot.active_run = run;
    slot.connected_gen = 0;
}

fn is_active_run<R: Runtime>(app: &AppHandle<R>, run: u64) -> bool {
    let owned = app.state::<OwnedGateway>();
    let slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    !slot.stopped && slot.active_run == run
}

fn is_active_connected_run<R: Runtime>(app: &AppHandle<R>, run: u64, generation: u64) -> bool {
    let owned = app.state::<OwnedGateway>();
    let slot = owned
        .inner
        .lock()
        .expect("owned gateway lock should not be poisoned");
    !slot.stopped && slot.active_run == run && slot.connected_gen == generation
}

#[cfg(test)]
#[path = "owned_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "owned_race_tests.rs"]
mod race_tests;

#[cfg(test)]
#[path = "owned_attach_tests.rs"]
mod attach_tests;
