//! Real-engine integration tests exercising `reformed desktop-gateway --private` through both
//! `engine::Supervisor` and the Tauri v2 `owned` lifecycle.
//!
//! Skips cleanly when `reformed[.exe]` is not present beside the target binaries unless
//! `REFORMED_TEST_REQUIRE_ENGINE=1` is set in the environment.

use std::fs;
use std::net::SocketAddr;
use std::net::TcpStream;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;
use tauri::Listener;
use tauri::WebviewWindowBuilder;
use tauri::ipc::CallbackFn;
use tauri::ipc::InvokeBody;
use tauri::test::INVOKE_KEY;
use tauri::test::get_ipc_response;
use tauri::test::mock_builder;
use tauri::test::mock_context;
use tauri::test::noop_assets;
use tauri::webview::InvokeRequest;
use tempfile::TempDir;

use reformed_desktop_tauri::engine::Config;
use reformed_desktop_tauri::engine::Endpoint;
use reformed_desktop_tauri::engine::EngineState;
use reformed_desktop_tauri::engine::Supervisor;
use reformed_desktop_tauri::gateway::GATEWAY_PROTOCOL;
use reformed_desktop_tauri::ipc;
use reformed_desktop_tauri::owned;
use reformed_desktop_tauri::rpc::GatewayToken;
use reformed_desktop_tauri::rpc::LoopbackTarget;
use reformed_desktop_tauri::rpc::RpcClient;
use reformed_desktop_tauri::rpc::RpcConfig;
use reformed_desktop_tauri::rpc::RpcError;
use reformed_desktop_tauri::rpc::resolve_loopback_target;
use reformed_desktop_tauri::sessions::ConnectOutcome;
use reformed_desktop_tauri::sessions::SessionListPage;
use reformed_desktop_tauri::sessions::parse_session_list;
use reformed_desktop_tauri::state::AppState;

const CRASH_OUT_ENV: &str = "REFORMED_TAURI_CRASH_OWNER_OUT";
const CRASH_HOME_ENV: &str = "REFORMED_TAURI_CRASH_OWNER_HOME";

fn built_engine() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let debug = exe.parent()?.parent()?;
    let suffix = std::env::consts::EXE_SUFFIX;
    let candidate = debug.join(format!("reformed{suffix}"));
    candidate.is_file().then_some(candidate)
}

fn require_or_skip_engine() -> Option<PathBuf> {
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

fn isolated_config(engine: &Path, home: &Path, logs: Arc<Mutex<Vec<String>>>) -> Config {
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

fn wait_for_running(rx: &std::sync::mpsc::Receiver<EngineState>) -> Endpoint {
    let end = Instant::now() + Duration::from_secs(120);
    loop {
        let left = end.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left).expect("engine did not become ready") {
            EngineState::Running(ep) => return ep,
            EngineState::Starting => {}
            other => panic!("unexpected engine state: {}", other.message()),
        }
    }
}

fn assert_port_closes_within_10s(addr: SocketAddr) {
    let closed = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err()
    });
    assert!(closed, "engine port {addr} stayed open after stop");
}

async fn verify_private_rpc_session(target: &LoopbackTarget, bearer: &GatewayToken) {
    let (client, _events, replay_epoch) =
        RpcClient::connect(target, Some(bearer), RpcConfig::default())
            .await
            .expect("canonical private handshake should succeed");
    assert_eq!(client.protocol_name(), GATEWAY_PROTOCOL);
    assert!(client.has_session_authority());
    assert!(!replay_epoch.is_empty());

    let second = RpcClient::connect(target, Some(bearer), RpcConfig::default()).await;
    assert!(
        matches!(second, Err(RpcError::Connect(ref msg)) if msg == "HTTP 409"),
        "second dial to private child gateway must get HTTP 409"
    );

    let created: Value = client
        .request(
            "session.create",
            json!({
                "request_id": "desktop-real-smoke-00000001",
                "source": "gui"
            }),
        )
        .await
        .expect("session.create should succeed");
    let sid = created["session_id"]
        .as_str()
        .expect("session.create must return session_id");
    assert!(!sid.is_empty());

    let resumed: Value = client
        .request("session.resume", json!({ "session_id": sid }))
        .await
        .expect("session.resume should succeed for created session");
    let history =
        reformed_desktop_tauri::sessions::parse_session_history(sid, resumed).expect("history");
    assert_eq!(history.session_id, sid);

    let listed: Value = client
        .request("session.list", json!({ "limit": 20, "offset": 0 }))
        .await
        .expect("session.list should succeed");
    let page = parse_session_list(listed).expect("valid session list");
    assert!(page.next_offset.is_none());
    client.close();
}

