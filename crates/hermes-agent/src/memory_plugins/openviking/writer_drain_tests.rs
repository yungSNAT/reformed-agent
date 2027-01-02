// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;

fn test_viking_state(endpoint: String, session_id: &str) -> VikingState {
    VikingState {
        client: Client::builder()
            .timeout(Duration::from_secs(2))
            .no_proxy()
            .build()
            .expect("client"),
        endpoint,
        api_key: String::new(),
        account: "acct".to_string(),
        user: "usr".to_string(),
        agent: "hermes".to_string(),
        session_id: session_id.to_string(),
        turn_count: 1,
    }
}

#[test]
fn condvar_drain_wakes_promptly_across_sequential_turns() {
    let plugin = OpenVikingMemoryPlugin::new();
    let started = Instant::now();
    for _ in 0..20 {
        plugin.spawn_session_writer("fast-sid".to_string(), || {
            let spin = Instant::now();
            while spin.elapsed() < Duration::from_micros(150) {
                std::hint::spin_loop();
            }
        });
        assert!(drain_writers_with_notify(
            &plugin.inflight_writers,
            Some(&plugin.writer_notify),
            "fast-sid",
            Duration::from_secs(2),
        ));
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(180),
        "20 short turns took {elapsed:?}; expected condvar wakeup without 10 ms polling"
    );
    let notify_state = plugin.writer_notify.state.lock_or_recover();
    assert!(notify_state.tracked.is_empty());
    assert!(notify_state.finished.is_empty());
}

#[test]
fn condvar_drain_wakes_on_writer_panic_and_cleans_tracking_sets() {
    let plugin = OpenVikingMemoryPlugin::new();
    plugin.spawn_session_writer("panic-sid".to_string(), || {
        std::thread::sleep(Duration::from_millis(2));
        panic!("intentional writer panic");
    });

    assert!(drain_writers_with_notify(
        &plugin.inflight_writers,
        Some(&plugin.writer_notify),
        "panic-sid",
        Duration::from_secs(2),
    ));
    assert!(plugin.inflight_writers.lock_or_recover().is_empty());
    let notify_state = plugin.writer_notify.state.lock_or_recover();
    assert!(notify_state.tracked.is_empty());
    assert!(notify_state.finished.is_empty());
}

#[test]
fn condvar_drain_respects_deadline_then_drains_once_writer_unblocks() {
    let plugin = OpenVikingMemoryPlugin::new();
    let (tx, rx) = mpsc::channel::<()>();
    plugin.spawn_session_writer("slow-sid".to_string(), move || {
        let _ = rx.recv();
    });

    assert!(!drain_writers_with_notify(
        &plugin.inflight_writers,
        Some(&plugin.writer_notify),
        "slow-sid",
        Duration::from_millis(15),
    ));
    assert_eq!(
        plugin
            .inflight_writers
            .lock_or_recover()
            .get("slow-sid")
            .map(Vec::len),
        Some(1)
    );

    tx.send(()).expect("release writer");
    assert!(drain_writers_with_notify(
        &plugin.inflight_writers,
        Some(&plugin.writer_notify),
        "slow-sid",
        Duration::from_secs(2),
    ));
    assert!(plugin.inflight_writers.lock_or_recover().is_empty());
    let notify_state = plugin.writer_notify.state.lock_or_recover();
    assert!(notify_state.tracked.is_empty());
    assert!(notify_state.finished.is_empty());
}

#[test]
fn wait_for_writer_progress_returns_immediately_when_seq_advanced() {
    let notify = WriterNotify::default();
    notify.state.lock_or_recover().seq = 4;
    let started = Instant::now();
    wait_for_writer_progress(Some(&notify), 3, true, Duration::from_secs(5));
    assert!(
        started.elapsed() < Duration::from_millis(50),
        "advanced seq must return immediately without blocking"
    );
}

#[test]
fn drain_handles_untracked_raw_handles_and_none_notify_fallback() {
    let plugin = OpenVikingMemoryPlugin::new();
    let (tx, rx) = mpsc::channel::<()>();
    let raw = std::thread::spawn(move || {
        let _ = rx.recv();
    });
    plugin
        .inflight_writers
        .lock_or_recover()
        .insert("raw-sid".to_string(), vec![raw]);
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        let _ = tx.send(());
    });
    assert!(drain_writers_with_notify(
        &plugin.inflight_writers,
        Some(&plugin.writer_notify),
        "raw-sid",
        Duration::from_secs(2),
    ));
    releaser.join().expect("join releaser");

    let plugin_none = OpenVikingMemoryPlugin::new();
    plugin_none.spawn_session_writer("none-sid".to_string(), || {
        std::thread::sleep(Duration::from_millis(5));
    });
    assert!(drain_writers_for_session(
        &plugin_none.inflight_writers,
        "none-sid",
        Duration::from_secs(2),
    ));
    assert!(drain_writers_for_session(
        &plugin_none.inflight_writers,
        "   ",
        Duration::from_millis(1),
    ));
}

#[test]
fn deferred_commit_drains_via_condvar_on_session_switch() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (req_tx, req_rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).expect("read");
        req_tx
            .send(String::from_utf8_lossy(&buf[..n]).to_string())
            .expect("send request");
        let response = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
        stream.write_all(response.as_bytes()).expect("write");
    });

    let plugin = OpenVikingMemoryPlugin::new();
    *plugin.state.lock_or_recover() =
        Some(test_viking_state(format!("http://{addr}"), "old-switch"));
    plugin.spawn_session_writer("old-switch".to_string(), || {
        std::thread::sleep(Duration::from_millis(2));
    });
    plugin.on_session_switch("new-switch", "old-switch", false);

    let request = req_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("deferred commit request");
    assert!(request.starts_with("POST /api/v1/sessions/old-switch/commit "));
    server.join().expect("join server");
}

#[test]
fn deferred_commit_timeout_helper_skips_blocked_writer() {
    let state = test_viking_state("http://127.0.0.1:9".to_string(), "blocked-switch");
    let (block_tx, block_rx) = mpsc::channel::<()>();
    let blocked: InflightWriters = Arc::new(Mutex::new(HashMap::from([(
        "blocked-switch".to_string(),
        vec![std::thread::spawn(move || {
            let _ = block_rx.recv();
        })],
    )])));
    run_deferred_commit_with_timeout(&state, &blocked, Duration::ZERO, "unit-test");
    block_tx.send(()).expect("release blocked writer");
    assert!(drain_writers_for_session(
        &blocked,
        "blocked-switch",
        Duration::from_secs(2),
    ));
}

#[test]
fn writer_notify_recovers_from_poisoned_mutex() {
    let plugin = OpenVikingMemoryPlugin::new();
    let poison_ref = Arc::clone(&plugin.writer_notify);
    let _ = std::thread::spawn(move || {
        let _guard = poison_ref.state.lock().expect("lock before panic");
        panic!("intentional notify poison");
    })
    .join();
    assert!(plugin.writer_notify.state.is_poisoned());

    plugin.spawn_session_writer("poison-ok".to_string(), || {
        std::thread::sleep(Duration::from_millis(2));
    });
    assert!(drain_writers_with_notify(
        &plugin.inflight_writers,
        Some(&plugin.writer_notify),
        "poison-ok",
        Duration::from_secs(2),
    ));
}
