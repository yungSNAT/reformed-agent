// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncReadExt, ReadBuf};

struct ChunkedReader<'a> {
    data: &'a [u8],
    pos: usize,
    max_chunk: usize,
}

impl<'a> ChunkedReader<'a> {
    fn new(data: &'a [u8], max_chunk: usize) -> Self {
        Self {
            data,
            pos: 0,
            max_chunk,
        }
    }
}

impl AsyncRead for ChunkedReader<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.pos >= self.data.len() {
            return Poll::Ready(Ok(()));
        }
        let take = (self.data.len() - self.pos)
            .min(self.max_chunk)
            .min(buf.remaining());
        buf.put_slice(&self.data[self.pos..self.pos + take]);
        self.pos += take;
        Poll::Ready(Ok(()))
    }
}

struct PendingReader;

impl AsyncRead for PendingReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }
}

fn sign_v2_hex(secret: &str, ts: i64, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{ts}.").as_bytes());
    mac.update(body);
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn make_drip_adapter(secret: &str, ts: i64) -> (tempfile::TempDir, WebhookAdapter) {
    let dir = crate::platforms::webhook_replay::replay_tempdir();
    let config = WebhookConfig {
        host: "127.0.0.1".into(),
        port: 0,
        path: "/webhook".into(),
        secret: secret.into(),
        signature_scheme: WebhookSignatureScheme::Generic,
        profile: "default".into(),
        replay_store_path: Some(dir.path().join("replay.sqlite3")),
        invalid_config_error: None,
        rate_limit: 30,
        max_body_bytes: default_webhook_max_body_bytes(),
        routes: BTreeMap::new(),
    };
    (
        dir,
        WebhookAdapter::new(config).with_clock(Arc::new(move || Some(ts))),
    )
}

#[tokio::test]
async fn incremental_header_scan_handles_one_byte_drip_and_split_delimiters() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let head = "POST /webhook HTTP/1.1\r\nHost: localhost\r\nContent-Length: 4\r\n\r\nbody";
    for chunk_size in [1, 2, 3, 4, 7, 64] {
        let mut reader = ChunkedReader::new(head.as_bytes(), chunk_size);
        let outcome = read_webhook_head(&mut reader, deadline).await.unwrap();
        let WebhookHeadRead::Ready { buf, header_end } = outcome else {
            panic!("expected Ready for chunk_size={chunk_size}");
        };
        assert_eq!(&buf[..header_end], &head.as_bytes()[..head.len() - 8]);
        assert_eq!(&buf[header_end..header_end + 4], b"\r\n\r\n");
    }

    let prefix = "POST /webhook HTTP/1.1\r\nHost: localhost\r\nX-Pad: ";
    let exact_req = format!(
        "{prefix}{}\r\n\r\n",
        "a".repeat(MAX_HEADER_BYTES - prefix.len())
    );
    let mut exact_reader = ChunkedReader::new(exact_req.as_bytes(), 1);
    let outcome = read_webhook_head(&mut exact_reader, deadline)
        .await
        .unwrap();
    let WebhookHeadRead::Ready { header_end, .. } = outcome else {
        panic!("expected exact 16 KiB header to succeed on 1-byte drip");
    };
    assert_eq!(header_end, MAX_HEADER_BYTES);
}

