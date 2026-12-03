use hermes_intelligence::redact::redact_sensitive_text;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

/// Bytes read from each of a child's streams; the rest is drained and dropped.
const READ_CAP: usize = 1 << 20;
const REDACT_OVERLAP: usize = 512;
const REDACT_FLUSH_AT: usize = 4096;
const REDACT_NO_NL_FLUSH_AT: usize = 32 * 1024;
const PEM_TAIL: usize = 64;
const PEM_BEGIN: &[u8] = b"-----BEGIN";
const PEM_END: &[u8] = b"-----END";

const UNSAFE_PREFIX_WORDS: &[&[u8]] = &[
    b"bearer", b"basic", b"get", b"post", b"put", b"patch", b"delete", b"head", b"options",
    b"trace", b"connect",
];
const SECRET_KEY_WORDS: &[&[u8]] = &[
    b"api_key",
    b"apikey",
    b"api-key",
    b"token",
    b"secret",
    b"password",
    b"passwd",
    b"pwd",
    b"credential",
    b"auth",
    b"bearer",
    b"key_material",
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

fn pem_close_end(buf: &[u8]) -> Option<usize> {
    let end = buf.windows(PEM_END.len()).position(|w| w == PEM_END)?;
    let after = &buf[end + PEM_END.len()..];
    let line_end = after
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(after.len());
    let dashes = after[..line_end].windows(5).position(|w| w == b"-----")?;
    Some(end + PEM_END.len() + dashes + 5)
}

/// End of the first `-----END[A-Z ]*PRIVATE KEY-----` line, the only close
/// `redact_sensitive_text` accepts for a private key.
fn private_key_close_end(buf: &[u8]) -> Option<usize> {
    let mut pos = 0;
    while let Some(rel) = buf[pos..].windows(PEM_END.len()).position(|w| w == PEM_END) {
        let label = pos + rel + PEM_END.len();
        let close = label
            + buf[label..]
                .iter()
                .take_while(|b| b.is_ascii_uppercase() || **b == b' ')
                .count();
        if buf[label..close].ends_with(b"PRIVATE KEY") && buf[close..].starts_with(b"-----") {
            return Some(close + 5);
        }
        pos = label;
    }
    None
}

/// Private-key PEM blocks as `(start, end)`; an unclosed block runs to the end of `buf` and is
/// the last one.
fn private_key_blocks(buf: &[u8]) -> Vec<(usize, Option<usize>)> {
    let mut blocks = Vec::new();
    let mut pos = 0;
    while let Some(rel) = buf[pos..]
        .windows(PEM_BEGIN.len())
        .position(|w| w == PEM_BEGIN)
    {
        let start = pos + rel;
        if !is_private_key_pem(&buf[start..]) {
            pos = start + PEM_BEGIN.len();
            continue;
        }
        let end = private_key_close_end(&buf[start..]).map(|n| start + n);
        blocks.push((start, end));
        let Some(end) = end else { break };
        pos = end;
    }
    blocks
}

fn open_private_key_start(buf: &[u8]) -> Option<usize> {
    private_key_blocks(buf)
        .last()
        .and_then(|&(s, e)| e.is_none().then_some(s))
}

fn unclosed_pem_start(buf: &[u8]) -> Option<usize> {
    let start = buf.windows(PEM_BEGIN.len()).rposition(|w| w == PEM_BEGIN)?;
    pem_close_end(&buf[start..]).is_none().then_some(start)
}

fn is_private_key_pem(buf: &[u8]) -> bool {
    let head = &buf[..buf.len().min(128)];
    let after = &head[PEM_BEGIN.len().min(head.len())..];
    let line_end = after
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(after.len());
    let line = &after[..line_end];
    !line.windows(5).any(|w| w == b"-----") || line.windows(11).any(|w| w == b"PRIVATE KEY")
}

fn is_secret_key(slice: &[u8]) -> bool {
    SECRET_KEY_WORDS.iter().any(|kw| {
        slice.len() >= kw.len() && slice.windows(kw.len()).any(|w| w.eq_ignore_ascii_case(kw))
    })
}

fn secret_assign_before(buf: &[u8], quote_pos: usize) -> Option<usize> {
    let left = buf[..quote_pos].trim_ascii_end();
    let (&delim, before_delim) = left.split_last()?;
    if !matches!(delim, b'=' | b':') {
        return None;
    }
    let key_part = before_delim.trim_ascii_end();
    if let Some((&b'"', inner)) = key_part.split_last() {
        let open = inner.iter().rposition(|&b| b == b'"')?;
        return (!inner[open + 1..].contains(&b'\n') && is_secret_key(&inner[open + 1..]))
            .then_some(open);
    }
    let start = key_part
        .iter()
        .rposition(|&b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')))
        .map_or(0, |p| p + 1);
    (start < key_part.len() && is_secret_key(&key_part[start..])).then_some(start)
}

fn scan_quoted_secrets(
    buf: &[u8],
    mut completed: Option<&mut Vec<(usize, usize, usize)>>,
) -> Option<(usize, usize, u8)> {
    let mut open: Option<(usize, usize, u8)> = None;
    let mut escaped = false;
    for (idx, &b) in buf.iter().enumerate() {
        if let Some((ks, oq, q)) = open {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
                if let Some(out) = completed.as_deref_mut() {
                    out.push((ks, oq, idx));
                }
                open = None;
            }
        } else if matches!(b, b'"' | b'\'') {
            if let Some(key_start) = secret_assign_before(buf, idx) {
                open = Some((key_start, idx, b));
                escaped = false;
            }
        }
    }
    open
}

fn unclosed_quoted_secret(buf: &[u8]) -> Option<(usize, usize, u8)> {
    scan_quoted_secrets(buf, None)
}

fn unresolved_start(buf: &[u8]) -> Option<usize> {
    match (
        unclosed_pem_start(buf),
        unclosed_quoted_secret(buf).map(|(start, _, _)| start),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

fn protected_spans(buf: &[u8]) -> Vec<(usize, usize)> {
    let mut quoted = Vec::new();
    let unclosed = scan_quoted_secrets(buf, Some(&mut quoted));
    let mut raw: Vec<(usize, usize)> = quoted.into_iter().map(|(ks, _, cq)| (ks, cq + 1)).collect();
    if let Some((ks, _, _)) = unclosed {
        raw.push((ks, buf.len()));
    }
    raw.extend(
        private_key_blocks(buf)
            .into_iter()
            .map(|(s, e)| (s, e.unwrap_or(buf.len()))),
    );
    raw.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    for (s, e) in raw {
        if let Some(last) = merged.last_mut().filter(|last| last.1 >= s) {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    merged
}

fn is_protected_cut(spans: &[(usize, usize)], cut: usize) -> bool {
    let idx = spans.partition_point(|&(s, _)| s < cut);
    idx.checked_sub(1).is_some_and(|i| cut < spans[i].1)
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
    let mut cut = utf8_floor(pending, safe_end);
    if let Some(&(s, _)) = spans.iter().find(|&&(s, e)| s < cut && cut < e) {
        cut = s;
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
        // Every emit below stops before an unclosed private key or quoted value.
        if let Some(pem_start) = pem.filter(|&p| quoted.is_none_or(|(_, oq, _)| p < oq)) {
            self.emit_prefix(pem_start);
            self.out.push_str("[REDACTED PRIVATE KEY]");
            self.state = CaptureState::InPem;
            return self.step_in_pem();
        }
        if let Some((_, open_quote, q)) = quoted {
            self.emit_prefix(open_quote);
            self.out.push(q as char);
            self.out.push_str("[REDACTED]");
            self.pending.drain(..1);
            self.state = CaptureState::SuppressQuoted(q);
            self.escaped = false;
            return self.step_suppress_quoted(q);
        }
        let raw = String::from_utf8_lossy(&self.pending);
        let redacted = redact_chunk(&self.pending);
        if trailing_token_redacted(raw.as_ref(), &redacted) {
            self.out.push_str(&redacted);
            self.pending.clear();
            self.state = CaptureState::SuppressToken;
            return false;
        }
        // Every span here is closed, so emitting a whole span that starts the buffer is safe.
        let mut cut = utf8_floor(&self.pending, self.pending.len() - REDACT_OVERLAP);
        let spans = protected_spans(&self.pending);
        if let Some(&(s, e)) = spans.iter().find(|&&(s, e)| s < cut && cut < e) {
            cut = if s > 0 { s } else { e };
        }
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
            let open_key = open_private_key_start(&self.pending);
            self.out.push_str(&redact_chunk(
                &self.pending[..open_key.unwrap_or(self.pending.len())],
            ));
            if open_key.is_some() {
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
