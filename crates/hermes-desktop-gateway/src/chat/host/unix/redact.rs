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

fn unclosed_quoted_secret(buf: &[u8]) -> Option<(usize, usize, u8)> {
    let mut open: Option<(usize, usize, u8)> = None;
    let mut escaped = false;
    for (idx, &b) in buf.iter().enumerate() {
        if let Some((_, _, q)) = open {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q {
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

fn unresolved_start(buf: &[u8]) -> Option<usize> {
    match (
        unclosed_pem_start(buf),
        unclosed_quoted_secret(buf).map(|(start, _, _)| start),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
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

fn is_unsafe_ws(buf: &[u8], pos: usize) -> bool {
    let left = buf[..pos].trim_ascii_end();
    let right = buf[pos + 1..].trim_ascii_start();
    let unsafe_left = left
        .last()
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\'') || b.is_ascii_digit())
        || ends_with_prefix_word(left);
    let unsafe_right = right
        .first()
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\'') || b.is_ascii_digit());
    unsafe_left || unsafe_right
}

fn safe_ws_cut(pending: &[u8], safe_end: usize, allow_non_nl: bool) -> Option<usize> {
    if let Some(pos) = pending[..safe_end]
        .iter()
        .enumerate()
        .rev()
        .find(|&(pos, &b)| b == b'\n' && !is_unsafe_ws(pending, pos))
        .map(|(pos, _)| pos + 1)
    {
        return Some(pos);
    }
    if !allow_non_nl {
        return None;
    }
    pending[..safe_end]
        .iter()
        .enumerate()
        .rev()
        .find(|&(pos, b)| b.is_ascii_whitespace() && !is_unsafe_ws(pending, pos))
        .map(|(pos, _)| pos + 1)
}

fn truncation_cut(pending: &[u8], safe_end: usize) -> usize {
    if safe_end == 0 {
        return 0;
    }
    if let Some(pos) = safe_ws_cut(pending, safe_end, true) {
        return pos;
    }
    let has_unsafe = pending[..safe_end]
        .iter()
        .enumerate()
        .any(|(pos, b)| b.is_ascii_whitespace() && is_unsafe_ws(pending, pos));
    if has_unsafe {
        return 0;
    }
    utf8_floor(pending, safe_end)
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
        if let Some(end) = pem_close_end(&self.pending) {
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
        let pem =
            unclosed_pem_start(&self.pending).filter(|&s| is_private_key_pem(&self.pending[s..]));
        let quoted = unclosed_quoted_secret(&self.pending);
        if let Some(pem_start) = pem.filter(|&p| quoted.is_none_or(|(k, _, _)| p <= k)) {
            if pem_start > 0 {
                self.emit_prefix(pem_start);
            }
            self.out.push_str("[REDACTED PRIVATE KEY]");
            self.state = CaptureState::InPem;
            return self.step_in_pem();
        }
        if let Some((key_start, mut open_quote, q)) = quoted {
            if key_start > 0 {
                self.emit_prefix(key_start);
                open_quote -= key_start;
            }
            let lead = String::from_utf8_lossy(&self.pending[..=open_quote]);
            self.out.push_str(&lead);
            self.out.push_str("[REDACTED]");
            self.pending.drain(..=open_quote);
            self.state = CaptureState::SuppressQuoted(q);
            self.escaped = false;
            return self.step_suppress_quoted(q);
        }
        let raw = String::from_utf8_lossy(&self.pending);
        let redacted = redact_sensitive_text(raw.as_ref());
        if trailing_token_redacted(raw.as_ref(), redacted.as_ref()) {
            self.out.push_str(&redacted);
            self.pending.clear();
            self.state = CaptureState::SuppressToken;
            return false;
        }
        let cut = utf8_floor(&self.pending, self.pending.len() - REDACT_OVERLAP);
        self.emit_prefix(cut);
        true
    }

    fn step_normal(&mut self) -> bool {
        if self.pending.len() < REDACT_FLUSH_AT {
            return false;
        }
        let force = self.pending.len() >= REDACT_NO_NL_FLUSH_AT;
        let limit = self.pending.len() - REDACT_OVERLAP;
        let safe_end = unresolved_start(&self.pending[..limit]).unwrap_or(limit);
        if let Some(cut) = safe_ws_cut(&self.pending, safe_end, force) {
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
        let chunk = String::from_utf8_lossy(&self.pending[..cut]);
        self.out.push_str(&redact_sensitive_text(chunk));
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
            if !self.pending.is_empty() {
                let tail = String::from_utf8_lossy(&self.pending);
                self.out.push_str(&redact_sensitive_text(tail));
            }
            return self.out;
        }
        let limit = self.pending.len().saturating_sub(REDACT_OVERLAP);
        let safe_end = unresolved_start(&self.pending[..limit]).unwrap_or(limit);
        let cut = truncation_cut(&self.pending, safe_end);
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
