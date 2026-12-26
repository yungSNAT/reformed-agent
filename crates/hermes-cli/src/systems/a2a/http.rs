// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Strict HTTP/1.x framing, monotonic request deadlines and listener serving.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use hermes_core::AgentError;
use serde_json::json;

use super::auth::{authorize_a2a_request, validate_a2a_bind};
use super::{dispatch_a2a_jsonrpc, A2aServerState, A2A_PATH, MAX_A2A_REQUEST_BYTES};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const REQUEST_IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Most unread input discarded after an early error reply (2 MiB).
const MAX_DISCARDED_BYTES: usize = 2_097_152;
/// Longest time spent on discarding that input.
const DISCARD_TIMEOUT: Duration = Duration::from_secs(2);
/// Connections served at once, so one stalled client cannot block the others.
const MAX_CONNECTIONS: usize = 16;
/// Wait after a failed accept, so a lasting fault cannot keep every thread busy.
const ACCEPT_RETRY_PAUSE: Duration = Duration::from_millis(100);

struct ParsedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

pub(super) struct HttpReply {
    status: u16,
    reason: &'static str,
    content_type: &'static str,
    extra_header: Option<&'static str>,
    body: String,
}

enum ReadErr {
    Io(AgentError),
    Reply(HttpReply),
}

pub(super) fn err_reply(status: u16, reason: &'static str, code: &str) -> HttpReply {
    HttpReply {
        status,
        reason,
        content_type: "application/json",
        extra_header: None,
        body: json!({"error": code}).to_string(),
    }
}

pub(super) fn unauthorized_reply() -> HttpReply {
    HttpReply {
        status: 401,
        reason: "Unauthorized",
        content_type: "application/json",
        extra_header: Some("WWW-Authenticate: Bearer\r\n"),
        body: json!({"error": "unauthorized"}).to_string(),
    }
}

/// Serves agent-card, health and `POST /a2a` JSON-RPC traffic on `listener`.
///
/// Refuses a listener bound beyond loopback when `state` holds no Bearer token.
/// Without `max_requests` it runs until the process ends.
pub fn serve_listener(
    listener: &TcpListener,
    max_requests: Option<usize>,
    state: &A2aServerState,
) -> Result<(), AgentError> {
    let addr = listener
        .local_addr()
        .map_err(|err| AgentError::Io(format!("read A2A listener addr: {err}")))?;
    validate_a2a_bind(&addr.ip().to_string(), state.auth_token())?;
    let serve = || {
        serve_listener_with_policy(
            listener,
            max_requests,
            max_requests.is_none(),
            state,
            REQUEST_IO_TIMEOUT,
        )
    };
    if max_requests.is_some() {
        return serve();
    }
    thread::scope(|scope| {
        for _ in 1..MAX_CONNECTIONS {
            scope.spawn(serve);
        }
        serve()
    })
}

pub(super) fn serve_listener_with_policy(
    listener: &TcpListener,
    max_requests: Option<usize>,
    daemon_recovery: bool,
    state: &A2aServerState,
    timeout: Duration,
) -> Result<(), AgentError> {
    serve_incoming(
        listener.incoming(),
        max_requests,
        daemon_recovery,
        state,
        timeout,
    )
}

pub(super) fn serve_incoming<I>(
    incoming: I,
    max_requests: Option<usize>,
    daemon_recovery: bool,
    state: &A2aServerState,
    timeout: Duration,
) -> Result<(), AgentError>
where
    I: IntoIterator<Item = std::io::Result<TcpStream>>,
{
    for (served, item) in (1usize..).zip(incoming) {
        let mut stream = match item {
            Ok(stream) => stream,
            Err(err) if daemon_recovery => {
                tracing::warn!("A2A listener accept failed: {err}");
                thread::sleep(ACCEPT_RETRY_PAUSE);
                continue;
            }
            Err(err) => {
                return Err(AgentError::Io(format!(
                    "accept agent-card connection: {err}"
                )));
            }
        };
        if let Err(err) = handle_stream_with_timeout(&mut stream, state, timeout) {
            if daemon_recovery {
                tracing::warn!("A2A connection handling failed: {err}");
            } else {
                return Err(err);
            }
        }
        if max_requests.is_some_and(|limit| served >= limit) {
            break;
        }
    }
    Ok(())
}