#[tokio::test]
async fn incremental_header_scan_rejects_oversized_truncated_empty_and_timeout() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let prefix = "POST /webhook HTTP/1.1\r\nHost: localhost\r\nX-Pad: ";
    let over_one = format!(
        "{prefix}{}\r\n\r\n",
        "b".repeat(MAX_HEADER_BYTES - prefix.len() + 1)
    );
    for chunk_size in [1, 4096] {
        let mut reader = ChunkedReader::new(over_one.as_bytes(), chunk_size);
        assert!(matches!(
            read_webhook_head(&mut reader, deadline).await.unwrap(),
            WebhookHeadRead::Error(r#"{"error":"request head too large"}"#)
        ));
    }

    let unterminated = format!("{prefix}{}", "c".repeat(MAX_HEADER_BYTES + 16));
    let mut reader = ChunkedReader::new(unterminated.as_bytes(), 64);
    assert!(matches!(
        read_webhook_head(&mut reader, deadline).await.unwrap(),
        WebhookHeadRead::Error(r#"{"error":"request head too large"}"#)
    ));

    let mut empty = ChunkedReader::new(b"", 1);
    assert!(matches!(
        read_webhook_head(&mut empty, deadline).await.unwrap(),
        WebhookHeadRead::Empty
    ));

    let mut truncated = ChunkedReader::new(b"POST /webhook HTTP/1.1\r\nHost: a", 1);
    assert!(matches!(
        read_webhook_head(&mut truncated, deadline).await.unwrap(),
        WebhookHeadRead::Error(r#"{"error":"malformed request head"}"#)
    ));

    let short_deadline = tokio::time::Instant::now() + Duration::from_millis(20);
    let mut pending = PendingReader;
    assert!(matches!(
        read_webhook_head(&mut pending, short_deadline)
            .await
            .unwrap(),
        WebhookHeadRead::Error(r#"{"error":"request head timeout"}"#)
    ));
}

#[tokio::test]
async fn webhook_body_reader_handles_two_megabytes_drops_and_timeouts() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let total = 2 * 1024 * 1024;
    let payload: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
    let mut buf = b"HEAD\r\n\r\n".to_vec();
    buf.extend_from_slice(&payload[..128]);
    let mut reader = ChunkedReader::new(&payload[128..], 1024);
    assert!(read_webhook_body(&mut reader, &mut buf, 8, total, deadline)
        .await
        .unwrap()
        .is_none());
    assert_eq!(&buf[8..], payload.as_slice());

    let mut dropped_buf = b"HEAD\r\n\r\n".to_vec();
    let mut short_reader = ChunkedReader::new(b"partial-body", 4);
    let mismatch = read_webhook_body(&mut short_reader, &mut dropped_buf, 8, 64, deadline)
        .await
        .unwrap();
    assert_eq!(mismatch, Some(r#"{"error":"body length mismatch"}"#));

    let mut slow_buf = b"HEAD\r\n\r\n".to_vec();
    let short_deadline = tokio::time::Instant::now() + Duration::from_millis(20);
    let mut pending = PendingReader;
    let timeout = read_webhook_body(&mut pending, &mut slow_buf, 8, 64, short_deadline)
        .await
        .unwrap();
    assert_eq!(timeout, Some(r#"{"error":"body read timeout"}"#));
}

#[tokio::test]
async fn split_delimiter_signed_webhook_over_tcp_succeeds() {
    let ts: i64 = 1_760_000_000;
    let (_dir, adapter) = make_drip_adapter("drip-secret", ts);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    adapter.set_inbound_sender(tx).await;

    let body = r#"{"chat_id":"drip-chat","text":"arrived"}"#;
    let sig = sign_v2_hex("drip-secret", ts, body.as_bytes());
    let req = format!(
        "POST /webhook HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nX-Webhook-Timestamp: {ts}\r\nX-Webhook-Signature-V2: {sig}\r\n\r\n{body}",
        body.len()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, peer) = listener.accept().await.unwrap();
    let server_task = tokio::spawn(handle_webhook_request(
        server,
        peer,
        adapter.config.clone(),
        adapter.outbound_queue.clone(),
        adapter.inbound_tx.clone(),
        adapter.seen_deliveries.clone(),
        adapter.rate_windows.clone(),
        adapter.replay_store.clone(),
        adapter.clock.clone(),
    ));
    let split = req.find("\r\n\r\n").unwrap();
    for piece in [
        &req.as_bytes()[..split + 1],
        &req.as_bytes()[split + 1..split + 2],
        &req.as_bytes()[split + 2..split + 3],
        &req.as_bytes()[split + 3..],
    ] {
        client.write_all(piece).await.unwrap();
        tokio::task::yield_now().await;
    }
    client.shutdown().await.unwrap();
    server_task.await.unwrap().unwrap();
    let mut reply = String::new();
    client.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert_eq!(rx.try_recv().unwrap().text, "arrived");
}

#[test]
fn seen_deliveries_fifo_handles_ten_thousand_burst_and_ttl_expiry() {
    let mut seen = SeenDeliveries::default();
    let t0 = Instant::now();
    for i in 0..10_000usize {
        let key = format!("route:delivery-{i}");
        let ts = t0 + Duration::from_millis(i as u64);
        assert!(seen.record_if_new_at(&key, ts));
    }
    assert_eq!((seen.keys.len(), seen.order.len()), (10_000, 10_000));

    let exact_boundary = t0 + DELIVERY_TTL;
    assert!(!seen.record_if_new_at("route:delivery-0", exact_boundary));
    assert_eq!(seen.keys.len(), 10_000);

    let after_first_500 = t0 + DELIVERY_TTL + Duration::from_millis(500);
    assert!(seen.record_if_new_at("route:delivery-0", after_first_500));
    assert!(!seen.record_if_new_at("route:delivery-500", after_first_500));
    assert_eq!((seen.keys.len(), seen.order.len()), (9_501, 9_501));

    let mut live = SeenDeliveries::default();
    assert!(live.record_if_new("gh:live-1"));
    assert!(!live.record_if_new("gh:live-1"));
}
