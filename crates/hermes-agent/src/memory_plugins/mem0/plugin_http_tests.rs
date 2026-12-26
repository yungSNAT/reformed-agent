// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::ffi::OsStr;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::io::Write;
use std::net::TcpListener;
use std::net::TcpStream;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use hermes_core::sync::MutexExt;
use reqwest::Method;
use serde_json::json;
use serde_json::Value;

use super::Mem0Config;
use super::Mem0MemoryPlugin;
use crate::memory_manager::MemoryProviderPlugin;
use crate::memory_plugins::config_io;
use crate::memory_plugins::retaindb::RetainDbMemoryPlugin;
use crate::memory_plugins::supermemory::SupermemoryMemoryPlugin;

pub(super) struct ScopedEnv {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl ScopedEnv {
    pub(super) fn set(pairs: &[(&'static str, Option<&str>)]) -> Self {
        let mut saved = Vec::with_capacity(pairs.len());
        for (key, value) in pairs {
            saved.push((*key, std::env::var_os(key)));
            match value {
                Some(v) => std::env::set_var(key, OsStr::new(v)),
                None => std::env::remove_var(key),
            }
        }
        Self { saved }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn read_one_http_request(reader: &mut BufReader<TcpStream>) -> Option<String> {
    let mut head = String::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        head.push_str(&line);
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some(val) = trimmed.to_ascii_lowercase().strip_prefix("content-length:") {
            content_len = val.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body).ok()?;
    }
    head.push_str(&String::from_utf8_lossy(&body));
    Some(head)
}

pub(super) fn start_trap_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind trap listener");
    let addr = listener.local_addr().expect("trap addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    (format!("http://{addr}"), hits)
}

pub(super) fn start_http_server<F>(handler: F) -> (String, u16, Arc<Mutex<Vec<String>>>)
where
    F: Fn(&str) -> Vec<u8> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut reader = BufReader::new(stream);
            let Some(req) = read_one_http_request(&mut reader) else {
                continue;
            };
            let resp = handler(&req);
            seen_bg.lock().expect("seen lock").push(req);
            let _ = reader.get_mut().write_all(&resp);
            let _ = reader.get_mut().flush();
        }
    });
    (format!("http://{addr}"), addr.port(), seen)
}

fn start_keepalive_server(expected_requests: usize) -> (String, mpsc::Receiver<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind keepalive server");
    let addr = listener.local_addr().expect("keepalive addr");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept pooled socket");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut reader = BufReader::new(stream);
        let mut handled = 0usize;
        for idx in 0..expected_requests {
            if read_one_http_request(&mut reader).is_none() {
                break;
            }
            handled += 1;
            let conn = if idx + 1 == expected_requests {
                "close"
            } else {
                "keep-alive"
            };
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {conn}\r\n\r\n{body}",
                body.len()
            );
            let _ = reader.get_mut().write_all(resp.as_bytes());
            let _ = reader.get_mut().flush();
        }
        let _ = tx.send(handled);
    });
    (format!("http://{addr}"), rx)
}

pub(super) fn json_response(status: u16, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

pub(super) fn mem0_cfg(base_url: String, api_key: &str) -> Mem0Config {
    Mem0Config {
        mode: "oss".to_string(),
        api_key: api_key.to_string(),
        user_id: "u1".to_string(),
        agent_id: "a1".to_string(),
        base_url,
        api_timeout_secs: 5.0,
        rerank: false,
    }
}

pub(super) fn init_retaindb_plugin(
    base_url: &str,
    api_key: &str,
) -> (RetainDbMemoryPlugin, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = ScopedEnv::set(&[
        ("RETAINDB_API_KEY", Some(api_key)),
        ("RETAINDB_BASE_URL", Some(base_url)),
        ("RETAINDB_PROJECT", Some("proj-test")),
    ]);
    let plugin = RetainDbMemoryPlugin::new();
    plugin.initialize("sess-1", dir.path().to_str().expect("utf8 path"));
    (plugin, dir)
}

pub(super) fn init_supermemory_plugin(
    base_url: &str,
    api_key: &str,
) -> (SupermemoryMemoryPlugin, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let _env = ScopedEnv::set(&[
        ("SUPERMEMORY_API_KEY", Some(api_key)),
        ("SUPERMEMORY_BASE_URL", Some(base_url)),
        ("SUPERMEMORY_CONTAINER_TAG", Some("hermes")),
    ]);
    let plugin = SupermemoryMemoryPlugin::new();
    plugin.initialize("sess-1", dir.path().to_str().expect("utf8 path"));
    (plugin, dir)
}

fn start_redirect_fixture() -> (String, Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>) {
    let (trap_url, trap_hits) = start_trap_server();
    let loc = format!("{trap_url}/steal");
    let (redirect_url, _, seen) = start_http_server(move |_| {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes()
    });
    (redirect_url, trap_hits, seen)
}

fn assert_redirect_error_and_headers(
    err: &str,
    secret: &str,
    seen: &Arc<Mutex<Vec<String>>>,
    trap_hits: &Arc<AtomicUsize>,
) {
    assert!(err.contains("302") && err.contains("redirect"), "{err}");
    assert!(!err.contains(secret), "secret leaked: {err}");
    let recorded = seen.lock().expect("seen lock");
    assert!(
        !recorded.is_empty(),
        "initial request must reach redirector"
    );
    let lower = recorded[0].to_ascii_lowercase();
    assert!(lower.contains(&format!("authorization: bearer {secret}")));
    assert!(lower.contains(&format!("x-api-key: {secret}")));
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0, "0 redirect follow-ups");
}

