// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Additional cache, concurrency, poison-recovery, and Unicode parity tests
//! for [`super::ModelsDevClient`].

use std::sync::{Arc, Barrier};
use std::thread;

use serde_json::{json, Value};

use super::*;

fn sample_catalog(version: u64) -> Value {
    json!({
        "anthropic": {
            "name": "Anthropic",
            "env": ["ANTHROPIC_ENV_NAME"],
            "api": "https://api.anthropic.example/v1",
            "models": {
                "claude-sonnet-4-5": {
                    "name": "Claude Sonnet 4.5",
                    "family": "claude",
                    "tool_call": true,
                    "attachment": true,
                    "limit": {"context": version, "output": 8192}
                },
                "mödél-α": {
                    "name": "Unicode Alpha",
                    "tool_call": true,
                    "limit": {"context": 65536}
                }
            }
        }
    })
}

fn new_test_client() -> (tempfile::TempDir, ModelsDevClient) {
    let dir = tempfile::tempdir().expect("tempdir");
    let client = ModelsDevClient::new("http://127.0.0.1:0/api.json", dir.path().join("cache.json"));
    (dir, client)
}

#[test]
fn snapshot_arc_shares_pointer_across_reads_and_replaces_on_reseed() {
    let (_dir, client) = new_test_client();
    assert_eq!(client.snapshot(), json!({}));
    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        None
    );
    assert!(client.list_agentic_models("anthropic").is_empty());

    client.seed_cache(Value::Null);
    assert_eq!(client.snapshot(), json!({}));

    client.seed_cache(sample_catalog(200_000));
    let first = client.snapshot_arc();
    let second = client.snapshot_arc();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        Some(200_000)
    );

    client.seed_cache(sample_catalog(1_000_000));
    let updated = client.snapshot_arc();
    assert!(!Arc::ptr_eq(&first, &updated));
    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        Some(1_000_000)
    );
    assert_eq!(
        first["anthropic"]["models"]["claude-sonnet-4-5"]["limit"]["context"],
        200_000
    );
}

#[test]
fn non_ascii_and_empty_query_lookups_match_case_insensitively() {
    let (_dir, client) = new_test_client();
    client.seed_cache(sample_catalog(200_000));

    assert_eq!(client.lookup_context("anthropic", "MÖDÉL-Α"), Some(65_536));
    let info = client
        .model_info("anthropic", "MÖDÉL-Α")
        .expect("unicode hit");
    assert_eq!(info.id, "mödél-α");

    let all_hits = client.search("", Some("anthropic"), 10);
    assert_eq!(all_hits.len(), 2);

    let unicode_sub = client.search("MÖDÉL", Some("anthropic"), 5);
    assert_eq!(unicode_sub.len(), 1);
    assert_eq!(unicode_sub[0].model_id, "mödél-α");

    let unicode_fuzzy = client.search("mödél-β", Some("anthropic"), 5);
    assert_eq!(unicode_fuzzy.len(), 1);
    assert_eq!(unicode_fuzzy[0].model_id, "mödél-α");

    // Partial substring fill plus fuzzy fill in a single search call (also skips seen entry).
    let mixed = client.search("claude-sonnet-4-5", None, 5);
    assert_eq!(mixed.len(), 1);
    assert_eq!(mixed[0].model_id, "claude-sonnet-4-5");

    let fuzzy = client.search("claude-sonet-4-5", None, 5);
    assert_eq!(fuzzy.len(), 1);
    assert_eq!(fuzzy[0].model_id, "claude-sonnet-4-5");
}

#[test]
fn malformed_non_object_root_returns_empty_results() {
    let (_dir, client) = new_test_client();
    client.seed_cache(json!(["unexpected"]));
    assert_eq!(client.snapshot(), json!(["unexpected"]));
    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        None
    );
    assert!(client
        .capabilities("anthropic", "claude-sonnet-4-5")
        .is_none());
    assert!(client
        .model_info("anthropic", "claude-sonnet-4-5")
        .is_none());
    assert!(client.provider_info("anthropic").is_none());
    assert!(client.list_provider_models("anthropic").is_empty());
    assert!(client.list_agentic_models("anthropic").is_empty());
    assert!(client.search("claude", None, 5).is_empty());
}

#[test]
fn concurrent_reads_and_reseed_preserve_consistent_snapshots() {
    let (_dir, client) = new_test_client();
    client.seed_cache(sample_catalog(200_000));
    let client = Arc::new(client);
    let barrier = Arc::new(Barrier::new(9));

    let mut handles = Vec::new();
    for _ in 0..8 {
        let c = Arc::clone(&client);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            for _ in 0..200 {
                let ctx = c.lookup_context("anthropic", "claude-sonnet-4-5");
                assert!(matches!(ctx, Some(200_000 | 1_000_000)));
                let caps = c
                    .capabilities("anthropic", "CLAUDE-SONNET-4-5")
                    .expect("caps");
                assert!(matches!(caps.context_window, 200_000 | 1_000_000));
            }
        }));
    }

    let writer = Arc::clone(&client);
    let wb = Arc::clone(&barrier);
    handles.push(thread::spawn(move || {
        wb.wait();
        for step in 0..40 {
            let ctx = if step % 2 == 0 { 1_000_000 } else { 200_000 };
            writer.seed_cache(sample_catalog(ctx));
        }
    }));

    for handle in handles {
        handle.join().expect("worker thread completed");
    }
}

