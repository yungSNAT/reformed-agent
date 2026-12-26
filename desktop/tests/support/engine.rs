// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! What the real-engine tests share: the built `reformed`, an isolated home for it, and a mock
//! window that connects to it.

use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use serde::de::DeserializeOwned;
use serde_json::Value;
use tauri::App;
use tauri::AppHandle;
use tauri::Listener;
use tauri::WebviewWindow;
use tauri::WebviewWindowBuilder;
use tauri::ipc::CallbackFn;
use tauri::ipc::InvokeBody;
use tauri::ipc::InvokeResponseBody;
use tauri::test::INVOKE_KEY;
use tauri::test::MockRuntime;
use tauri::test::get_ipc_response;
use tauri::test::mock_builder;
use tauri::test::mock_context;
use tauri::test::noop_assets;
use tauri::webview::InvokeRequest;

use reformed_desktop_tauri::engine::Config;
use reformed_desktop_tauri::ipc;
use reformed_desktop_tauri::owned;
use reformed_desktop_tauri::sessions::ConnectOutcome;
use reformed_desktop_tauri::state::AppState;

pub fn built_engine() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let debug = exe.parent()?.parent()?;
    let suffix = std::env::consts::EXE_SUFFIX;
    let candidate = debug.join(format!("reformed{suffix}"));
    candidate.is_file().then_some(candidate)
}

pub fn require_or_skip_engine() -> Option<PathBuf> {
    let engine = built_engine();
    if engine.is_none() {
        assert!(
            std::env::var_os("REFORMED_TEST_REQUIRE_ENGINE").is_none(),
            "REFORMED_TEST_REQUIRE_ENGINE is set but no reformed binary was found beside target"
        );
        eprintln!("skipped: reformed binary not present beside desktop target");
    }
    engine
}

pub fn isolated_config(engine: &Path, home: &Path, logs: Arc<Mutex<Vec<String>>>) -> Config {
    let mut cfg = Config::new(engine.to_owned(), home.to_owned());
    cfg.ready_deadline = Duration::from_secs(120);
    cfg.probe_deadline = Duration::from_secs(120);
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        cfg.extra_env.push((key.into(), home.into()));
    }
    cfg.extra_env
        .push(("NO_PROXY".into(), "127.0.0.1,localhost".into()));
    cfg.log = Arc::new(move |line: &str| {
        logs.lock().expect("log lock").push(line.to_owned());
    });
    cfg
}

/// A mock app, its window and what the window learnt when it connected.
pub type Window = (App<MockRuntime>, WebviewWindow<MockRuntime>, ConnectOutcome);

fn wait_owned_outcome(slot: &Arc<Mutex<Option<ConnectOutcome>>>) -> ConnectOutcome {
    let deadline = Instant::now() + Duration::from_secs(120);
    while slot.lock().expect("conn lock").is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    slot.lock()
        .expect("conn lock")
        .clone()
        .expect("owned lifecycle should connect to real engine")
}

/// Opens a mock window that owns `engine` and waits until it is connected.
pub fn open_owned_window(engine: &Path, home: &Path) -> Window {
    let cfg = isolated_config(engine, home, Arc::new(Mutex::new(Vec::new())));
    let state = AppState::with_home(false, false, None, Some(home.to_path_buf()));
    open_window(state, |app| owned::start_owned_with_config(app, cfg))
}

/// Opens a mock window with `state`, starts its gateway connection with `start` and waits until
/// it is connected.
pub fn open_window(state: AppState, start: impl FnOnce(&AppHandle<MockRuntime>)) -> Window {
    let app = ipc::configure_builder(mock_builder(), state)
        .build(mock_context(noop_assets()))
        .expect("mock tauri app");
    let webview = WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .expect("mock webview");

    let connected = Arc::new(Mutex::new(None::<ConnectOutcome>));
    let conn_sink = Arc::clone(&connected);
    app.handle()
        .listen(owned::GATEWAY_CONNECTED_EVENT, move |evt| {
            if let Ok(outcome) = serde_json::from_str::<ConnectOutcome>(evt.payload()) {
                *conn_sink.lock().expect("conn lock") = Some(outcome);
            }
        });

    start(app.handle());
    let outcome = wait_owned_outcome(&connected);
    (app, webview, outcome)
}

pub fn invoke<T: DeserializeOwned>(
    webview: &WebviewWindow<MockRuntime>,
    cmd: &str,
    body: Value,
) -> T {
    invoke_raw(webview, cmd, body)
        .expect("IPC command must succeed")
        .deserialize()
        .expect("IPC reply must have the expected shape")
}

pub fn invoke_raw(
    webview: &WebviewWindow<MockRuntime>,
    cmd: &str,
    body: Value,
) -> Result<InvokeResponseBody, Value> {
    let req = InvokeRequest {
        cmd: cmd.to_owned(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: webview.url().expect("webview url"),
        body: InvokeBody::Json(body),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_owned(),
    };
    get_ipc_response(webview, req)
}

/// Ends the program when a test ends, however it ends.
pub struct ChildGuard(pub Child);

impl ChildGuard {
    pub fn kill_and_reap(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}
