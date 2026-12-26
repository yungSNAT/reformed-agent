// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use hermes_core::AgentError;
use serde_json::{json, Value};

use super::super::{A2aServerState, A2A_PATH, MAX_A2A_REQUEST_BYTES};
use super::{
    handle_stream, handle_stream_with_timeout, io_before, parse_http_head, read_http_request,
    serve_incoming, serve_listener, serve_listener_with_policy, ACCEPT_RETRY_PAUSE,
    MAX_CONNECTIONS, MAX_DISCARDED_BYTES, REQUEST_IO_TIMEOUT,
};

fn spawn_server(
    state: A2aServerState,
    count: usize,
) -> (SocketAddr, thread::JoinHandle<Result<(), AgentError>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || serve_listener(&listener, Some(count), &state));
    (addr, handle)
}

fn raw_bytes_http(addr: SocketAddr, request: &[u8]) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(request).expect("write request");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    response
}

fn split_http_json(raw: &str) -> (&str, Value) {
    let (head, body) = raw.split_once("\r\n\r\n").expect("HTTP separator");
    let parsed: Value = serde_json::from_str(body).expect("JSON body");
    (head, parsed)
}

fn padded_head(len: usize) -> String {
    let start = "GET /healthz HTTP/1.1\r\nX-Pad: ";
    format!("{start}{}", "a".repeat(len - start.len()))
}

fn assert_head_rejected(raw: &[u8], expected_status: u16, expected_error: &str) {
    let Err(reply) = parse_http_head(raw) else {
        panic!("expected rejection for {:?}", String::from_utf8_lossy(raw));
    };
    assert_eq!(reply.status, expected_status);
    assert!(reply.body.contains(expected_error), "body={}", reply.body);
}

#[test]
fn parse_http_head_rejects_framing_smuggling() {
    assert_head_rejected(
        b"POST /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked",
        400,
        "transfer_encoding_unsupported",
    );
    for raw in [
        b"POST /a2a HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1".as_slice(),
        b"POST /a2a HTTP/1.1\r\nContent-Length: 12a".as_slice(),
        b"POST /a2a HTTP/1.1\r\nContent-Length: ".as_slice(),
    ] {
        assert_head_rejected(raw, 400, "invalid_content_length");
    }
}

#[test]
fn parse_http_head_rejects_malformed_lines_and_headers() {
    let malformed: &[&[u8]] = &[
        b"GET /healthz HTTP/1.1\r\nHost : 127.0.0.1",
        b"GET /healthz HTTP/1.1\r\n Host: 127.0.0.1",
        b"GET /healthz HTTP/1.1\r\nX-Test: a\rb",
        b"GET /healthz HTTP/1.1\r\nX-Test: a\nb",
        b"GET\t/healthz HTTP/1.1\r\nHost: 127.0.0.1",
        b"GET  /healthz HTTP/1.1\r\nHost: 127.0.0.1",
        b"GET /healthz HTTP/1.9\r\nHost: 127.0.0.1",
        b"GET /health\x01z HTTP/1.1\r\nHost: 127.0.0.1",
        b"GET /health\x7fz HTTP/1.1\r\nHost: 127.0.0.1",
        b" /healthz HTTP/1.1\r\nHost: 127.0.0.1",
        b"G(T /healthz HTTP/1.1\r\nHost: 127.0.0.1",
        b"GET  HTTP/1.1\r\nHost: 127.0.0.1",
        b"GET /healthz HTTP/1.1\r\nBadHeaderNoColon",
        b"GET /healthz HTTP/1.1\r\nX-Bad: \xff",
    ];
    for raw in malformed {
        assert_head_rejected(raw, 400, "malformed_request");
    }
}

#[test]
fn parse_http_head_enforces_exact_1_mib_boundary() {
    let exact =
        format!("POST /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {MAX_A2A_REQUEST_BYTES}");
    assert!(parse_http_head(exact.as_bytes()).is_ok());

    let over = format!(
        "POST /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}",
        MAX_A2A_REQUEST_BYTES + 1
    );
    assert_head_rejected(over.as_bytes(), 413, "payload_too_large");
}

