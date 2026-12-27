// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Rate and size limits on an open WebSocket, over a real connection to the full router.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::*;

const TEXT: u8 = 0x81;
const BINARY: u8 = 0x82;
const PING: u8 = 0x89;
const PONG: u8 = 0x8a;

async fn open_socket(home: &FsPath, rate_limit_per_minute: u32) -> BufReader<TcpStream> {
    let config = GatewayConfig {
        home_dir: Some(home.to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    };
    let state = HttpServerState::build(config).await.unwrap();
    let mut security = HttpSecurity::from_env();
    security.allow_unauthenticated = true;
    security.rate_limit_per_minute = rate_limit_per_minute;
    let app = router_with_security(state, security);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await });

    let mut client = BufReader::new(TcpStream::connect(addr).await.unwrap());
    let request = format!(
        "GET /v1/ws/limits HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: AAAAAAAAAAAAAAAAAAAAAA==\r\n\r\n"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    let mut line = String::new();
    client.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("HTTP/1.1 101 "), "{line}");
    while line != "\r\n" {
        line.clear();
        assert_ne!(client.read_line(&mut line).await.unwrap(), 0);
    }
    let greeting = (TEXT, b"connected session=limits".to_vec());
    assert_eq!(read_frame(&mut client).await, greeting);
    client
}

/// Send a short frame. The mask is zero, so the payload goes out as it is.
async fn send_frame(client: &mut BufReader<TcpStream>, kind: u8, payload: &[u8]) {
    let length = u8::try_from(payload.len()).unwrap();
    assert!(length < 126);
    let mut frame = vec![kind, 0x80 | length, 0, 0, 0, 0];
    frame.extend_from_slice(payload);
    client.write_all(&frame).await.unwrap();
}

async fn read_frame(client: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    let mut header = [0; 2];
    client.read_exact(&mut header).await.unwrap();
    assert!(header[1] < 126, "expected an unmasked short frame");
    let mut payload = vec![0; usize::from(header[1])];
    client.read_exact(&mut payload).await.unwrap();
    (header[0], payload)
}

#[tokio::test]
async fn frames_spend_the_same_rate_budget_as_requests() {
    let home = tempfile::tempdir().unwrap();
    let exchange = async {
        // The upgrade request and the first binary frame use up the budget.
        let mut client = open_socket(home.path(), 2).await;
        send_frame(&mut client, BINARY, b"one").await;
        send_frame(&mut client, PING, b"p").await;
        assert_eq!(read_frame(&mut client).await, (PONG, b"p".to_vec()));
        for kind in [TEXT, BINARY] {
            send_frame(&mut client, kind, b"over").await;
            let refusal = (TEXT, b"rate limit exceeded".to_vec());
            assert_eq!(read_frame(&mut client).await, refusal);
        }
    };
    tokio::time::timeout(Duration::from_secs(15), exchange)
        .await
        .expect("WebSocket exchange timed out");
}

#[tokio::test]
async fn pings_spend_the_rate_budget_and_are_slowed_once_it_is_gone() {
    let home = tempfile::tempdir().unwrap();
    let exchange = async {
        // The upgrade request and the first ping use up the budget.
        let mut client = open_socket(home.path(), 2).await;
        send_frame(&mut client, PING, b"in").await;
        assert_eq!(read_frame(&mut client).await, (PONG, b"in".to_vec()));
        for kind in [PING, PONG] {
            let sent = std::time::Instant::now();
            send_frame(&mut client, kind, b"over").await;
            if kind == PING {
                assert_eq!(read_frame(&mut client).await, (PONG, b"over".to_vec()));
            }
            send_frame(&mut client, BINARY, b"over").await;
            let refusal = (TEXT, b"rate limit exceeded".to_vec());
            assert_eq!(read_frame(&mut client).await, refusal);
            assert!(sent.elapsed() >= Duration::from_secs(1));
        }
    };
    tokio::time::timeout(Duration::from_secs(15), exchange)
        .await
        .expect("WebSocket exchange timed out");
}

#[tokio::test]
async fn a_frame_over_the_body_limit_closes_the_socket_before_its_payload_arrives() {
    let home = tempfile::tempdir().unwrap();
    let exchange = async {
        let mut client = open_socket(home.path(), 0).await;
        let too_long = max_request_body_bytes() as u64 + 1;
        let mut header = vec![TEXT, 0x80 | 127];
        header.extend_from_slice(&too_long.to_be_bytes());
        header.extend_from_slice(&[0; 4]);
        client.write_all(&header).await.unwrap();
        assert!(matches!(client.read(&mut [0; 1]).await, Ok(0) | Err(_)));
    };
    tokio::time::timeout(Duration::from_secs(15), exchange)
        .await
        .expect("the server kept waiting for an oversized frame");
}
