use hermes_intelligence::redact::redact_sensitive_text;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

/// Bytes read from each of a child's streams; the rest is drained and dropped.
const READ_CAP: usize = 1 << 20;
const REDACT_OVERLAP: usize = 512;
const REDACT_FLUSH_AT: usize = 4096;
const REDACT_NO_NL_FLUSH_AT: usize = 32 * 1024;

const UNSAFE_PREFIX_WORDS: &[&[u8]] = &[
    b"bearer", b"basic", b"get", b"post", b"put", b"patch", b"delete", b"head", b"options",
    b"trace", b"connect",
];

pub(super) fn utf8_floor(bytes: &[u8], mut limit: usize) -> usize {
    debug_assert!(limit < bytes.len());
    let min = limit.saturating_sub(3);
    while limit > min && (bytes[limit] & 0b1100_0000) == 0b1000_0000 {
        limit -= 1;
    }
    limit
}

fn unclosed_pem_start(buf: &[u8]) -> Option<usize> {
    let begin = b"-----BEGIN";
    let end = b"-----END";
    let start = buf.windows(begin.len()).rposition(|w| w == begin)?;
    let closed = buf[start..].windows(end.len()).any(|w| w == end);
    (!closed).then_some(start)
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
        .is_some_and(|&b| matches!(b, b'=' | b':' | b'"' | b'\''));
    unsafe_left || unsafe_right
}

fn flush_cut(pending: &[u8], force_no_nl: bool) -> Option<usize> {
    let limit = pending.len() - REDACT_OVERLAP;
    let safe_end = unclosed_pem_start(&pending[..limit]).unwrap_or(limit);
    if let Some(pos) = pending[..safe_end].iter().rposition(|&b| b == b'\n') {
        return Some(pos + 1);
    }
    if !force_no_nl {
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
    if let Some(pos) = pending[..safe_end]
        .iter()
        .rposition(u8::is_ascii_whitespace)
    {
        return pos + 1;
    }
    utf8_floor(pending, safe_end)
}

/// Bounded streaming redactor with an overlap window so credentials across chunk, cap or
/// drain boundaries never leak unredacted.
pub(super) struct RedactedCapture {
    out: String,
    pending: Vec<u8>,
    raw_len: usize,
    cap: usize,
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
        }
    }

    pub(super) fn push(&mut self, bytes: &[u8]) -> bool {
        let room = self.cap.saturating_sub(self.raw_len).min(bytes.len());
        self.raw_len += room;
        self.pending.extend_from_slice(&bytes[..room]);
        self.flush_ready();
        room < bytes.len()
    }

    fn flush_ready(&mut self) {
        while self.pending.len() >= REDACT_FLUSH_AT {
            let force = self.pending.len() >= REDACT_NO_NL_FLUSH_AT;
            if let Some(cut) = flush_cut(&self.pending, force) {
                self.emit_prefix(cut);
                continue;
            }
            if !force {
                break;
            }
            let redacted = redact_sensitive_text(String::from_utf8_lossy(&self.pending));
            self.pending = redacted.into_bytes();
            if self.pending.len() < REDACT_FLUSH_AT {
                break;
            }
            let cut = utf8_floor(&self.pending, self.pending.len() - REDACT_OVERLAP);
            self.emit_prefix(cut);
        }
    }

    fn emit_prefix(&mut self, cut: usize) {
        let chunk = String::from_utf8_lossy(&self.pending[..cut]);
        self.out.push_str(&redact_sensitive_text(chunk));
        self.pending.drain(..cut);
    }

    pub(super) fn finish(mut self, truncated: bool) -> String {
        if !truncated {
            if !self.pending.is_empty() {
                let tail = String::from_utf8_lossy(&self.pending);
                self.out.push_str(&redact_sensitive_text(tail));
            }
            return self.out;
        }
        let limit = self.pending.len().saturating_sub(REDACT_OVERLAP);
        let safe_end = unclosed_pem_start(&self.pending[..limit]).unwrap_or(limit);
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