#[test]
fn read_http_request_handles_431_eof_incomplete_and_truncated_body() {
    let (addr, server) = spawn_server(A2aServerState::default(), 4);

    drop(TcpStream::connect(addr).expect("connect empty eof"));

    // The server reads every byte of this head, so its close cannot reset the reply.
    let raw_431 = raw_bytes_http(addr, padded_head(16_388).as_bytes());
    let (head_431, body_431) = split_http_json(&raw_431);
    assert!(head_431.starts_with("HTTP/1.1 431"), "{head_431}");
    assert_eq!(body_431["error"], "headers_too_large");

    let mut partial = TcpStream::connect(addr).expect("connect partial");
    partial
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1")
        .expect("write partial");
    partial
        .shutdown(Shutdown::Write)
        .expect("half-close partial");
    let mut partial_resp = String::new();
    partial
        .read_to_string(&mut partial_resp)
        .expect("read partial");
    let (head_inc, body_inc) = split_http_json(&partial_resp);
    assert!(head_inc.starts_with("HTTP/1.1 400"), "{head_inc}");
    assert_eq!(body_inc["error"], "incomplete_request");

    let mut trunc = TcpStream::connect(addr).expect("connect trunc");
    trunc
        .write_all(b"POST /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 100\r\n\r\nshort")
        .expect("write trunc");
    trunc.shutdown(Shutdown::Write).expect("half-close trunc");
    let mut trunc_resp = String::new();
    trunc.read_to_string(&mut trunc_resp).expect("read trunc");
    let (head_trunc, body_trunc) = split_http_json(&trunc_resp);
    assert!(head_trunc.starts_with("HTTP/1.1 400"), "{head_trunc}");
    assert_eq!(body_trunc["error"], "truncated_body");

    server.join().expect("join server").expect("server ok");
}

#[test]
fn a_head_of_exactly_16_kib_is_accepted() {
    let (addr, server) = spawn_server(A2aServerState::default(), 1);
    let raw = raw_bytes_http(addr, format!("{}\r\n\r\n", padded_head(16_384)).as_bytes());
    assert!(raw.starts_with("HTTP/1.1 200 OK"), "{raw}");
    server.join().expect("join server").expect("server ok");
}

#[test]
fn read_http_request_stops_at_the_declared_body_length() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind body listener");
    let addr = listener.local_addr().expect("body addr");
    let mut client = TcpStream::connect(addr).expect("connect body client");
    let body = "b".repeat(6_000);
    let raw = format!(
        "POST {A2A_PATH} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}extra",
        body.len()
    );
    client.write_all(raw.as_bytes()).expect("write body");
    let (mut server, _) = listener.accept().expect("accept body client");
    let Ok(Some(request)) = read_http_request(&mut server, REQUEST_IO_TIMEOUT) else {
        panic!("a complete request must be read");
    };
    assert_eq!(request.body, body.as_bytes());
}

#[test]
fn read_http_request_handles_413_and_multichunk_body() {
    let (addr, server) = spawn_server(A2aServerState::default(), 2);

    let over = MAX_A2A_REQUEST_BYTES + 1;
    let req_413 = format!(
        "POST {A2A_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {over}\r\n\r\n",
        addr.port()
    );
    let raw_413 = raw_bytes_http(addr, req_413.as_bytes());
    let (head_413, body_413) = split_http_json(&raw_413);
    assert!(head_413.starts_with("HTTP/1.1 413"), "{head_413}");
    assert_eq!(body_413["error"], "payload_too_large");

    let big_msg = "m".repeat(10_000);
    let payload = json!({
        "jsonrpc": "2.0", "id": 9, "method": "message/send", "params": {"message": big_msg}
    })
    .to_string();
    let head = format!(
        "POST {A2A_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        addr.port(),
        payload.len()
    );
    let mut multi = TcpStream::connect(addr).expect("connect multi");
    multi.write_all(head.as_bytes()).expect("write head");
    let (first_half, second_half) = payload.as_bytes().split_at(5000);
    multi.write_all(first_half).expect("write chunk 1");
    multi.write_all(second_half).expect("write chunk 2");
    let mut multi_resp = String::new();
    multi.read_to_string(&mut multi_resp).expect("read multi");
    let (head_multi, body_multi) = split_http_json(&multi_resp);
    assert!(head_multi.starts_with("HTTP/1.1 200 OK"), "{head_multi}");
    assert_eq!(body_multi["result"]["state"], "submitted");

    server.join().expect("join server").expect("server ok");
}

/// Serves one request and returns the client's reply and the count of unread bytes
/// (0 or 1) that the server would leave behind on closing.
fn reply_and_unread_input(request: Vec<u8>) -> (String, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind discard listener");
    let addr = listener.local_addr().expect("discard addr");
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).expect("connect discard client");
        // The server may stop reading first, so the caller judges the reply instead.
        let _ = stream.write_all(&request);
        let _ = stream.shutdown(Shutdown::Write);
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        response
    });
    let (mut stream, _) = listener.accept().expect("accept discard client");
    handle_stream(&mut stream, &A2aServerState::default()).expect("handle discard client");
    let unread = stream.read(&mut [0_u8; 1]).expect("look for unread input");
    drop(stream);
    (client.join().expect("join discard client"), unread)
}

