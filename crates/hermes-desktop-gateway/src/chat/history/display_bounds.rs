// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bounded display and cursor paging for `session.resume` history.
//!
//! Keeps resumed session frames within WebSocket budgets by:
//! 1. Replacing each oversized inline `data:image/<subtype>;base64,<payload>` URL in a saved
//!    row's string `content` (raw text or Markdown) with a short notice, on both wires.
//! 2. Paging the legacy reply with optional `limit` and `before`, a page holding at most
//!    [`MAX_HISTORY_PAGE_SIZE`] messages. A request with neither gets every message.

use std::borrow::Cow;
use std::mem;

use serde_json::{json, Map, Value};

use super::{RpcError, INVALID_PARAMS};

/// Default maximum encoded base64 payload size (4 KiB) kept verbatim in resumed display text.
pub(super) const DEFAULT_MAX_INLINE_IMAGE_BYTES: usize = 4 * 1024;
/// Maximum number of messages returned by a single `session.resume` history page.
pub(super) const MAX_HISTORY_PAGE_SIZE: usize = 1000;

const DATA_IMAGE_PREFIX: &str = "data:image/";
const BASE64_MARKER: &str = ";base64,";
const MAX_IMAGE_SUBTYPE_LEN: usize = 64;

/// Optional cursor paging request parsed from `session.resume` RPC parameters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct HistoryPageRequest {
    /// Maximum messages to return in this page (clamped to the safe page cap).
    pub(super) limit: Option<usize>,
    /// Exclusive upper-bound message index (0-based) for walking older history.
    pub(super) before: Option<usize>,
}

impl HistoryPageRequest {
    pub(super) fn end(self, total_messages: usize) -> Result<usize, RpcError> {
        let end = self.before.unwrap_or(total_messages);
        if end > total_messages {
            return Err((
                INVALID_PARAMS,
                format!("before must be at most {total_messages}"),
            ));
        }
        Ok(end)
    }
}

/// Deterministic page slice returned for a session history request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryPage {
    /// Chronological (oldest-first) messages in the selected page.
    pub(super) messages: Vec<Value>,
    /// Total message count across the entire session history.
    pub(super) total_messages: usize,
    /// Whether older messages remain before the first message of this page.
    pub(super) has_more: bool,
    /// Cursor to pass as `before` to fetch the next older page, or `None` at history start.
    pub(super) next_before: Option<usize>,
}

struct InlineImageMatch<'a> {
    subtype: &'a str,
    payload: &'a str,
    end: usize,
}

/// Parses optional `limit` and `before` paging parameters from `session.resume`.
pub(super) fn parse_page_request(
    params: &Map<String, Value>,
) -> Result<HistoryPageRequest, RpcError> {
    let limit = parse_optional_usize(params, "limit")?;
    // An empty page would hand back its own cursor, so a client following it never ends.
    if limit == Some(0) {
        return Err((INVALID_PARAMS, "limit must be a positive integer".into()));
    }
    Ok(HistoryPageRequest {
        limit,
        before: parse_optional_usize(params, "before")?,
    })
}

fn parse_optional_usize(params: &Map<String, Value>, key: &str) -> Result<Option<usize>, RpcError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                (
                    INVALID_PARAMS,
                    format!("{key} must be a non-negative integer"),
                )
            }),
    }
}

/// Slices chronological `rows` according to `request`, a page holding at most `max_page_size`
/// messages. A request with neither `limit` nor `before` gets every row, as before paging
/// existed; a `before` past the last row is refused, as it cannot come from this session.
pub(super) fn paginate_history(
    mut rows: Vec<Value>,
    request: HistoryPageRequest,
    max_page_size: usize,
) -> Result<HistoryPage, RpcError> {
    let total_messages = rows.len();
    let end = request.end(total_messages)?;
    let page_limit = if request == HistoryPageRequest::default() {
        total_messages
    } else {
        request.limit.unwrap_or(max_page_size).min(max_page_size)
    };
    let start = end.saturating_sub(page_limit);
    let messages = rows.drain(start..end).collect();
    let has_more = start > 0;
    Ok(HistoryPage {
        messages,
        total_messages,
        has_more,
        next_before: has_more.then_some(start),
    })
}

/// Paginates and bounds a session's saved rows with default display limits.
pub(super) fn build_resume_page(
    rows: Vec<Value>,
    request: HistoryPageRequest,
) -> Result<HistoryPage, RpcError> {
    build_resume_page_with_limits(
        rows,
        request,
        MAX_HISTORY_PAGE_SIZE,
        DEFAULT_MAX_INLINE_IMAGE_BYTES,
    )
}

/// Paginates `rows` first so only messages in the returned page incur display bounding.
pub(super) fn build_resume_page_with_limits(
    rows: Vec<Value>,
    request: HistoryPageRequest,
    max_page_size: usize,
    max_inline_image_bytes: usize,
) -> Result<HistoryPage, RpcError> {
    let mut page = paginate_history(rows, request, max_page_size)?;
    for row in &mut page.messages {
        let taken = mem::take(row);
        *row = prepare_resume_message(taken, max_inline_image_bytes);
    }
    Ok(page)
}

/// Builds the JSON payload returned by legacy `session.resume`.
#[must_use]
pub(super) fn build_resume_reply(id: &str, page: HistoryPage, info: Value, running: bool) -> Value {
    let status = if running { "working" } else { "idle" };
    json!({
        "session_id": id,
        "resumed": id,
        "message_count": page.messages.len(),
        "total_messages": page.total_messages,
        "has_more": page.has_more,
        "next_before": page.next_before,
        "messages": page.messages,
        "info": info,
        "session_key": id,
        "running": running,
        "status": status,
        "inflight": null,
    })
}

