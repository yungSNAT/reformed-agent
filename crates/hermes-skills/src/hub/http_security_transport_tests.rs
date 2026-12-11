use std::time::Duration;

use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::http::{
    https_client_builder, loopback_client_builder, read_bounded_body, remaining_budget,
    send_under_deadline, HubHttpClients, HUB_DOWNLOAD_MAX_BYTES, HUB_SEARCH_MAX_BYTES,
    HUB_UPLOAD_MAX_BYTES,
};
use super::http_security_tests::{read_request_and_auth, sample_skill, HUB_TEST_KEY};
use super::*;

fn padded_json(prefix: &str, exact_len: usize) -> Vec<u8> {
    let mut out = prefix.as_bytes().to_vec();
    out.resize(exact_len, b' ');
    out
}

fn encode_chunked(payload: &[u8]) -> Vec<u8> {
    let mut wire =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
    for chunk in payload.chunks(64 * 1024) {
        wire.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        wire.extend_from_slice(chunk);
        wire.extend_from_slice(b"\r\n");
    }
    wire.extend_from_slice(b"0\r\n\r\n");
    wire
}

fn ok_reply(body: Vec<u8>) -> Vec<u8> {
    let hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [hdr.into_bytes(), body].concat()
}

fn over_header(len: usize) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n").into_bytes()
}

fn spawn_cap_server(listener: TcpListener) -> tokio::task::JoinHandle<()> {
    let replies = [
        ok_reply(padded_json(r#"{"skills":[]}"#, HUB_SEARCH_MAX_BYTES)),
        over_header(HUB_SEARCH_MAX_BYTES + 1),
        encode_chunked(&vec![b' '; HUB_SEARCH_MAX_BYTES + 1]),
        ok_reply(padded_json(
            r#"{"skill":{"name":"s","content":"c"}}"#,
            HUB_DOWNLOAD_MAX_BYTES,
        )),
        over_header(HUB_DOWNLOAD_MAX_BYTES + 1),
        encode_chunked(&vec![b' '; HUB_DOWNLOAD_MAX_BYTES + 1]),
        ok_reply(padded_json(r#"{"id":"up-1"}"#, HUB_UPLOAD_MAX_BYTES)),
        over_header(HUB_UPLOAD_MAX_BYTES + 1),
        encode_chunked(&vec![b' '; HUB_UPLOAD_MAX_BYTES + 1]),
    ];
    tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(15), async {
            for reply in replies {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let _ = read_request_and_auth(&mut reader).await;
                let _ = reader.get_mut().write_all(&reply).await;
            }
        })
        .await
        .unwrap();
    })
}

#[tokio::test]
async fn search_download_and_upload_enforce_exact_caps_and_reject_cap_plus_one() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = spawn_cap_server(listener);
    let client = SkillsHubClient::with_base_url(format!("http://{addr}/api/v1"), HUB_TEST_KEY);

    assert!(client.search_skills("q", None).await.unwrap().is_empty());
    for _ in 0..2 {
        let e = client
            .search_skills("q", None)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("Search request failed: response exceeds size limit"));
    }

    // Exact 8 MiB download parses cleanly and reaches the signature check before SkillGuard.
    let dl_ok = client.download_skill("s1").await.unwrap_err().to_string();
    assert!(dl_ok.contains("has no source_signature"));
    for _ in 0..2 {
        let e = client.download_skill("s1").await.unwrap_err().to_string();
        assert!(e.contains("Download request failed: response exceeds size limit"));
    }

    assert_eq!(client.upload_skill(&sample_skill()).await.unwrap(), "up-1");
    for _ in 0..2 {
        let e = client
            .upload_skill(&sample_skill())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("Upload request failed: response exceeds size limit"));
    }
    server.await.unwrap();
}