#[test]
fn an_early_error_reply_survives_the_input_that_follows_it() {
    let over = MAX_A2A_REQUEST_BYTES + 1;
    let body = "b".repeat(over);
    for (head, status) in [
        (
            format!("POST /a2a HTTP/1.1\r\nContent-Length: {over}\r\n\r\n"),
            413,
        ),
        (padded_head(16_388), 431),
        (
            "POST /a2a HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".to_string(),
            400,
        ),
    ] {
        let (reply, unread) = reply_and_unread_input(format!("{head}{body}").into_bytes());
        assert_eq!(unread, 0, "unread input resets the {status} reply");
        assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")), "{reply}");
    }
}

#[test]
fn discarding_input_stops_at_its_byte_limit() {
    let request = padded_head(MAX_DISCARDED_BYTES + 1024 * 1024);
    let (_, unread) = reply_and_unread_input(request.into_bytes());
    assert_eq!(unread, 1, "input past the limit must stay unread");
}

#[test]
fn handle_stream_returns_405_for_wrong_methods() {
    let (addr, server) = spawn_server(A2aServerState::default(), 3);
    for req in [
        "GET /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        "DELETE /a2a HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        "POST /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
    ] {
        let raw = raw_bytes_http(addr, req.as_bytes());
        let (head, body) = split_http_json(&raw);
        assert!(
            head.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{head}"
        );
        assert_eq!(body["error"], "method_not_allowed");
    }
    server.join().expect("join server").expect("server ok");
}

#[test]
fn slowloris_monotonic_deadline_returns_408() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind timeout listener");
    let addr = listener.local_addr().expect("timeout addr");
    let timeout_server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept slowloris");
        let state = A2aServerState::default();
        handle_stream_with_timeout(&mut stream, &state, Duration::from_millis(80))
    });
    let mut slow = TcpStream::connect(addr).expect("connect slowloris");
    slow.write_all(b"POST /a2a HTTP/1.1\r\nHost: 127.0.0.1")
        .expect("write partial");
    let mut response = String::new();
    slow.read_to_string(&mut response)
        .expect("read timeout response");
    let (head, body) = split_http_json(&response);
    assert!(head.starts_with("HTTP/1.1 408 Request Timeout"), "{head}");
    assert_eq!(body["error"], "request_timeout");
    timeout_server.join().expect("join timeout").expect("ok");
}

#[test]
fn daemon_mode_recovers_after_broken_client_and_handle_stream_serves() {
    let daemon = TcpListener::bind("127.0.0.1:0").expect("bind daemon listener");
    let daemon_addr = daemon.local_addr().expect("daemon addr");
    let daemon_handle = thread::spawn(move || {
        let state = A2aServerState::default();
        serve_listener_with_policy(&daemon, Some(2), true, &state, Duration::from_millis(80))
    });
    let mut stalled = TcpStream::connect(daemon_addr).expect("connect broken client");
    stalled.write_all(b"GET /healthz").expect("write broken");
    drop(stalled);
    let healthy = raw_bytes_http(
        daemon_addr,
        b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let (ok_head, ok_body) = split_http_json(&healthy);
    assert!(ok_head.starts_with("HTTP/1.1 200 OK"), "{ok_head}");
    assert_eq!(ok_body["status"], "ok");
    daemon_handle
        .join()
        .expect("join daemon")
        .expect("daemon survived");

    let direct = TcpListener::bind("127.0.0.1:0").expect("bind direct");
    let direct_addr = direct.local_addr().expect("direct addr");
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(direct_addr).expect("connect direct");
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .expect("write");
        let mut out = String::new();
        stream.read_to_string(&mut out).expect("read");
        out
    });
    let (mut srv, _) = direct.accept().expect("accept direct");
    handle_stream(&mut srv, &A2aServerState::default()).expect("handle direct");
    drop(srv);
    assert!(client
        .join()
        .expect("join direct")
        .starts_with("HTTP/1.1 200 OK"));
}

fn make_reset_stream() -> TcpStream {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind reset listener");
    let addr = listener.local_addr().expect("reset addr");
    let client = TcpStream::connect(addr).expect("connect reset client");
    let (mut srv, _) = listener.accept().expect("accept reset stream");
    srv.write_all(b"x").expect("seed unread byte");
    srv.flush().expect("flush unread byte");
    let mut peek_buf = [0_u8; 1];
    client.peek(&mut peek_buf).expect("wait for unread byte");
    drop(client);
    srv
}