#[test]
fn real_engine_handshake_sessions_409_redaction_and_clean_stop() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let logs = Arc::new(Mutex::new(Vec::new()));
    let cfg = isolated_config(&engine, home.path(), Arc::clone(&logs));
    let (tx, states) = channel();
    let mut supervisor = Supervisor::start(
        cfg,
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );

    let endpoint = wait_for_running(&states);
    assert!(endpoint.addr.ip().is_loopback());
    let token_raw = endpoint.token.expose().to_owned();
    let target = resolve_loopback_target(&format!("ws://{}/api/ws", endpoint.addr))
        .expect("loopback target");
    let bearer = endpoint.token.to_gateway_token();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(verify_private_rpc_session(&target, &bearer));

    supervisor.stop();
    assert_port_closes_within_10s(endpoint.addr);
    let captured = logs.lock().expect("log lock").clone();
    assert!(
        captured.iter().all(|line| !line.contains(&token_raw)),
        "session token must never appear in captured engine logs"
    );
}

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

#[test]
fn real_engine_runs_through_tauri_owned_lifecycle_and_shuts_down_on_exit() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let cfg = isolated_config(&engine, home.path(), Arc::new(Mutex::new(Vec::new())));
    let state = AppState::with_home(false, false, None, Some(home.path().to_path_buf()));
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

    owned::start_owned_with_config(app.handle(), cfg);
    let outcome = wait_owned_outcome(&connected);
    assert_eq!(outcome.status.state, "connected");
    assert_eq!(outcome.status.protocol, GATEWAY_PROTOCOL);
    let addr = resolve_loopback_target(outcome.status.endpoint.as_deref().expect("endpoint"))
        .expect("valid endpoint")
        .addr;

    let req = InvokeRequest {
        cmd: "list_sessions".to_owned(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: webview.url().expect("webview url"),
        body: InvokeBody::Json(json!({})),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_owned(),
    };
    let page: SessionListPage = get_ipc_response(&webview, req)
        .expect("list_sessions IPC must succeed")
        .deserialize()
        .expect("valid SessionListPage");
    assert!(page.sessions.is_empty());

    owned::shutdown(app.handle());
    assert_port_closes_within_10s(addr);
}

#[test]
fn crash_owner_helper() {
    let Some(out_path) = std::env::var_os(CRASH_OUT_ENV) else {
        return;
    };
    let home = PathBuf::from(std::env::var_os(CRASH_HOME_ENV).expect("crash home env"));
    let engine = built_engine().expect("reformed binary must exist for crash helper");
    let cfg = isolated_config(&engine, &home, Arc::new(Mutex::new(Vec::new())));
    let (tx, states) = channel();
    let _supervisor = Supervisor::start(
        cfg,
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );
    let endpoint = wait_for_running(&states);
    fs::write(out_path, endpoint.addr.to_string()).expect("write ready addr");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn hard_killed_parent_stops_real_engine_via_stdin_pipe_eof() {
    if require_or_skip_engine().is_none() {
        return;
    }
    let home = TempDir::new().expect("tempdir");
    let addr_file = home.path().join("owner-addr.txt");
    let exe = std::env::current_exe().expect("test exe path");
    let mut parent = Command::new(exe)
        .args(["--exact", "crash_owner_helper", "--nocapture"])
        .env(CRASH_OUT_ENV, &addr_file)
        .env(CRASH_HOME_ENV, home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn crash owner helper");

    let deadline = Instant::now() + Duration::from_secs(120);
    while !addr_file.is_file() && Instant::now() < deadline {
        assert!(
            parent.try_wait().expect("try_wait").is_none(),
            "crash owner helper exited before writing engine addr"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let raw_addr = fs::read_to_string(&addr_file).expect("read engine addr");
    let addr: SocketAddr = raw_addr.trim().parse().expect("valid socket addr");
    TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .expect("real engine must listen while parent is alive");

    let _ = parent.kill();
    let _ = parent.wait();
    assert_port_closes_within_10s(addr);
}
