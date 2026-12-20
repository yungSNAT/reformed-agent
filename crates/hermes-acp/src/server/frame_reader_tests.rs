use std::io::ErrorKind;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::io::BufReader;

use super::frame_reader::read_bounded_line;
use super::frame_reader::BoundedFrameReader;
use super::frame_reader::FrameReadOutcome;
use super::frame_reader::MAX_ACP_LINE_BYTES;
use super::AcpServer;
use crate::events::EventSink;
use crate::handler::HermesAcpHandler;
use crate::permissions::PermissionStore;
use crate::session::SessionManager;

fn make_server() -> AcpServer {
    let session_manager = Arc::new(SessionManager::new());
    let event_sink = Arc::new(EventSink::default());
    let permission_store = Arc::new(PermissionStore::new());
    let handler = Arc::new(HermesAcpHandler::new(
        session_manager.clone(),
        event_sink.clone(),
        permission_store.clone(),
    ));
    AcpServer::with_components(handler, session_manager, event_sink, permission_store)
}

#[tokio::test]
async fn read_bounded_line_handles_normal_crlf_eof_and_exact_limits() {
    assert_eq!(MAX_ACP_LINE_BYTES, 16 * 1024 * 1024);

    let mut empty = BufReader::new(&b""[..]);
    assert_eq!(
        read_bounded_line(&mut empty, 16).await.expect("empty eof"),
        FrameReadOutcome::Eof
    );

    let mut reader = BufReader::with_capacity(4, &b"\n\r\nhello\nworld\r\n12345\ntail\r"[..]);
    let cases = [
        (0, FrameReadOutcome::Line(String::new())),
        (5, FrameReadOutcome::Line(String::new())),
        (5, FrameReadOutcome::Line("hello".to_string())),
        (6, FrameReadOutcome::Line("world".to_string())),
        (5, FrameReadOutcome::Line("12345".to_string())),
        (5, FrameReadOutcome::Line("tail\r".to_string())),
        (5, FrameReadOutcome::Eof),
    ];
    for (limit, expected) in cases {
        let actual = read_bounded_line(&mut reader, limit)
            .await
            .expect("read bounded line");
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn read_bounded_line_handles_chunked_growth_and_zero_limit_overflow() {
    let cases: &[(&[u8], usize, usize, FrameReadOutcome)] = &[
        (
            b"abcdefghij\n",
            3,
            10,
            FrameReadOutcome::Line("abcdefghij".to_string()),
        ),
        (b"abc\r\n", 4, 4, FrameReadOutcome::Line("abc".to_string())),
        (
            b"a\n",
            8,
            0,
            FrameReadOutcome::Oversized { dropped_bytes: 1 },
        ),
    ];
    for (input, buf_cap, limit, expected) in cases {
        let mut reader = BufReader::with_capacity(*buf_cap, *input);
        let actual = read_bounded_line(&mut reader, *limit)
            .await
            .expect("chunked frame");
        assert_eq!(&actual, expected);
    }
}

#[tokio::test]
async fn read_bounded_line_drains_oversized_frames_and_recovers() {
    let mut payload = Vec::new();
    payload.extend_from_slice(b"1234567\n");
    payload.extend_from_slice(&[b'x'; 40]);
    payload.extend_from_slice(b"\xff\xfe\n");
    payload.extend_from_slice(b"ok\n");
    payload.extend_from_slice(&[b'z'; 15]);

    let mut reader = BufReader::with_capacity(4, &payload[..]);
    let expected = [
        FrameReadOutcome::Oversized { dropped_bytes: 7 },
        FrameReadOutcome::Oversized { dropped_bytes: 42 },
        FrameReadOutcome::Line("ok".to_string()),
        FrameReadOutcome::Oversized { dropped_bytes: 15 },
        FrameReadOutcome::Eof,
    ];
    for want in expected {
        let got = read_bounded_line(&mut reader, 6)
            .await
            .expect("drain/recover frame");
        assert_eq!(got, want);
    }
}

#[tokio::test]
async fn read_bounded_line_rejects_invalid_utf8_within_limit() {
    let mut reader = BufReader::new(&b"\xff\xfe\nok\n\xfe"[..]);
    let err = read_bounded_line(&mut reader, 16)
        .await
        .expect_err("invalid utf8 line");
    assert_eq!(err.kind(), ErrorKind::InvalidData);

    assert_eq!(
        read_bounded_line(&mut reader, 16)
            .await
            .expect("next line after utf8 error"),
        FrameReadOutcome::Line("ok".to_string())
    );
    let eof_err = read_bounded_line(&mut reader, 16)
        .await
        .expect_err("invalid utf8 at eof");
    assert_eq!(eof_err.kind(), ErrorKind::InvalidData);
}

#[tokio::test]
async fn bounded_frame_reader_preserves_state_across_select_cancellation() {
    let (mut writer, reader) = tokio::io::duplex(64);
    let mut frames = BoundedFrameReader::new(reader, 12);

    writer.write_all(b"hello ").await.expect("write part 1");
    let pending =
        tokio::time::timeout(std::time::Duration::from_millis(20), frames.next_frame()).await;
    assert!(pending.is_err(), "reader should wait for newline");

    writer.write_all(b"world\n").await.expect("write part 2");
    assert_eq!(
        frames.next_frame().await.expect("complete line"),
        FrameReadOutcome::Line("hello world".to_string())
    );

    writer
        .write_all(b"0123456789abcdef")
        .await
        .expect("write oversized part 1");
    let pending_oversized =
        tokio::time::timeout(std::time::Duration::from_millis(20), frames.next_frame()).await;
    assert!(
        pending_oversized.is_err(),
        "oversized drain should wait for newline"
    );

    writer
        .write_all(b"ghij\nafter\n")
        .await
        .expect("write oversized part 2");
    assert_eq!(
        frames.next_frame().await.expect("oversized after cancel"),
        FrameReadOutcome::Oversized { dropped_bytes: 20 }
    );
    assert_eq!(
        frames.next_frame().await.expect("recovery after cancel"),
        FrameReadOutcome::Line("after".to_string())
    );
}

#[tokio::test]
async fn server_run_on_rejects_oversized_frames_and_continues_serving() {
    let server = make_server();
    let oversized_first = format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"status.get","pad":"{}"}}"#,
        "a".repeat(200)
    );
    let valid = r#"{"jsonrpc":"2.0","id":1,"method":"status.get"}"#;
    let oversized_eof = "b".repeat(180);
    let input = format!("{oversized_first}\n{valid}\n{oversized_eof}");

    let mut output = Vec::new();
    server
        .run_on_with_max_line_bytes(input.as_bytes(), &mut output, 128)
        .await
        .expect("server completes cleanly");

    let text = String::from_utf8(output).expect("utf8 server output");
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("json response line"))
        .collect();

    assert_eq!(lines.len(), 3, "expected error, ok response, and eof error");
    assert_eq!(lines[0]["id"], serde_json::Value::Null);
    assert_eq!(lines[0]["error"]["code"], -32600);
    assert_eq!(
        lines[0]["error"]["message"],
        "Request line exceeds maximum size"
    );
    assert_eq!(lines[1]["id"], 1);
    assert_eq!(lines[1]["result"]["status"], "ready");
    assert_eq!(lines[2]["id"], serde_json::Value::Null);
    assert_eq!(lines[2]["error"]["code"], -32600);
    assert_eq!(
        lines[2]["error"]["message"],
        "Request line exceeds maximum size"
    );
}

#[tokio::test]
async fn server_run_on_propagates_invalid_utf8_stream_error() {
    let server = make_server();
    let mut output = Vec::new();
    let err = server
        .run_on_with_max_line_bytes(&b"\xff\xfe\n"[..], &mut output, 128)
        .await
        .expect_err("invalid utf8 should fail");
    assert!(
        err.to_string().contains("UTF-8"),
        "expected UTF-8 error message, got: {err}"
    );
}

/// The line buffer grows by doubling as small chunks arrive, but never
/// reserves past the cap.
#[tokio::test]
async fn read_bounded_line_never_reserves_past_the_cap() {
    let max_bytes = 100;
    let mut data = vec![b'a'; max_bytes - 1];
    data.push(b'\n');
    let mut reader = BufReader::with_capacity(1, &data[..]);
    let outcome = read_bounded_line(&mut reader, max_bytes)
        .await
        .expect("read line");
    let line = match outcome {
        FrameReadOutcome::Line(line) => line,
        other => panic!("expected a line, got {other:?}"),
    };
    assert_eq!(line.len(), max_bytes - 1);
    assert!(line.capacity() <= max_bytes, "capacity {}", line.capacity());
}