#[test]
fn mem0_and_supermemory_redirects_fail_closed_with_zero_followups() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let secret = "cred-redirect-guard-99";
    let (redirect_url, trap_hits, seen) = start_redirect_fixture();
    let mem0_err = Mem0MemoryPlugin::send_json(
        &mem0_cfg(format!("{redirect_url}/private-base-segment"), secret),
        Method::GET,
        "/memories",
        None,
        None,
    )
    .expect_err("mem0 must reject 302 redirect");
    assert!(!mem0_err.contains("private-base-segment"));
    assert_redirect_error_and_headers(&mem0_err, secret, &seen, &trap_hits);

    let (redirect_url2, trap_hits2, seen2) = start_redirect_fixture();
    let (sm, _sm_dir) = init_supermemory_plugin(&redirect_url2, secret);
    let sm_out: Value =
        serde_json::from_str(&sm.handle_tool_call("supermemory-save", &json!({"content": "fact"})))
            .expect("json");
    let sm_err = sm_out["error"].as_str().expect("error string");
    assert_redirect_error_and_headers(sm_err, secret, &seen2, &trap_hits2);
}

#[test]
fn retaindb_redirect_fails_closed_with_zero_followups() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let secret = "cred-retain-redirect-88";
    let (redirect_url, trap_hits, seen) = start_redirect_fixture();
    let (rdb, _rdb_dir) = init_retaindb_plugin(&redirect_url, secret);
    let rdb_out: Value =
        serde_json::from_str(&rdb.handle_tool_call("retaindb_profile", &json!({}))).expect("json");
    let rdb_err = rdb_out["error"].as_str().expect("error string");
    assert_redirect_error_and_headers(rdb_err, secret, &seen, &trap_hits);
}

#[test]
fn remote_http_fails_closed_across_all_three_plugins() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let remote = "http://remote-memory.example";

    let mem0_err = Mem0MemoryPlugin::send_json(
        &mem0_cfg(remote.to_string(), "tok-1"),
        Method::GET,
        "/memories",
        None,
        None,
    )
    .expect_err("mem0 must reject remote http");
    assert!(mem0_err.contains("plain http://"), "{mem0_err}");

    let (sm, _sm_dir) = init_supermemory_plugin(remote, "tok-1");
    let sm_out: Value =
        serde_json::from_str(&sm.handle_tool_call("supermemory-search", &json!({"query": "rust"})))
            .expect("json");
    assert!(sm_out["error"]
        .as_str()
        .expect("err")
        .contains("plain http://"));

    let (rdb, _rdb_dir) = init_retaindb_plugin(remote, "tok-1");
    let rdb_out: Value =
        serde_json::from_str(&rdb.handle_tool_call("retaindb_profile", &json!({}))).expect("json");
    assert_eq!(rdb_out["error"], "RetainDB not initialized");
}

const PROXY_CHILD_ENV: &str = "HERMES_MEMORY_PLUGIN_PROXY_CHILD";