#[test]
fn poisoned_state_lock_recovers_for_reads_and_writes() {
    let (_dir, client) = new_test_client();
    client.seed_cache(sample_catalog(200_000));
    let client = Arc::new(client);

    let poisoner = Arc::clone(&client);
    let _ = thread::spawn(move || {
        let _guard = poisoner.state.write().expect("lock unpoisoned");
        panic!("simulated poison");
    })
    .join();

    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        Some(200_000)
    );
    client.seed_cache(sample_catalog(500_000));
    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        Some(500_000)
    );
}

#[tokio::test]
async fn fetch_persists_valid_network_payload_to_disk_cache() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().expect("tempdir");
    let cache_path = dir.path().join("persisted.json");
    let payload_val = sample_catalog(256_000);
    let payload = payload_val.to_string();

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let mut client = ModelsDevClient::new(
        format!("http://{}/api.json", listener.local_addr().expect("addr")),
        cache_path.clone(),
    );
    client.http = reqwest::Client::builder().no_proxy().build().expect("http");

    let serve = async {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut req_buf = [0u8; 512];
        let _ = stream.read(&mut req_buf).await.expect("read request");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(resp.as_bytes()).await.expect("write");
    };

    let (fetched, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(client.fetch(true), serve)
    })
    .await
    .expect("timeout");

    assert_eq!(fetched, payload_val);
    assert_eq!(
        client.lookup_context("anthropic", "claude-sonnet-4-5"),
        Some(256_000)
    );
    assert_eq!(cache::load(&cache_path), Some(payload_val));
}

async fn spawn_toggle_models_server(
    succeed: Arc<std::sync::atomic::AtomicBool>,
    hits: Arc<std::sync::atomic::AtomicUsize>,
    payload: String,
) -> (String, tokio::task::JoinHandle<()>) {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut req_buf = [0u8; 512];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut req_buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&req_buf[..n]);
            }
            hits.fetch_add(1, Ordering::SeqCst);
            let resp = if succeed.load(Ordering::SeqCst) {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                )
            } else {
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            };
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });
    (format!("http://{addr}/api.json"), task)
}

#[tokio::test]
async fn negative_cache_cooldown_coalesces_offline_storms_and_force_refresh_bypasses() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let succeed = Arc::new(AtomicBool::new(false));
    let hits = Arc::new(AtomicUsize::new(0));
    let payload_val = sample_catalog(320_000);
    let (url, server) = spawn_toggle_models_server(
        Arc::clone(&succeed),
        Arc::clone(&hits),
        payload_val.to_string(),
    )
    .await;

    let mut client = ModelsDevClient::new(url, dir.path().join("missing.json"));
    client.http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http");

    // 17 sequential non-forced fetches during failure must only touch network once.
    for _ in 0..17 {
        assert_eq!(client.fetch(false).await, json!({}));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Server recovers; `force_refresh = true` strictly bypasses cooldown and heals cache.
    succeed.store(true, Ordering::SeqCst);
    assert_eq!(client.fetch(true).await, payload_val);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(client
        .state
        .read_or_recover()
        .failure_cooldown_until
        .is_none());

    // Subsequent non-forced fetch uses the freshly populated in-memory cache (0 new hits).
    assert_eq!(client.fetch(false).await, payload_val);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn negative_cache_cooldown_expires_and_preserves_stale_populated_snapshot() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let succeed = Arc::new(AtomicBool::new(false));
    let hits = Arc::new(AtomicUsize::new(0));
    let stale_val = sample_catalog(128_000);
    let fresh_val = sample_catalog(512_000);
    let (url, server) = spawn_toggle_models_server(
        Arc::clone(&succeed),
        Arc::clone(&hits),
        fresh_val.to_string(),
    )
    .await;

    let mut client = ModelsDevClient::new(url, dir.path().join("cache.json"));
    client.http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http");
    client.failure_cooldown = Duration::from_millis(40);
    client.seed_cache(stale_val.clone());
    // Force cache expiry so the next fetch attempts network refresh.
    client.state.write_or_recover().expires_at = Some(Instant::now() - Duration::from_secs(1));

    // First stale refresh fails -> keeps stale snapshot and arms cooldown.
    assert_eq!(client.fetch(false).await, stale_val);
    assert_eq!(client.fetch(false).await, stale_val);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // After cooldown expires, non-forced fetch retries network and picks up fresh data.
    succeed.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(client.fetch(false).await, fresh_val);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    server.abort();
}