/// Bounds inline images in a saved row's `content` and copies it to `text`, which the terminal
/// UI reads (the desktop reads `content`).
#[must_use]
pub(super) fn prepare_resume_message(mut row: Value, max_inline_image_bytes: usize) -> Value {
    bound_row_content(&mut row, max_inline_image_bytes);
    row["text"] = row["content"].clone();
    row
}

/// Replaces oversized inline `data:image/...;base64,...` URLs in `row`'s `content`, which
/// `Chat::history` always writes as a string.
pub(super) fn bound_row_content(row: &mut Value, max_inline_image_bytes: usize) {
    if let Some(Value::String(text)) = row.get_mut("content") {
        if let Cow::Owned(bounded) = bound_inline_images_in_text(text, max_inline_image_bytes) {
            *text = bounded;
        }
    }
}

/// Replaces oversized inline `data:image/<subtype>;base64,<payload>` URLs in raw text or
/// Markdown (`![...](data:image/...)` or bare `data:image/...`) with compact placeholders.
#[must_use]
pub(super) fn bound_inline_images_in_text(
    input: &str,
    max_inline_image_bytes: usize,
) -> Cow<'_, str> {
    let bytes = input.as_bytes();
    let mut out: Option<String> = None;
    let mut cursor = 0usize;
    let prefix = DATA_IMAGE_PREFIX.as_bytes();
    let mut payload_end = 0;
    for (url_start, window) in bytes.windows(prefix.len()).enumerate() {
        if url_start < payload_end || !window.eq_ignore_ascii_case(prefix) {
            continue;
        }
        let Some(found) = parse_inline_image_at(input, url_start) else {
            continue;
        };
        payload_end = found.end;
        if found.payload.len() <= max_inline_image_bytes {
            continue;
        }
        let (replace_start, replace_end) = markdown_image_span(input, cursor, url_start, found.end);
        let buf = out.get_or_insert_with(|| String::with_capacity(input.len().min(4096)));
        buf.push_str(&input[cursor..replace_start]);
        buf.push_str(&format_omitted_image_placeholder(
            found.subtype,
            found.payload,
        ));
        cursor = replace_end;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn parse_inline_image_at(input: &str, start: usize) -> Option<InlineImageMatch<'_>> {
    let bytes = input.as_bytes();
    let subtype_start = start + DATA_IMAGE_PREFIX.len();
    let subtype_len = bytes[subtype_start..]
        .iter()
        .take_while(|&&byte| is_subtype_byte(byte))
        .count();
    if subtype_len == 0 || subtype_len > MAX_IMAGE_SUBTYPE_LEN {
        return None;
    }
    let subtype_end = subtype_start + subtype_len;
    let marker = BASE64_MARKER.as_bytes();
    let marker_end = subtype_end + marker.len();
    let found_marker = bytes.get(subtype_end..marker_end)?;
    if !found_marker.eq_ignore_ascii_case(marker) {
        return None;
    }
    let payload_end = scan_payload(bytes, marker_end);
    Some(InlineImageMatch {
        subtype: &input[subtype_start..subtype_end],
        payload: &input[marker_end..payload_end],
        end: payload_end,
    })
}

fn is_subtype_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'+' | b'_')
}

/// Count the encoded URL bytes. Padding can be escaped and ends the payload even
/// when a caption starts immediately with another base64 character.
fn scan_payload(bytes: &[u8], start: usize) -> usize {
    let mut rest = &bytes[start..];
    let mut padded = false;
    loop {
        let (padding, tail) = match rest {
            [b'=', tail @ ..] => (true, tail),
            [b'%', high, low, tail @ ..] if high.is_ascii_hexdigit() && low.is_ascii_hexdigit() => {
                (*high == b'3' && low.eq_ignore_ascii_case(&b'd'), tail)
            }
            [byte, tail @ ..]
                if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'-' | b'_') =>
            {
                (false, tail)
            }
            _ => break,
        };
        if padded && !padding {
            break;
        }
        padded = padding;
        rest = tail;
    }
    bytes.len() - rest.len()
}

fn markdown_image_span(
    input: &str,
    cursor: usize,
    url_start: usize,
    url_end: usize,
) -> (usize, usize) {
    let bytes = input.as_bytes();
    if bytes.get(url_end) != Some(&b')') {
        return (url_start, url_end);
    }
    let prefix = &bytes[cursor..url_start];
    let Some(before_close) = prefix.strip_suffix(b"](") else {
        return (url_start, url_end);
    };
    let Some(open_bracket) = before_close
        .iter()
        .rposition(|b| matches!(b, b'[' | b']' | b'\n' | b'\r'))
    else {
        return (url_start, url_end);
    };
    if open_bracket > 0
        && before_close[open_bracket] == b'['
        && before_close[open_bracket - 1] == b'!'
    {
        return (cursor + open_bracket - 1, url_end + 1);
    }
    (url_start, url_end)
}

fn format_omitted_image_placeholder(subtype: &str, payload: &str) -> String {
    let normalized = subtype.to_ascii_lowercase();
    let unpadded = percent_encoding::percent_decode_str(payload)
        .take_while(|&byte| byte != b'=')
        .count();
    let approx_bytes = unpadded.saturating_mul(3) / 4;
    let approx_kib = approx_bytes.div_ceil(1024).max(1);
    format!("[inline image omitted: image/{normalized}, ~{approx_kib} KiB]")
}