/// Handles a single HTTP/1.1 connection for agent-card, health and `POST /a2a`.
pub fn handle_stream(stream: &mut TcpStream, state: &A2aServerState) -> Result<(), AgentError> {
    handle_stream_with_timeout(stream, state, REQUEST_IO_TIMEOUT)
}

pub(super) fn handle_stream_with_timeout(
    stream: &mut TcpStream,
    state: &A2aServerState,
    timeout: Duration,
) -> Result<(), AgentError> {
    let (reply, input_left) = match read_http_request(stream, timeout) {
        Ok(None) => return Ok(()),
        Ok(Some(request)) => {
            let addr = stream
                .local_addr()
                .map_err(|err| AgentError::Io(format!("read agent-card server addr: {err}")))?;
            (route_request(&request, state, addr), false)
        }
        Err(ReadErr::Reply(reply)) => (reply, true),
        Err(ReadErr::Io(err)) => return Err(err),
    };
    let extra = reply.extra_header.unwrap_or("");
    let raw = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: {}\r\n{extra}\
         content-length: {}\r\nconnection: close\r\n\r\n{}",
        reply.status,
        reply.reason,
        reply.content_type,
        reply.body.len(),
        reply.body
    );
    let deadline = Instant::now() + timeout;
    write_with_deadline(stream, raw.as_bytes(), deadline)
        .map_err(|err| AgentError::Io(format!("write agent-card response: {err}")))?;
    let _ = stream.shutdown(Shutdown::Write);
    if input_left {
        discard_input(stream, deadline.min(Instant::now() + DISCARD_TIMEOUT));
    }
    Ok(())
}

/// Reads and drops what the client still sends, because closing a socket with
/// unread input resets the connection and can lose the reply.
fn discard_input(stream: &mut TcpStream, deadline: Instant) {
    let mut chunk = [0_u8; 8192];
    let mut discarded = 0_usize;
    while (0..MAX_DISCARDED_BYTES).contains(&discarded) {
        let read = io_before(deadline, |remaining| {
            // macOS refuses a timeout once the client has closed its side too. Such a read
            // cannot block.
            let _ = stream.set_read_timeout(Some(remaining));
            stream.read(&mut chunk)
        });
        match read {
            Ok(read_len @ 1..) => discarded += read_len,
            _ => break,
        }
    }
}

fn route_request(request: &ParsedRequest, state: &A2aServerState, addr: SocketAddr) -> HttpReply {
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", A2A_PATH) => match authorize_a2a_request(&request.headers, state.auth_token()) {
            Err(reply) => reply,
            Ok(()) => HttpReply {
                status: 200,
                reason: "OK",
                content_type: "application/json",
                extra_header: None,
                body: dispatch_a2a_jsonrpc(&request.body, state).to_string(),
            },
        },
        ("GET", path) if path != A2A_PATH => {
            let (status, content_type, body) =
                super::super::agent_card_response_for_path(path, addr);
            HttpReply {
                status,
                reason: if status == 200 { "OK" } else { "Not Found" },
                content_type,
                extra_header: None,
                body,
            }
        }
        _ => err_reply(405, "Method Not Allowed", "method_not_allowed"),
    }
}

/// Calls `op` with the time left, again if a signal interrupts it, until `deadline`.
fn io_before(
    deadline: Instant,
    mut op: impl FnMut(Duration) -> io::Result<usize>,
) -> io::Result<usize> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        match op(remaining) {
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            outcome => return outcome,
        }
    }
}

fn read_with_deadline(
    stream: &mut TcpStream,
    buf: &mut [u8],
    deadline: Instant,
) -> Result<usize, ReadErr> {
    io_before(deadline, |remaining| {
        stream.set_read_timeout(Some(remaining))?;
        stream.read(buf)
    })
    .map_err(|err| match err.kind() {
        ErrorKind::TimedOut | ErrorKind::WouldBlock => {
            ReadErr::Reply(err_reply(408, "Request Timeout", "request_timeout"))
        }
        _ => ReadErr::Io(AgentError::Io(format!("read agent-card request: {err}"))),
    })
}

fn write_with_deadline(
    stream: &mut TcpStream,
    mut pending: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    while !pending.is_empty() {
        let written = io_before(deadline, |remaining| {
            stream.set_write_timeout(Some(remaining))?;
            stream.write(pending)
        })?;
        pending = &pending[written..];
    }
    Ok(())
}

