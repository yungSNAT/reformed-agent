// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use serde_json::Value;

use super::enforce_message_size;
use super::http::map_bounded_rpc_body;
use crate::http_security::read_bounded_body;
use crate::McpError;

fn check_sse_response_deadline(deadline: tokio::time::Instant) -> Result<(), McpError> {
    if tokio::time::Instant::now() >= deadline {
        return Err(McpError::ConnectionError(
            "HTTP response timed out".to_string(),
        ));
    }
    Ok(())
}

pub(crate) async fn read_http_sse_post_body(
    response: &mut reqwest::Response,
    is_sse: bool,
    max_message_bytes: usize,
    deadline: tokio::time::Instant,
) -> Result<Vec<u8>, McpError> {
    if !is_sse {
        return map_bounded_rpc_body(
            read_bounded_body(response, max_message_bytes, deadline).await,
        );
    }
    let mut bytes = Vec::new();
    let mut finder = SseResponseFinder::default();
    loop {
        check_sse_response_deadline(deadline)?;
        let chunk = tokio::time::timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| McpError::ConnectionError("HTTP response timed out".to_string()))?
            .map_err(|e| McpError::ConnectionError(format!("Failed to read response: {}", e)))?;
        check_sse_response_deadline(deadline)?;
        let Some(chunk) = chunk else {
            return Ok(bytes);
        };
        let remaining = max_message_bytes.saturating_sub(bytes.len());
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        if let Some(end) = finder.find(&bytes)? {
            bytes.truncate(end);
            enforce_message_size(bytes.len(), max_message_bytes)?;
            return Ok(bytes);
        }
        enforce_message_size(
            bytes
                .len()
                .saturating_add(chunk.len().saturating_sub(remaining)),
            max_message_bytes,
        )?;
    }
}

/// Finds, as an SSE reply's bytes arrive, the end of the first event that
/// holds a JSON-RPC response. Each byte is looked at once and each complete
/// event decoded once. A line ends in CRLF, LF or CR; the LF of a CRLF split
/// across chunks is not taken for another line end.
#[derive(Default)]
pub(super) struct SseResponseFinder {
    /// The next byte to look at.
    pos: usize,
    /// Where the current line starts.
    line_start: usize,
    /// The last byte looked at was a CR.
    after_cr: bool,
    /// Where the event after the last complete one starts.
    event_start: usize,
}

impl SseResponseFinder {
    /// The end of the response's event, once `body` (which only grows
    /// between calls) holds it in full.
    pub(super) fn find(&mut self, body: &[u8]) -> Result<Option<usize>, McpError> {
        while let Some(event) = self.next_event(body) {
            let end = event.end;
            let event = std::str::from_utf8(&body[event]).map_err(|e| McpError::Protocol {
                code: -32700,
                message: format!("Invalid UTF-8 in response: {}", e),
            })?;
            if http_reply_messages(event, true)?.iter().any(is_response) {
                return Ok(Some(end));
            }
        }
        Ok(None)
    }

    /// The bytes of the next complete event, once `body` (which only grows
    /// between calls, but for what `consume` removes) holds it.
    pub(super) fn next_event(&mut self, body: &[u8]) -> Option<std::ops::Range<usize>> {
        while self.pos < body.len() {
            let byte = body[self.pos];
            self.pos = self.pos.saturating_add(1);
            if std::mem::take(&mut self.after_cr) && byte == b'\n' {
                self.line_start = self.pos;
                continue;
            }
            if byte != b'\r' && byte != b'\n' {
                continue;
            }
            self.after_cr = byte == b'\r';
            let blank = self.pos - 1 == self.line_start;
            self.line_start = self.pos;
            if blank {
                let start = std::mem::replace(&mut self.event_start, self.pos);
                return Some(start..self.pos);
            }
        }
        None
    }

    /// The caller removed the first `n` bytes, all of them already taken
    /// as events, from the body.
    pub(super) fn consume(&mut self, n: usize) {
        self.pos -= n;
        self.line_start -= n;
        self.event_start -= n;
    }
}

/// Whether a Content-Type value names an event stream, whatever the case
/// of its media type and whatever parameters follow it.
pub(super) fn is_event_stream(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/event-stream"))
}

/// The name (`message` by default) and data of one SSE event, or `None`
/// for an event with no data, such as a comment or the empty event that a
/// server may send first so that its client can reconnect.
pub(super) fn sse_event_fields(event: &str) -> Option<(String, String)> {
    let event = event.replace("\r\n", "\n").replace('\r', "\n");
    let mut name = None;
    let mut data: Vec<&str> = Vec::new();
    for line in event.split('\n') {
        let field = |prefix: &str| {
            line.strip_prefix(prefix)
                .map(|value| value.strip_prefix(' ').unwrap_or(value))
        };
        if let Some(value) = field("event:") {
            name = Some(value.to_string());
        } else if let Some(value) = field("data:") {
            data.push(value);
        }
    }
    let data = data.join("\n");
    if data.trim().is_empty() {
        return None;
    }
    Some((name.unwrap_or_else(|| "message".to_string()), data))
}

/// Whether `message` is a JSON-RPC response (a result or error for an id).
fn is_response(message: &Value) -> bool {
    message.get("id").is_some() && message.get("method").is_none()
}

/// The JSON-RPC messages in a POST reply: each SSE event's data, or the JSON
/// body. Either holds an object, or an array of them.
pub(super) fn http_reply_messages(body: &str, is_sse: bool) -> Result<Vec<Value>, McpError> {
    let parse = |json: &str| match serde_json::from_str(json) {
        Ok(Value::Array(items)) => Ok(items),
        Ok(value) => Ok(vec![value]),
        Err(e) => Err(McpError::Protocol {
            code: -32700,
            message: format!("Invalid JSON response: {}", e),
        }),
    };
    if !is_sse {
        return parse(body);
    }
    let body = body.replace("\r\n", "\n").replace('\r', "\n");
    let mut messages = Vec::new();
    for (_, data) in body.split("\n\n").filter_map(sse_event_fields) {
        messages.extend(parse(&data)?);
    }
    Ok(messages)
}
