// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hermes_core::sync::MutexExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

fn content_length_from_head(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0)
}

async fn read_http_method(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = socket.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..pos]);
            let len = content_length_from_head(&head);
            if raw.len() >= pos + 4 + len {
                return head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().next())
                    .map(str::to_string);
            }
        }
    }
    None
}

async fn spawn_method_recording_server(
    status: &'static str,
    body: &'static str,
) -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let methods = Arc::new(Mutex::new(Vec::new()));
    let methods_bg = Arc::clone(&methods);
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            if let Some(method) = read_http_method(&mut socket).await {
                methods_bg.lock_or_recover().push(method);
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (format!("http://{addr}"), methods, task)
}

fn poison_instant_mutex(slot: &Arc<Mutex<Instant>>, value: Instant) {
    let poison_slot = Arc::clone(slot);
    let _ = std::thread::spawn(move || {
        let mut guard = poison_slot.lock().expect("unpoisoned");
        *guard = value;
        panic!("intentional mutex poison");
    })
    .join();
    assert!(slot.is_poisoned());
}

#[tokio::test]
async fn generic_active_responses_refresh_activity_and_skip_spurious_stale_probe() {
    let (base_url, methods, server) = spawn_method_recording_server("200 OK", "{}").await;
    let provider = GenericProvider::new(&base_url, "fixture-key", "fixture-model")
        .with_direct_endpoint()
        .expect("direct endpoint");
    let url = format!("{base_url}/chat/completions");
    let body = serde_json::json!({"model": "fixture-model", "messages": []});

    // Near the 300 s threshold: active POST must bump `client_refreshed_at` so
    // the connection does not appear stale after 5 min of active use.
    let near_threshold = Instant::now() - Duration::from_secs(290);
    *provider.client_refreshed_at.lock_or_recover() = near_threshold;
    let resp = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("active post");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let after_first = *provider.client_refreshed_at.lock_or_recover();
    assert!(after_first > near_threshold);
    assert!(after_first.elapsed() < Duration::from_secs(5));

    // A follow-up request fires zero GET probes.
    let _ = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("second post");
    assert_eq!(*methods.lock_or_recover(), vec!["POST", "POST"]);

    // Genuine >= 300 s idle still fires the stale GET probe before POST.
    *provider.client_refreshed_at.lock_or_recover() = Instant::now() - Duration::from_secs(301);
    let _ = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("post after idle");
    assert_eq!(
        *methods.lock_or_recover(),
        vec!["POST", "POST", "GET", "POST"]
    );
    server.abort();
}

#[tokio::test]
async fn generic_non_2xx_and_poisoned_activity_mutex_recover_cleanly() {
    let (base_url, methods, server) =
        spawn_method_recording_server("429 Too Many Requests", "{}").await;
    let provider = GenericProvider::new(&base_url, "fixture-key", "fixture-model")
        .with_direct_endpoint()
        .expect("direct endpoint");
    let url = format!("{base_url}/chat/completions");
    let body = serde_json::json!({"model": "fixture-model", "messages": []});

    let near_threshold = Instant::now() - Duration::from_secs(295);
    poison_instant_mutex(&provider.client_refreshed_at, near_threshold);

    let resp = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("429 response");
    assert_eq!(resp.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
    assert!(*provider.client_refreshed_at.lock_or_recover() > near_threshold);
    assert_eq!(*methods.lock_or_recover(), vec!["POST"]);
    server.abort();
}

#[tokio::test]
async fn anthropic_active_responses_refresh_activity_and_recover_poisoned_mutex() {
    let (base_url, methods, server) = spawn_method_recording_server("200 OK", "{}").await;
    let provider = AnthropicProvider::new("fixture-key").with_base_url(&base_url);
    *provider.client.lock_or_recover() = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("http");
    let url = provider.messages_url();
    let body = serde_json::json!({"model": "claude-sonnet-4-6", "messages": []});

    let near_threshold = Instant::now() - Duration::from_secs(290);
    *provider.client_refreshed_at.lock_or_recover() = near_threshold;
    let resp = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("active anthropic post");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let after_first = *provider.client_refreshed_at.lock_or_recover();
    assert!(after_first > near_threshold);
    assert!(after_first.elapsed() < Duration::from_secs(5));

    // Poisoned mutex still recovers cleanly and avoids spurious probe.
    poison_instant_mutex(
        &provider.client_refreshed_at,
        Instant::now() - Duration::from_secs(295),
    );
    let _ = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("post after poison");
    assert!(provider.client_refreshed_at.lock_or_recover().elapsed() < Duration::from_secs(5));
    assert_eq!(*methods.lock_or_recover(), vec!["POST", "POST"]);

    // Genuine >= 300 s idle still probes with GET before POST.
    *provider.client_refreshed_at.lock_or_recover() = Instant::now() - Duration::from_secs(301);
    let _ = provider
        .send_with_dead_connection_recovery(&url, "fixture-key", &body)
        .await
        .expect("post after idle");
    assert_eq!(
        *methods.lock_or_recover(),
        vec!["POST", "POST", "GET", "POST"]
    );
    server.abort();
}