#[tokio::test]
async fn truncated_bodies_and_bad_json_fail_closed_without_body_echo() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let payloads = [
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"skills\":[]}",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\n{\"id\"\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 21\r\nConnection: close\r\n\r\nsecret-parse-body-err",
        ];
        tokio::time::timeout(Duration::from_secs(5), async {
            for payload in payloads {
                let (socket, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(socket);
                let _ = read_request_and_auth(&mut reader).await;
                reader
                    .get_mut()
                    .write_all(payload.as_bytes())
                    .await
                    .unwrap();
                reader.get_mut().shutdown().await.unwrap();
            }
        })
        .await
        .unwrap();
    });

    let client = SkillsHubClient::with_base_url(format!("http://{addr}/api/v1"), HUB_TEST_KEY);
    let e1 = client
        .search_skills("q", None)
        .await
        .unwrap_err()
        .to_string();
    let e2 = client
        .upload_skill(&sample_skill())
        .await
        .unwrap_err()
        .to_string();
    let e3 = client
        .upload_skill(&sample_skill())
        .await
        .unwrap_err()
        .to_string();
    assert!(e1.contains("Search request failed: response body truncated"));
    assert!(e2.contains("Upload request failed: response body truncated"));
    assert!(e3.contains("Failed to parse upload response: invalid JSON"));
    assert!(!e3.contains("secret-parse-body-err"));
    server.await.unwrap();
}

fn spawn_transport_server(
    listener: TcpListener,
    done_rx: oneshot::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let _ = read_request_and_auth(&mut reader).await;
            reader
                .get_mut()
                .write_all(b"NOTHTTP\r\n\r\n")
                .await
                .unwrap();
            let (socket2, _) = listener.accept().await.unwrap();
            let mut reader2 = BufReader::new(socket2);
            let _ = read_request_and_auth(&mut reader2).await;
            let _ = done_rx.await;
            let (socket3, _) = listener.accept().await.unwrap();
            let mut reader3 = BufReader::new(socket3);
            let _ = read_request_and_auth(&mut reader3).await;
            reader3
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
}

async fn assert_expired_deadlines_fail(addr: std::net::SocketAddr) {
    let expired = Instant::now();
    assert!(remaining_budget(expired, "Search request failed").is_err());
    let raw = loopback_client_builder(Duration::from_secs(1))
        .build()
        .unwrap();
    let req = raw.get(format!("http://{addr}/ok"));
    assert!(send_under_deadline(req, expired, "Search request failed")
        .await
        .is_err());
    let resp = raw.get(format!("http://{addr}/ok")).send().await.unwrap();
    assert!(
        read_bounded_body(resp, 64, Instant::now(), "Search request failed")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn transport_errors_and_client_timeouts_classify_cleanly() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let server = spawn_transport_server(listener, done_rx);

    let client = SkillsHubClient::with_base_url(format!("http://{addr}/api/v1"), HUB_TEST_KEY);
    let err = client
        .search_skills("q", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Search request failed: transport error"));

    let short = HubHttpClients::from_builders(
        https_client_builder(Duration::from_secs(1)),
        loopback_client_builder(Duration::from_secs(1)).timeout(Duration::from_millis(40)),
    );
    let timed_client = SkillsHubClient::with_test_overrides(
        format!("http://{addr}/api/v1"),
        "",
        short,
        Some(Duration::from_secs(5)),
    );
    let timed = timed_client
        .search_skills("q", None)
        .await
        .unwrap_err()
        .to_string();
    assert!(timed.contains("Search request failed: request timed out"));
    let _ = done_tx.send(());

    assert_expired_deadlines_fail(addr).await;
    server.await.unwrap();
}

#[tokio::test]
async fn timeout_overflow_fails_closed_without_panicking() {
    let clients = HubHttpClients::new(Duration::from_secs(1));
    let client = SkillsHubClient::with_test_overrides(
        "https://agentskills.io/api/v1",
        HUB_TEST_KEY,
        clients,
        Some(Duration::MAX),
    );
    assert!(client
        .search_skills("q", None)
        .await
        .unwrap_err()
        .to_string()
        .contains("Search request failed: invalid timeout configuration"));
    assert!(client
        .download_skill("s1")
        .await
        .unwrap_err()
        .to_string()
        .contains("Download request failed: invalid timeout configuration"));
    assert!(client
        .upload_skill(&sample_skill())
        .await
        .unwrap_err()
        .to_string()
        .contains("Upload request failed: invalid timeout configuration"));
}