#[test]
fn a_reply_is_not_written_after_its_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind zero-timeout listener");
    let addr = listener.local_addr().expect("zero-timeout addr");
    let mut client = TcpStream::connect(addr).expect("connect zero-timeout");
    let (mut stream, _) = listener.accept().expect("accept zero-timeout");
    let err = handle_stream_with_timeout(&mut stream, &A2aServerState::default(), Duration::ZERO)
        .expect_err("an expired deadline must stop the reply");
    assert!(
        err.to_string().contains("write agent-card response"),
        "{err}"
    );
    drop(stream);
    let mut response = String::new();
    client
        .read_to_string(&mut response)
        .expect("read zero-timeout response");
    assert_eq!(response, "");
}

#[test]
fn io_before_retries_an_interrupted_call_and_stops_at_the_deadline() {
    let mut outcomes: Vec<io::Result<usize>> = vec![Ok(3), Err(ErrorKind::Interrupted.into())];
    let deadline = Instant::now() + Duration::from_secs(60);
    let count = io_before(deadline, |_| outcomes.pop().expect("one retry only"));
    assert_eq!(count.expect("call after the interruption"), 3);

    let expired = io_before(Instant::now(), |_| Ok(1)).expect_err("deadline has passed");
    assert_eq!(expired.kind(), ErrorKind::TimedOut);
}

#[test]
fn serve_listener_refuses_a_public_listener_without_a_token() {
    let listener = TcpListener::bind("0.0.0.0:0").expect("bind wildcard listener");
    // Accepting fails at once instead of waiting for a client.
    listener.set_nonblocking(true).expect("nonblocking");
    let open = serve_listener(&listener, Some(1), &A2aServerState::default())
        .expect_err("a public listener needs a token");
    assert!(
        open.to_string().contains("refusing non-loopback A2A bind"),
        "{open}"
    );

    let authed = A2aServerState::new(Some("s3cr3t".to_string()));
    let accepting = serve_listener(&listener, Some(1), &authed).expect_err("no client connects");
    assert!(
        accepting.to_string().contains("accept agent-card"),
        "{accepting}"
    );
}

#[test]
fn stalled_clients_do_not_block_another_client() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind shared listener");
    let addr = listener.local_addr().expect("shared addr");
    thread::spawn(move || serve_listener(&listener, None, &A2aServerState::default()));
    let _stalled: Vec<TcpStream> = (1..MAX_CONNECTIONS)
        .map(|_| TcpStream::connect(addr).expect("connect stalled client"))
        .collect();

    let mut healthy = TcpStream::connect(addr).expect("connect healthy client");
    healthy
        .set_read_timeout(Some(REQUEST_IO_TIMEOUT / 2))
        .expect("set read timeout");
    healthy
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        .expect("write healthy request");
    let mut response = String::new();
    healthy
        .read_to_string(&mut response)
        .expect("reply while the other clients stall");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
}

#[test]
fn serve_incoming_propagates_errors_in_strict_mode() {
    let state = A2aServerState::default();
    let timeout = Duration::from_millis(200);

    let accept_err = serve_incoming(
        vec![Err(io::Error::other("accept boom"))],
        Some(1),
        false,
        &state,
        timeout,
    )
    .expect_err("non-daemon accept error must propagate");
    assert!(
        accept_err.to_string().contains("accept agent-card"),
        "{accept_err}"
    );

    let read_err = serve_incoming(
        vec![Ok(make_reset_stream())],
        Some(1),
        false,
        &state,
        timeout,
    )
    .expect_err("non-daemon stream I/O error must propagate");
    assert!(
        read_err.to_string().contains("read agent-card request"),
        "{read_err}"
    );
}

#[test]
fn serve_incoming_recovers_errors_in_daemon_mode() {
    let state = A2aServerState::default();
    let timeout = Duration::from_millis(200);
    let ok_listener = TcpListener::bind("127.0.0.1:0").expect("bind recovery listener");
    let ok_addr = ok_listener.local_addr().expect("recovery addr");
    let client = thread::spawn(move || {
        raw_bytes_http(ok_addr, b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
    });
    let (good_srv, _) = ok_listener.accept().expect("accept good stream");
    serve_incoming(
        vec![
            Err(io::Error::other("transient accept")),
            Ok(make_reset_stream()),
            Ok(good_srv),
        ],
        Some(3),
        true,
        &state,
        timeout,
    )
    .expect("daemon recovery must survive accept and stream errors");
    let resp = client.join().expect("join recovery client");
    assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
}

#[test]
fn daemon_mode_pauses_after_a_failed_accept() {
    let failures = (0..2).map(|_| Err(io::Error::other("no free file handles")));
    let started = Instant::now();
    serve_incoming(
        failures,
        None,
        true,
        &A2aServerState::default(),
        REQUEST_IO_TIMEOUT,
    )
    .expect("daemon mode survives failed accepts");
    // Only the lower limit matters, so a slow machine cannot fail this.
    assert!(started.elapsed() >= ACCEPT_RETRY_PAUSE);
}