fn read_http_request(
    stream: &mut TcpStream,
    timeout: Duration,
) -> Result<Option<ParsedRequest>, ReadErr> {
    let deadline = Instant::now() + timeout;
    let Some((buf, head_end)) = read_head_bytes(stream, deadline)? else {
        return Ok(None);
    };
    let (method, path, headers, content_len) =
        parse_http_head(&buf[..head_end]).map_err(ReadErr::Reply)?;
    let tail = &buf[head_end + 4..];
    let mut body = tail[..tail.len().min(content_len)].to_vec();
    let mut chunk = [0_u8; 8192];
    while body.len() < content_len {
        let want = content_len.saturating_sub(body.len()).min(chunk.len());
        let read_len = read_with_deadline(stream, &mut chunk[..want], deadline)?;
        if read_len == 0 {
            return Err(ReadErr::Reply(err_reply(
                400,
                "Bad Request",
                "truncated_body",
            )));
        }
        body.extend_from_slice(&chunk[..read_len]);
    }
    Ok(Some(ParsedRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn read_head_bytes(
    stream: &mut TcpStream,
    deadline: Instant,
) -> Result<Option<(Vec<u8>, usize)>, ReadErr> {
    let head_cap = MAX_HEADER_BYTES + 4;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 4096];
    let mut scan_from = 0_usize;
    loop {
        if let Some(rel) = buf[scan_from..]
            .windows(4)
            .position(|win| win == b"\r\n\r\n")
        {
            return Ok(Some((buf, scan_from + rel)));
        }
        let remaining = head_cap.saturating_sub(buf.len());
        if remaining == 0 {
            return Err(ReadErr::Reply(err_reply(
                431,
                "Request Header Fields Too Large",
                "headers_too_large",
            )));
        }
        let want = remaining.min(chunk.len());
        let read_len = read_with_deadline(stream, &mut chunk[..want], deadline)?;
        if read_len == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(ReadErr::Reply(err_reply(
                    400,
                    "Bad Request",
                    "incomplete_request",
                )))
            };
        }
        scan_from = buf.len().saturating_sub(3);
        buf.extend_from_slice(&chunk[..read_len]);
    }
}

fn is_http_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn parse_request_line(line: &str) -> Result<(String, String), HttpReply> {
    let bad = || err_reply(400, "Bad Request", "malformed_request");
    if line.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
        return Err(bad());
    }
    let parts: Vec<&str> = line.split(' ').collect();
    let [method, path, version] = parts.as_slice() else {
        return Err(bad());
    };
    let valid_method = !method.is_empty() && method.bytes().all(is_http_tchar);
    let valid_version = matches!(*version, "HTTP/1.0" | "HTTP/1.1");
    if !valid_method || path.is_empty() || !valid_version {
        return Err(bad());
    }
    Ok(((*method).to_string(), (*path).to_string()))
}

type ParsedHead = (String, String, Vec<(String, String)>, usize);

fn parse_http_head(raw: &[u8]) -> Result<ParsedHead, HttpReply> {
    let bad = || err_reply(400, "Bad Request", "malformed_request");
    let text = std::str::from_utf8(raw).map_err(|_| bad())?;
    let mut lines = text.split("\r\n");
    let request_line = lines.next().ok_or_else(bad)?;
    let (method, path) = parse_request_line(request_line)?;
    let mut headers = Vec::new();
    let mut content_len: Option<usize> = None;
    for line in lines {
        if line
            .bytes()
            .any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f)
        {
            return Err(bad());
        }
        let (name, raw_value) = line.split_once(':').ok_or_else(bad)?;
        if name.is_empty() || !name.bytes().all(is_http_tchar) {
            return Err(bad());
        }
        let key = name.to_ascii_lowercase();
        let value = raw_value.trim_matches([' ', '\t']);
        if key == "transfer-encoding" {
            return Err(err_reply(
                400,
                "Bad Request",
                "transfer_encoding_unsupported",
            ));
        }
        if key == "content-length" {
            content_len = Some(parse_content_length_value(content_len, value)?);
        }
        headers.push((key, value.to_string()));
    }
    Ok((method, path, headers, content_len.unwrap_or(0)))
}

fn parse_content_length_value(existing: Option<usize>, value: &str) -> Result<usize, HttpReply> {
    if existing.is_some() || value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(err_reply(400, "Bad Request", "invalid_content_length"));
    }
    let parsed = value.parse::<usize>().unwrap_or(usize::MAX);
    if parsed > MAX_A2A_REQUEST_BYTES {
        return Err(err_reply(413, "Payload Too Large", "payload_too_large"));
    }
    Ok(parsed)
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
