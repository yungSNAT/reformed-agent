use hermes_intelligence::redact::redact_sensitive_text;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

mod spans;

use spans::{
    clamp_to_span, closed_spans, is_protected_cut, open_private_key_start, private_key_close_end,
    protected_spans, scan_quoted_secrets, unclosed_quoted_secret, unresolved_start,
};

/// Bytes read from each of a child's streams; the rest is drained and dropped.
const READ_CAP: usize = 1 << 20;
const REDACT_OVERLAP: usize = 512;
const REDACT_FLUSH_AT: usize = 4096;
const REDACT_NO_NL_FLUSH_AT: usize = 32 * 1024;
const PEM_TAIL: usize = 64;

const UNSAFE_PREFIX_WORDS: &[&[u8]] = &[
    b"bearer", b"basic", b"get", b"post", b"put", b"patch", b"delete", b"head", b"options",
    b"trace", b"connect",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureState {
    Normal,
    InPem,
    SuppressQuoted(u8),
    SuppressToken,
}

pub(super) fn utf8_floor(bytes: &[u8], mut limit: usize) -> usize {
    debug_assert!(limit < bytes.len());
    let min = limit.saturating_sub(3);
    while limit > min && (bytes[limit] & 0b1100_0000) == 0b1000_0000 {
        limit -= 1;
    }
    limit
}

fn ends_with_prefix_word(left: &[u8]) -> bool {
    let start = left
        .iter()
        .rposition(|b| !b.is_ascii_alphanumeric())
        .map_or(0, |i| i + 1);
    UNSAFE_PREFIX_WORDS
        .iter()
        .any(|kw| left[start..].eq_ignore_ascii_case(kw))
}

fn is_unsafe_ws_run(left: &[u8], right: &[u8]) -> bool {
    let unsafe_left = left
        .last()
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\'') || b.is_ascii_digit())
        || ends_with_prefix_word(left);
    let unsafe_right = right
        .first()
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\'') || b.is_ascii_digit());
    unsafe_left || unsafe_right
}

fn next_ws_run_back(pending: &[u8], i: &mut usize) -> Option<(usize, usize, usize)> {
    while *i > 0 {
        if !pending[*i - 1].is_ascii_whitespace() {
            *i -= 1;
            continue;
        }
        let run_end_safe = *i;
        while *i > 0 && pending[*i - 1].is_ascii_whitespace() {
            *i -= 1;
        }
        let run_start = *i;
        let full_end = run_end_safe
            + pending[run_end_safe..]
                .iter()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
        return Some((run_start, run_end_safe, full_end));
    }
    None
}

fn scan_safe_ws(
    pending: &[u8],
    safe_end: usize,
    nl_only: bool,
    spans: &[(usize, usize)],
) -> Option<usize> {
    let mut i = safe_end;
    while let Some((run_start, run_end_safe, full_end)) = next_ws_run_back(pending, &mut i) {
        if is_unsafe_ws_run(&pending[..run_start], &pending[full_end..]) {
            continue;
        }
        let cut = if nl_only {
            let Some(rel) = pending[run_start..run_end_safe]
                .iter()
                .rposition(|&b| b == b'\n')
            else {
                continue;
            };
            run_start + rel + 1
        } else {
            run_end_safe
        };
        if !is_protected_cut(spans, cut) {
            return Some(cut);
        }
    }
    None
}

fn safe_ws_cut(
    pending: &[u8],
    safe_end: usize,
    allow_non_nl: bool,
    spans: &[(usize, usize)],
) -> Option<usize> {
    scan_safe_ws(pending, safe_end, true, spans).or_else(|| {
        allow_non_nl
            .then(|| scan_safe_ws(pending, safe_end, false, spans))
            .flatten()
    })
}

fn has_unsafe_ws(pending: &[u8], safe_end: usize) -> bool {
    let mut i = safe_end;
    while let Some((run_start, _, full_end)) = next_ws_run_back(pending, &mut i) {
        if is_unsafe_ws_run(&pending[..run_start], &pending[full_end..]) {
            return true;
        }
    }
    false
}

fn truncation_cut(pending: &[u8], safe_end: usize, spans: &[(usize, usize)]) -> usize {
    if safe_end == 0 {
        return 0;
    }
    if let Some(pos) = safe_ws_cut(pending, safe_end, true, spans) {
        return pos;
    }
    if has_unsafe_ws(pending, safe_end) {
        return 0;
    }
    clamp_to_span(spans, utf8_floor(pending, safe_end))
}

