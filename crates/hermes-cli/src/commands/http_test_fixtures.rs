// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Loopback HTTP fixtures shared by the skill-resolution and autopilot tests.

pub(super) async fn closed_loopback_base_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind port");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    format!("http://{addr}")
}

pub(super) async fn spawn_raw_http_responses(
    responses: Vec<Vec<u8>>,
) -> (
    String,
    impl std::future::Future<Output = Result<(), tokio::task::JoinError>>,
) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw listener");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let task = tokio::spawn(async move {
        for payload in responses {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut req_buf = [0u8; 2048];
            let _ = stream.read(&mut req_buf).await;
            let _ = stream.write_all(&payload).await;
            let _ = stream.shutdown().await;
        }
    });
    // Start the deadline at join. The caller may first need the test environment lock.
    let join = async move {
        tokio::time::timeout(std::time::Duration::from_secs(5), task)
            .await
            .expect("mock server did not receive all expected requests")
    };
    (base, join)
}

pub(super) fn raw_http_header_response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").into_bytes();
    out.extend_from_slice(body);
    out
}

pub(super) fn raw_http_body(status: &str, body: &[u8]) -> Vec<u8> {
    raw_http_header_response(status, &format!("Content-Length: {}\r\n", body.len()), body)
}

pub(super) fn raw_http_declared_len(status: &str, declared_len: usize, body: &[u8]) -> Vec<u8> {
    raw_http_header_response(status, &format!("Content-Length: {declared_len}\r\n"), body)
}

pub(super) fn chunked_http_response(status: &str, chunks: &[&[u8]]) -> Vec<u8> {
    let head =
        format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
    let mut out = head.into_bytes();
    for chunk in chunks {
        out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}
