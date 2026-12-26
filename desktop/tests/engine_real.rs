// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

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
use tempfile::TempDir;

use reformed_desktop_tauri::engine::Endpoint;
use reformed_desktop_tauri::engine::EngineState;
use reformed_desktop_tauri::engine::Supervisor;
use reformed_desktop_tauri::gateway::GATEWAY_PROTOCOL;
use reformed_desktop_tauri::owned;
use reformed_desktop_tauri::rpc::GatewayToken;
use reformed_desktop_tauri::rpc::LoopbackTarget;
use reformed_desktop_tauri::rpc::RpcClient;
use reformed_desktop_tauri::rpc::RpcConfig;
use reformed_desktop_tauri::rpc::RpcError;
use reformed_desktop_tauri::rpc::resolve_loopback_target;
use reformed_desktop_tauri::sessions::SessionListPage;
use reformed_desktop_tauri::sessions::parse_session_list;

#[path = "support/engine.rs"]
mod support;

use support::ChildGuard;
use support::built_engine;
use support::invoke;
use support::invoke_raw;
use support::isolated_config;
use support::open_owned_window;
use support::require_or_skip_engine;

const CRASH_OUT_ENV: &str = "REFORMED_TAURI_CRASH_OWNER_OUT";
const CRASH_HOME_ENV: &str = "REFORMED_TAURI_CRASH_OWNER_HOME";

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
        matches!(second, Err(RpcError::Connect(ref msg)) if msg.ends_with("HTTP 409")),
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

#[test]
fn real_engine_runs_through_tauri_owned_lifecycle_and_shuts_down_on_exit() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let (app, webview, outcome) = open_owned_window(&engine, home.path());
    assert_eq!(outcome.status.state, "connected");
    assert_eq!(outcome.status.protocol, GATEWAY_PROTOCOL);
    let addr = resolve_loopback_target(outcome.status.endpoint.as_deref().expect("endpoint"))
        .expect("valid endpoint")
        .addr;

    let page: SessionListPage = invoke(&webview, "list_sessions", json!({}));
    assert!(page.sessions.is_empty());

    owned::shutdown(app.handle());
    assert_port_closes_within_10s(addr);
}

#[test]
fn real_engine_sets_and_clears_the_model_of_a_new_chat() {
    const MODEL: &str = "ollama:llama3:8b";
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let (app, webview, _) = open_owned_window(&engine, home.path());

    let fresh: Value = invoke(&webview, "session_settings", json!({ "sessionId": null }));
    assert_eq!(fresh["session"], Value::Null);

    let chosen: Value = invoke(
        &webview,
        "update_session_settings",
        json!({ "sessionId": null, "setting": "model", "value": MODEL }),
    );
    assert_eq!(chosen["error"], Value::Null);
    assert_eq!(chosen["session"]["override"]["model"], MODEL);

    let sid = &chosen["session"]["session_id"];
    let cleared: Value = invoke(
        &webview,
        "update_session_settings",
        json!({ "sessionId": sid, "setting": "model", "value": null }),
    );
    assert_eq!(cleared["error"], Value::Null);
    let settings: Value = invoke(&webview, "session_settings", json!({ "sessionId": sid }));
    assert_eq!(&settings["session"]["session_id"], sid);
    assert_eq!(settings["session"]["override"]["model"], Value::Null);

    owned::shutdown(app.handle());
}

/// An accepted key needs a provider that answers, so this covers only the refusal of an empty one.
#[test]
fn real_engine_refuses_to_check_an_empty_provider_key() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let (app, webview, _) = open_owned_window(&engine, home.path());

    let refused = invoke_raw(
        &webview,
        "save_provider_key",
        json!({ "provider": "openai", "apiKey": "", "model": null }),
    )
    .expect_err("OpenAI needs a key");
    assert_eq!(
        refused,
        "Could not finish the check: api_key is required for this provider"
    );

    owned::shutdown(app.handle());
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

fn wait_for_published_addr(parent: &mut ChildGuard, addr_file: &Path) -> SocketAddr {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(
            parent.0.try_wait().expect("try_wait").is_none(),
            "crash owner helper exited before writing engine addr"
        );
        if let Ok(raw) = fs::read_to_string(addr_file)
            && let Ok(addr) = raw.trim().parse()
        {
            return addr;
        }
        assert!(
            Instant::now() < deadline,
            "engine addr was not published in time"
        );
        std::thread::sleep(Duration::from_millis(25));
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
    let mut parent = ChildGuard(
        Command::new(exe)
            .args(["--exact", "crash_owner_helper", "--nocapture"])
            .env(CRASH_OUT_ENV, &addr_file)
            .env(CRASH_HOME_ENV, home.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn crash owner helper"),
    );

    let addr = wait_for_published_addr(&mut parent, &addr_file);
    TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .expect("real engine must listen while parent is alive");

    parent.kill_and_reap();
    assert_port_closes_within_10s(addr);
}

#[test]
fn real_engine_refuses_auto_spawn_when_admissions_lock_is_already_held() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    let lock_path = home.path().join("desktop_admissions.lock");
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .expect("open admissions lock");
    lock_file
        .try_lock()
        .expect("simulate existing gateway holding admissions lock");

    let cfg = isolated_config(&engine, home.path(), Arc::new(Mutex::new(Vec::new())));
    let (tx, states) = channel();
    let _supervisor = Supervisor::start(
        cfg,
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    let stopped_reason = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match states.recv_timeout(left).expect("expected Stopped state") {
            EngineState::Stopped { reason } => break reason,
            EngineState::Starting => {}
            other => panic!(
                "must not start volatile second gateway: {}",
                other.message()
            ),
        }
    };
    assert!(
        stopped_reason.starts_with("Another gateway is already using this profile"),
        "{stopped_reason}"
    );
    drop(lock_file);
}

#[test]
fn real_engine_refuses_corrupt_admissions_db_before_publishing_running() {
    let Some(engine) = require_or_skip_engine() else {
        return;
    };
    let home = TempDir::new().expect("tempdir");
    fs::write(home.path().join("desktop_admissions.db"), [7_u8; 200])
        .expect("write corrupt admissions db");

    let cfg = isolated_config(&engine, home.path(), Arc::new(Mutex::new(Vec::new())));
    let (tx, states) = channel();
    let _supervisor = Supervisor::start(
        cfg,
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );

    let deadline = Instant::now() + Duration::from_secs(60);
    let mut seen_running = false;
    let stopped_reason = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match states.recv_timeout(left).expect("expected Stopped state") {
            EngineState::Stopped { reason } => break reason,
            EngineState::Running(_) => {
                seen_running = true;
            }
            EngineState::Starting | EngineState::Restarting { .. } | EngineState::Attached(_) => {}
        }
    };
    assert!(!seen_running);
    assert!(stopped_reason.contains("safe storage for your messages"));
}
