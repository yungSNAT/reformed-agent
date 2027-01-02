// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::cell::Cell;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;

fn empty_proxy_env() -> ProxyEnvSnapshot {
    std::array::from_fn(|_| None)
}

fn honcho_cfg(base_url: String, timeout_secs: f64) -> HonchoConfig {
    HonchoConfig {
        api_key: String::new(),
        base_url,
        enabled: true,
        recall_mode: "hybrid".to_string(),
        context_tokens: Some(800),
        workspace_id: "hermes".to_string(),
        peer_name: None,
        ai_peer: "hermes".to_string(),
        pin_user_peer: false,
        user_peer_aliases: HashMap::new(),
        runtime_peer_prefix: String::new(),
        timeout_secs,
        endpoints: HashMap::new(),
        host_had_explicit_api_key: false,
        host: HOST.to_string(),
        config_path: HonchoConfig::default_config_path(),
        oauth: None,
    }
}

fn request_bytes_needed(raw: &[u8]) -> Option<usize> {
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let headers = String::from_utf8_lossy(&raw[..header_end]);
    let body_len = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    Some(header_end + body_len)
}

fn serve_keepalive_connection(mut stream: TcpStream, stop: Arc<AtomicBool>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: keep-alive\r\n\r\n{\"ok\":true}";
    let mut pending = Vec::new();
    let mut chunk = [0u8; 4096];
    while !stop.load(Ordering::Relaxed) {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                pending.extend_from_slice(&chunk[..n]);
                while let Some(needed) = request_bytes_needed(&pending) {
                    if pending.len() < needed {
                        break;
                    }
                    pending.drain(..needed);
                    if stream.write_all(resp).is_err() {
                        return;
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
}

pub(in crate::memory_plugins) fn spawn_keepalive_json_server(
) -> (String, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    let accepts = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let accepts_bg = Arc::clone(&accepts);
    let stop_bg = Arc::clone(&stop);
    std::thread::spawn(move || {
        let mut workers = Vec::new();
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    accepts_bg.fetch_add(1, Ordering::Relaxed);
                    let stop_conn = Arc::clone(&stop_bg);
                    workers.push(std::thread::spawn(move || {
                        serve_keepalive_connection(stream, stop_conn);
                    }));
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
    });
    (format!("http://{addr}"), accepts, stop)
}

pub(in crate::memory_plugins) fn spawn_slow_server(
    delay: Duration,
) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind slow");
    let addr = listener.local_addr().expect("slow addr");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept slow");
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        std::thread::sleep(delay);
    });
    (addr, handle)
}

#[test]
fn shared_client_slot_reuses_invalidates_on_proxy_change_and_propagates_errors() {
    let slot: Mutex<Option<(ProxyEnvSnapshot, usize)>> = Mutex::new(None);
    let builds = Cell::new(0usize);

    let err = shared_client_in(
        &slot,
        empty_proxy_env(),
        "Honcho HTTP client build failed",
        || {
            builds.set(builds.get() + 1);
            Err::<usize, _>("synthetic failure")
        },
    )
    .expect_err("build error must propagate");
    assert_eq!(err, "Honcho HTTP client build failed: synthetic failure");
    assert_eq!(builds.get(), 1);

    for _ in 0..10 {
        let client = shared_client_in(
            &slot,
            empty_proxy_env(),
            "Honcho HTTP client build failed",
            || {
                builds.set(builds.get() + 1);
                Ok::<usize, &str>(builds.get())
            },
        )
        .expect("client");
        assert_eq!(client, 2, "identical proxy env must reuse cached client");
    }
    assert_eq!(builds.get(), 2);

    let mut changed = empty_proxy_env();
    changed[0] = Some(OsString::from("http://127.0.0.1:8080"));
    let rebuilt = shared_client_in(&slot, changed, "Honcho HTTP client build failed", || {
        builds.set(builds.get() + 1);
        Ok::<usize, &str>(builds.get())
    })
    .expect("rebuilt");
    assert_eq!(rebuilt, 3, "proxy env change must rebuild client");
}

#[test]
fn shared_client_slot_recovers_from_poisoned_mutex() {
    let slot = Arc::new(Mutex::new(None::<(ProxyEnvSnapshot, u32)>));
    let poison_ref = Arc::clone(&slot);
    let _ = std::thread::spawn(move || {
        let _guard = poison_ref.lock().expect("lock before panic");
        panic!("intentional client slot poison");
    })
    .join();
    assert!(slot.is_poisoned());

    let value = shared_client_in(&slot, empty_proxy_env(), "prefix", || Ok::<u32, &str>(7))
        .expect("poisoned slot recovers");
    assert_eq!(value, 7);
}

#[test]
fn send_json_reuses_keepalive_pool_and_honors_per_request_timeouts() {
    let (base_url, accepts, stop) = spawn_keepalive_json_server();
    let cfg = honcho_cfg(base_url, 5.0);
    for _ in 0..20 {
        let value =
            HonchoMemoryPlugin::send_json(&cfg, Method::GET, "/ping", None, None).expect("send");
        assert_eq!(value["ok"], true);
    }
    assert!(
        accepts.load(Ordering::Relaxed) < 20,
        "shared client should reuse keep-alive connections across 20 calls"
    );

    let (slow_addr, slow_server) = spawn_slow_server(Duration::from_millis(400));
    let short_cfg = honcho_cfg(format!("http://{slow_addr}"), 0.12);
    let err = HonchoMemoryPlugin::send_json(&short_cfg, Method::GET, "/slow", None, None)
        .expect_err("short per-request timeout must trigger");
    assert!(err.contains("Honcho request GET"), "{err}");
    slow_server.join().expect("join slow");

    let after = HonchoMemoryPlugin::send_json(&cfg, Method::GET, "/after", None, None)
        .expect("longer timeout request succeeds on same shared client");
    assert_eq!(after["ok"], true);
    stop.store(true, Ordering::Relaxed);
}

#[tokio::test]
async fn flush_session_reuses_shared_async_client_across_calls() {
    let (base_url, accepts, stop) = spawn_keepalive_json_server();
    for _ in 0..6 {
        HonchoMemoryPlugin::flush_session(
            honcho_cfg(base_url.clone(), 5.0),
            "/v1/sessions/s1/flush".to_string(),
            json!({"workspace_id": "hermes", "session_id": "s1"}),
        )
        .await
        .expect("flush ok");
    }
    assert!(
        accepts.load(Ordering::Relaxed) < 6,
        "shared async client should reuse keep-alive connections"
    );
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn send_oauth_refresh_request_reports_transport_errors() {
    let credential = HonchoOAuthCredential {
        access_token: "hch-at-fixture".to_string(),
        refresh_token: "hch-rt-fixture".to_string(),
        expires_at: 0.0,
        client_id: "hermes-agent".to_string(),
        token_endpoint: "file:///invalid-oauth-endpoint".to_string(),
        scope: "write".to_string(),
        token_type: "Bearer".to_string(),
    };
    let err = send_oauth_refresh_request(&credential).expect_err("invalid scheme fails");
    assert!(err.contains("Honcho OAuth refresh request failed"), "{err}");
}