/// Forced-flush cut once every span in `spans` is closed, so emitting a whole span that starts
/// the buffer is safe.
fn forced_cut(pending: &[u8], spans: &[(usize, usize)]) -> usize {
    let mut cut = utf8_floor(pending, pending.len() - REDACT_OVERLAP);
    if let Some(&(s, e)) = spans.iter().find(|&&(s, e)| s < cut && cut < e) {
        cut = if s > 0 { s } else { e };
    }
    cut
}

fn redact_chunk(bytes: &[u8]) -> String {
    let mut completed = Vec::new();
    scan_quoted_secrets(bytes, Some(&mut completed));
    let mut out = String::new();
    let mut cursor = 0;
    for (_, oq, cq) in completed {
        let inner = &bytes[oq + 1..cq];
        if !inner.iter().any(|b| b.is_ascii_whitespace() || *b == b'\\') {
            continue;
        }
        // The key can be an earlier span's value, so it goes through the redactor too. Each
        // opening quote follows the previous closing quote, so `cursor <= oq`.
        out.push_str(&redact_sensitive_text(String::from_utf8_lossy(
            &bytes[cursor..oq],
        )));
        out.push(bytes[oq] as char);
        out.push_str("[REDACTED]");
        out.push(bytes[cq] as char);
        cursor = cq + 1;
    }
    if cursor < bytes.len() {
        out.push_str(&redact_sensitive_text(String::from_utf8_lossy(
            &bytes[cursor..],
        )));
    }
    out
}

/// Bounded streaming redactor keeping parser state and an overlap window so credentials across
/// chunk, 32 KiB flush, cap or drain boundaries never leak unredacted.
pub(super) struct RedactedCapture {
    out: String,
    pending: Vec<u8>,
    raw_len: usize,
    cap: usize,
    state: CaptureState,
    escaped: bool,
}

fn trailing_token_redacted(raw: &str, redacted: &str) -> bool {
    let raw_tail = raw
        .rfind(|c: char| c.is_ascii_whitespace())
        .map_or(0, |i| i + 1);
    let red_tail = redacted
        .rfind(|c: char| c.is_ascii_whitespace())
        .map_or(0, |i| i + 1);
    raw_tail < raw.len() && raw[raw_tail..] != redacted[red_tail..]
}

impl RedactedCapture {
    pub(super) fn new() -> Self {
        Self::with_cap(READ_CAP)
    }

