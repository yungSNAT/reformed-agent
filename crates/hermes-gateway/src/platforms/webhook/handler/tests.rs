//! Boundary tests for webhook request framing and dispatch.

use super::*;
use crate::platforms::webhook::tests::{
    config_with_route_secret, make_adapter, request_reply, sign_v2, TEST_NOW,
};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::TcpStream;

/// The server read and write halves of a loopback connection, and its client end.
async fn server_halves() -> (OwnedReadHalf, OwnedWriteHalf, TcpStream) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    let (reader, writer) = server.into_split();
    (reader, writer, client)
}

#[tokio::test]
async fn head_ready_accepts_a_head_of_exactly_the_limit() {
    let (_reader, mut writer, _client) = server_halves().await;
    let mut at_limit = vec![b'x'; MAX_HEADER_BYTES];
    assert_eq!(head_ready(&mut writer, &at_limit).await.unwrap(), None);
    at_limit.extend_from_slice(b"\r\n\r\n");
    let ready = head_ready(&mut writer, &at_limit).await.unwrap();
    assert_eq!(ready, Some(Some(MAX_HEADER_BYTES)));
    let over = vec![b'x'; MAX_HEADER_BYTES + 1];
    assert_eq!(head_ready(&mut writer, &over).await.unwrap(), Some(None));
}

#[tokio::test]
async fn content_length_is_required_only_when_body_bytes_follow_the_head() {
    let (_reader, mut writer, _client) = server_halves().await;
    for (declared, buf_len, expected) in
        [(None, 5, Some(0)), (None, 6, None), (Some(3), 6, Some(3))]
    {
        let resolved = resolve_content_len(&mut writer, declared, buf_len, 5)
            .await
            .unwrap();
        assert_eq!(resolved, expected, "{declared:?} {buf_len}");
    }
}

#[tokio::test]
async fn a_body_of_exactly_the_limit_is_accepted() {
    let (_reader, mut writer, _client) = server_halves().await;
    for (len, expected) in [(64, Some(64)), (65, None)] {
        let head = format!("POST /webhook HTTP/1.1\r\nHost: localhost\r\nContent-Length: {len}");
        let (_, _, headers) = ParsedHeaders::parse_strict(head.as_bytes()).unwrap();
        let resolved = parse_strict_content_len(&mut writer, &headers, 0, 0, 64)
            .await
            .unwrap();
        assert_eq!(resolved, expected, "{len}");
    }
}

/// The body read neither reads past the declared length nor waits for more
/// input once the body is complete.
#[tokio::test]
async fn body_read_stops_at_the_declared_length() {
    let cases: [(&[u8], &[u8]); 2] = [(b"HEAD12", b"345XYZ"), (b"HEAD12345", b"")];
    for (buffered, sent) in cases {
        let (mut reader, mut writer, mut client) = server_halves().await;
        client.write_all(sent).await.unwrap();
        let mut buf = buffered.to_vec();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let complete = read_request_body(&mut reader, &mut writer, deadline, &mut buf, 4, 5)
            .await
            .unwrap();
        assert!(complete, "{sent:?}");
        assert_eq!(buf, b"HEAD12345");
    }
}

#[tokio::test]
async fn a_signed_get_on_another_path_is_not_an_outbound_poll() {
    let (_dir, adapter) = make_adapter(config_with_route_secret("127.0.0.1", "route-secret"));
    let signature = sign_v2("global-secret", TEST_NOW, b"");
    let request = format!(
        "GET /webhook/elsewhere HTTP/1.1\r\nX-Webhook-Timestamp: {TEST_NOW}\r\nX-Webhook-Signature-V2: {signature}\r\n\r\n"
    );
    let reply = request_reply(&adapter, &request).await;
    assert!(reply.starts_with("HTTP/1.1 404"), "{reply}");
}