fn run_loopback_proxy_child_assertions() {
    let (_base, port, _) = start_http_server(|req| {
        if req.starts_with("POST /v3/profile") {
            json_response(500, "try get")
        } else {
            json_response(200, r#"{"memories":[],"results":[],"static":["fact"]}"#)
        }
    });
    let localhost_base = format!("http://localhost:{port}");

    let mem0_ok = Mem0MemoryPlugin::send_json(
        &mem0_cfg(localhost_base.clone(), "tok-proxy"),
        Method::GET,
        "/memories",
        None,
        None,
    )
    .expect("mem0 localhost should bypass proxy");
    assert!(mem0_ok.is_object());

    let (sm, _sm_dir) = init_supermemory_plugin(&localhost_base, "tok-proxy");
    let sm_out: Value =
        serde_json::from_str(&sm.handle_tool_call("supermemory-profile", &json!({"query": "a b"})))
            .expect("json");
    assert_eq!(sm_out["static_count"], 1, "{sm_out}");

    let (rdb, _rdb_dir) = init_retaindb_plugin(&localhost_base, "tok-proxy");
    let rdb_out: Value =
        serde_json::from_str(&rdb.handle_tool_call("retaindb_profile", &json!({}))).expect("json");
    assert!(rdb_out.get("memories").is_some(), "{rdb_out}");
}

#[test]
fn loopback_bypasses_http_proxy_and_pins_localhost_for_all_plugins() {
    if std::env::var_os(PROXY_CHILD_ENV).is_some() {
        run_loopback_proxy_child_assertions();
        return;
    }
    let (proxy_trap, proxy_hits) = start_trap_server();
    let full = format!(
        "{}::loopback_bypasses_http_proxy_and_pins_localhost_for_all_plugins",
        module_path!()
    );
    let test_name = full.split_once("::").map_or(full.as_str(), |(_, r)| r);
    let exe = std::env::current_exe().expect("test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--exact", test_name, "--test-threads=1", "--nocapture"])
        .envs([
            (PROXY_CHILD_ENV, "1"),
            ("HTTP_PROXY", proxy_trap.as_str()),
            ("HTTPS_PROXY", proxy_trap.as_str()),
            ("ALL_PROXY", proxy_trap.as_str()),
            ("http_proxy", proxy_trap.as_str()),
            ("https_proxy", proxy_trap.as_str()),
            ("all_proxy", proxy_trap.as_str()),
            ("NO_PROXY", ""),
            ("no_proxy", ""),
        ])
        .envs(crate::memory_plugins::child_coverage_environment());
    let out = config_io::run_command_bounded(&mut cmd, Duration::from_secs(20))
        .expect("run isolated proxy test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "proxy child failed:\n{stdout}\n{stderr}"
    );
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 0, "must bypass proxy");
}

#[test]
fn pooled_clients_reuse_keepalive_tcp_connection() {
    let _lock = config_io::TEST_ENV_LOCK.lock_or_recover();
    let (mem0_base, mem0_rx) = start_keepalive_server(2);
    let cfg = mem0_cfg(mem0_base, "tok-pool");
    let query = [("k", "v".to_string())];
    Mem0MemoryPlugin::send_json(&cfg, Method::GET, "/one", None, Some(&query)).expect("first mem0");
    Mem0MemoryPlugin::send_json(&cfg, Method::GET, "/two", None, None).expect("second mem0");
    assert_eq!(
        mem0_rx.recv_timeout(Duration::from_secs(3)).expect("cnt"),
        2
    );

    let (sm_base, sm_rx) = start_keepalive_server(2);
    let (sm, _sm_dir) = init_supermemory_plugin(&sm_base, "tok-pool");
    assert!(sm
        .handle_tool_call("supermemory-save", &json!({"content": "a"}))
        .contains("true"));
    assert!(sm
        .handle_tool_call("supermemory-save", &json!({"content": "b"}))
        .contains("true"));
    assert_eq!(sm_rx.recv_timeout(Duration::from_secs(3)).expect("cnt"), 2);

    let (rdb_base, rdb_rx) = start_keepalive_server(2);
    let (rdb, _rdb_dir) = init_retaindb_plugin(&rdb_base, "tok-pool");
    assert!(rdb
        .handle_tool_call("retaindb_profile", &json!({}))
        .contains("true"));
    assert!(rdb
        .handle_tool_call("retaindb_profile", &json!({}))
        .contains("true"));
    assert_eq!(rdb_rx.recv_timeout(Duration::from_secs(3)).expect("cnt"), 2);
}