    pub(super) fn with_cap(cap: usize) -> Self {
        Self {
            out: String::new(),
            pending: Vec::new(),
            raw_len: 0,
            cap,
            state: CaptureState::Normal,
            escaped: false,
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> bool {
        if self.raw_len >= self.cap {
            return true;
        }
        let room = (self.cap - self.raw_len).min(bytes.len());
        self.raw_len += room;
        self.pending.extend_from_slice(&bytes[..room]);
        self.flush_ready();
        room < bytes.len()
    }

    fn step_in_pem(&mut self) -> bool {
        if let Some(end) = private_key_close_end(&self.pending) {
            self.pending.drain(..end);
            self.state = CaptureState::Normal;
            return true;
        }
        if self.pending.len() > PEM_TAIL {
            let drop = self.pending.len() - PEM_TAIL;
            self.pending.drain(..drop);
        }
        false
    }

    fn step_suppress_quoted(&mut self, q: u8) -> bool {
        for (idx, &b) in self.pending.iter().enumerate() {
            if self.escaped {
                self.escaped = false;
            } else if b == b'\\' {
                self.escaped = true;
            } else if b == q {
                self.out.push(q as char);
                self.pending.drain(..=idx);
                self.state = CaptureState::Normal;
                self.escaped = false;
                return true;
            }
        }
        self.pending.clear();
        false
    }

    fn step_suppress_token(&mut self) -> bool {
        if let Some(pos) = self.pending.iter().position(u8::is_ascii_whitespace) {
            self.pending.drain(..pos);
            self.state = CaptureState::Normal;
            return true;
        }
        self.pending.clear();
        false
    }

    fn force_flush_normal(&mut self) -> bool {
        let pem = open_private_key_start(&self.pending);
        let quoted = unclosed_quoted_secret(&self.pending);
        let spans = closed_spans(&self.pending);
        // Every emit below stops before an unclosed private key or quoted value, and before the
        // start of any closed quoted value or private key around it.
        if let Some(pem_start) = pem.filter(|&p| quoted.is_none_or(|(_, oq, _)| p < oq)) {
            self.emit_prefix(clamp_to_span(&spans, pem_start));
            self.out.push_str("[REDACTED PRIVATE KEY]");
            self.state = CaptureState::InPem;
            return self.step_in_pem();
        }
        if let Some((_, open_quote, q)) = quoted {
            let cut = clamp_to_span(&spans, open_quote);
            self.emit_prefix(cut);
            self.out.push(q as char);
            self.out.push_str("[REDACTED]");
            self.pending.drain(..=open_quote - cut);
            self.state = CaptureState::SuppressQuoted(q);
            self.escaped = false;
            return self.step_suppress_quoted(q);
        }
        // A trailing token inside a closed span that ends the buffer is a whole value, so the next
        // chunk's text stays.
        let tail = self
            .pending
            .iter()
            .rposition(u8::is_ascii_whitespace)
            .map_or(0, |i| i + 1);
        let ends_span = spans
            .last()
            .is_some_and(|&(s, e)| s <= tail && e == self.pending.len());
        let raw = String::from_utf8_lossy(&self.pending);
        let redacted = redact_chunk(&self.pending);
        if !ends_span && trailing_token_redacted(raw.as_ref(), &redacted) {
            self.out.push_str(&redacted);
            self.pending.clear();
            self.state = CaptureState::SuppressToken;
            return false;
        }
        let cut = forced_cut(&self.pending, &spans);
        self.emit_prefix(cut);
        true
    }

    fn step_normal(&mut self) -> bool {
        if self.pending.len() < REDACT_FLUSH_AT {
            return false;
        }
        let force = self.pending.len() >= REDACT_NO_NL_FLUSH_AT;
        let limit = self.pending.len() - REDACT_OVERLAP;
        let spans = protected_spans(&self.pending);
        let safe_end = unresolved_start(&self.pending[..limit]).unwrap_or(limit);
        if let Some(cut) = safe_ws_cut(&self.pending, safe_end, force, &spans) {
            self.emit_prefix(cut);
            return true;
        }
        force && self.force_flush_normal()
    }

    fn flush_ready(&mut self) {
        while match self.state {
            CaptureState::Normal => self.step_normal(),
            CaptureState::InPem => self.step_in_pem(),
            CaptureState::SuppressQuoted(q) => self.step_suppress_quoted(q),
            CaptureState::SuppressToken => self.step_suppress_token(),
        } {}
    }

    fn emit_prefix(&mut self, cut: usize) {
        self.out.push_str(&redact_chunk(&self.pending[..cut]));
        self.pending.drain(..cut);
    }

    pub(super) fn finish(mut self, truncated: bool) -> String {
        if self.state != CaptureState::Normal {
            self.pending.clear();
            if truncated {
                self.out.push_str("\n[output truncated]");
            }
            return self.out;
        }
        if !truncated {
            // Emit up to an unclosed private key or quoted value, or the start of a closed span
            // around it, then only its marker.
            let len = self.pending.len();
            let key = open_private_key_start(&self.pending).unwrap_or(len);
            let quoted = unclosed_quoted_secret(&self.pending).filter(|&(_, oq, _)| oq < key);
            let first = quoted.map_or(key, |(_, oq, _)| oq);
            let cut = clamp_to_span(&closed_spans(&self.pending), first);
            self.out.push_str(&redact_chunk(&self.pending[..cut]));
            if let Some((_, _, q)) = quoted {
                self.out.push(q as char);
                self.out.push_str("[REDACTED]");
            } else if key < len {
                self.out.push_str("[REDACTED PRIVATE KEY]");
            }
            return self.out;
        }
        let limit = self.pending.len().saturating_sub(REDACT_OVERLAP);
        let spans = protected_spans(&self.pending);
        let safe_end = unresolved_start(&self.pending[..limit]).unwrap_or(limit);
        let cut = truncation_cut(&self.pending, safe_end, &spans);
        if cut > 0 {
            self.emit_prefix(cut);
        }
        self.pending.clear();
        self.out.push_str("\n[output truncated]");
        self.out
    }
}

/// Up to [`READ_CAP`] bytes of `stream`, streamed through [`RedactedCapture`] until EOF or
/// `stop`'s sender is dropped.
pub(super) async fn read_capped(
    stream: Option<impl AsyncRead + Unpin>,
    mut stop: watch::Receiver<()>,
) -> String {
    let Some(mut stream) = stream else {
        return String::new();
    };
    let mut capture = RedactedCapture::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => {
                truncated = true;
                break;
            }
            read = stream.read(&mut buf) => match read {
                Ok(0) => break,
                Err(_) => {
                    truncated = true;
                    break;
                }
                Ok(read) => {
                    if capture.push(&buf[..read]) {
                        truncated = true;
                    }
                }
            },
        }
    }
    capture.finish(truncated)
}
