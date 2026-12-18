//! Bounded display preparation and cursor paging for legacy `session.resume` history.
//!
//! Keeps resumed session frames within WebSocket budgets by:
//! 1. Replacing oversized inline `data:image/<subtype>;base64,<payload>` URLs in both raw
//!    text/Markdown and structured content blocks with compact descriptive placeholders.
//! 2. Eliminating redundant `content` -> `text` duplication on legacy resume rows (every
//!    verified legacy client reads `text`, and desktop history parsing falls back from
//!    `content` to `text`).
//! 3. Applying optional `limit` and `before` cursor slicing clamped to a bounded page size.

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
const MAX_JSON_DEPTH: usize = 16;

/// Optional cursor paging request parsed from `session.resume` RPC parameters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct HistoryPageRequest {
    /// Maximum messages to return in this page (clamped to the safe page cap).
    pub(super) limit: Option<usize>,
    /// Exclusive upper-bound message index (0-based) for walking older history.
    pub(super) before: Option<usize>,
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
    Ok(HistoryPageRequest {
        limit: parse_optional_usize(params, "limit")?,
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

/// Slices chronological `rows` according to `request`, clamped to `max_page_size`.
#[must_use]
pub(super) fn paginate_history(
    mut rows: Vec<Value>,
    request: HistoryPageRequest,
    max_page_size: usize,
) -> HistoryPage {
    let total_messages = rows.len();
    let page_limit = request.limit.unwrap_or(max_page_size).min(max_page_size);
    let end = request
        .before
        .map_or(total_messages, |cursor| cursor.min(total_messages));
    let start = end.saturating_sub(page_limit);
    let messages = rows.drain(start..end).collect();
    let has_more = start > 0;
    HistoryPage {
        messages,
        total_messages,
        has_more,
        next_before: has_more.then_some(start),
    }
}

/// Paginates and bounds a session's saved rows with default display limits.
#[must_use]
pub(super) fn build_resume_page(rows: Vec<Value>, request: HistoryPageRequest) -> HistoryPage {
    build_resume_page_with_limits(
        rows,
        request,
        MAX_HISTORY_PAGE_SIZE,
        DEFAULT_MAX_INLINE_IMAGE_BYTES,
    )
}

/// Paginates `rows` first so only messages in the returned page incur display bounding.
#[must_use]
pub(super) fn build_resume_page_with_limits(
    rows: Vec<Value>,
    request: HistoryPageRequest,
    max_page_size: usize,
    max_inline_image_bytes: usize,
) -> HistoryPage {
    let mut page = paginate_history(rows, request, max_page_size);
    for row in &mut page.messages {
        let taken = mem::take(row);
        *row = prepare_resume_message(taken, max_inline_image_bytes);
    }
    page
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

/// Bounds inline image payloads in `row` and moves string `content` to `text` without
/// duplicating the body across both fields.
#[must_use]
pub(super) fn prepare_resume_message(mut row: Value, max_inline_image_bytes: usize) -> Value {
    let Some(map) = row.as_object_mut() else {
        bound_content_value(&mut row, max_inline_image_bytes);
        return row;
    };
    if let Some(mut content) = map.remove("content") {
        bound_content_value(&mut content, max_inline_image_bytes);
        let key = if content.is_string() {
            "text"
        } else {
            "content"
        };
        map.insert(key.to_owned(), content);
    } else if let Some(text) = map.get_mut("text") {
        bound_content_value(text, max_inline_image_bytes);
    }
    row
}

/// Replaces oversized inline `data:image/...;base64,...` strings anywhere inside a JSON
/// content value (raw text strings and structured content blocks such as `image_url.url`).
pub(super) fn bound_content_value(value: &mut Value, max_inline_image_bytes: usize) {
    bound_content_value_depth(value, max_inline_image_bytes, MAX_JSON_DEPTH);
}

fn bound_content_value_depth(value: &mut Value, max_inline_image_bytes: usize, depth: usize) {
    if depth == 0 {
        return;
    }
    match value {
        Value::String(text) => {
            if let Cow::Owned(bounded) = bound_inline_images_in_text(text, max_inline_image_bytes) {
                *text = bounded;
            }
        }
        Value::Array(items) => {
            for item in items {
                bound_content_value_depth(item, max_inline_image_bytes, depth - 1);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                bound_content_value_depth(item, max_inline_image_bytes, depth - 1);
            }
        }
        _ => {}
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
    let mut scan = 0usize;
    while let Some(url_start) = find_data_image_prefix(bytes, scan) {
        let Some(found) = parse_inline_image_at(input, url_start) else {
            scan = url_start + DATA_IMAGE_PREFIX.len();
            continue;
        };
        if found.payload.len() <= max_inline_image_bytes {
            scan = found.end;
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
        scan = replace_end;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[cursor..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

fn find_data_image_prefix(bytes: &[u8], from: usize) -> Option<usize> {
    let prefix = DATA_IMAGE_PREFIX.as_bytes();
    let last_start = bytes.len().checked_sub(prefix.len())?;
    let mut idx = from;
    while idx <= last_start {
        if bytes[idx].eq_ignore_ascii_case(&b'd')
            && bytes[idx..idx + prefix.len()].eq_ignore_ascii_case(prefix)
        {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn parse_inline_image_at(input: &str, start: usize) -> Option<InlineImageMatch<'_>> {
    let bytes = input.as_bytes();
    let subtype_start = start + DATA_IMAGE_PREFIX.len();
    let subtype_end = scan_while(bytes, subtype_start, is_subtype_byte);
    let subtype_len = subtype_end - subtype_start;
    if subtype_len == 0 || subtype_len > MAX_IMAGE_SUBTYPE_LEN {
        return None;
    }
    let marker = BASE64_MARKER.as_bytes();
    let marker_end = subtype_end + marker.len();
    let found_marker = bytes.get(subtype_end..marker_end)?;
    if !found_marker.eq_ignore_ascii_case(marker) {
        return None;
    }
    let payload_end = scan_while(bytes, marker_end, is_base64_byte);
    Some(InlineImageMatch {
        subtype: &input[subtype_start..subtype_end],
        payload: &input[marker_end..payload_end],
        end: payload_end,
    })
}

fn scan_while(bytes: &[u8], start: usize, predicate: fn(u8) -> bool) -> usize {
    let mut idx = start;
    while idx < bytes.len() && predicate(bytes[idx]) {
        idx += 1;
    }
    idx
}

fn is_subtype_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'+' | b'_')
}

fn is_base64_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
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
    let unpadded = payload.trim_end_matches('=').len();
    let approx_bytes = unpadded.saturating_mul(3) / 4;
    let approx_kib = approx_bytes.div_ceil(1024).max(1);
    format!("[inline image omitted: image/{normalized}, ~{approx_kib} KiB]")
}
