use std::collections::hash_map::{Entry, HashMap};

use hermes_intelligence::redact::redact_sensitive_text;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

mod spans;

use spans::{clamp_to_span, closed_spans, private_key_blocks, scan_quoted_secrets};

/// Bytes read from each of a child's streams; the rest is drained and dropped.
const READ_CAP: usize = 1 << 20;

const KEY_MARKER: &[u8] = b"[REDACTED PRIVATE KEY]";

/// Distinct lines the per-line pass checks; each call costs tens of microseconds.
const PER_LINE_BUDGET: usize = 16_384;

const UNCHECKED_REST: &str = "[REDACTED: rest not checked]";

/// `bytes` with each closed private key and quoted secret value replaced by a marker, and an
/// unclosed one replaced from its start, or the start of a closed span around it, to the end.
fn mask_spans(bytes: &[u8]) -> String {
    let (values, open_value) = scan_quoted_secrets(bytes);
    let blocks = private_key_blocks(bytes);
    let spans = closed_spans(&values, &blocks);
    let key = blocks
        .last()
        .and_then(|&(s, e)| e.is_none().then_some(s))
        .unwrap_or(bytes.len());
    let quoted = open_value.filter(|&oq| oq < key);
    let cut = clamp_to_span(&spans, quoted.unwrap_or(key));
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    let mut values = values.iter().peekable();
    for &(start, end, holds_key) in spans.iter().take_while(|span| span.0 < cut) {
        if holds_key {
            out.extend_from_slice(&bytes[cursor..start]);
            out.extend_from_slice(KEY_MARKER);
            cursor = end;
        }
        // Each value lies in the span holding its open quote; one in a key's span goes with it.
        while let Some(&(_, oq, cq)) = values.next_if(|v| v.1 < end) {
            if !holds_key {
                let q = bytes[oq] as char;
                out.extend_from_slice(&bytes[cursor..oq]);
                out.extend_from_slice(format!("{q}[REDACTED]{q}").as_bytes());
                cursor = cq + 1;
            }
        }
    }
    out.extend_from_slice(&bytes[cursor..cut]);
    match quoted {
        Some(oq) => out.extend_from_slice(format!("{}[REDACTED]", bytes[oq] as char).as_bytes()),
        None if key < bytes.len() => out.extend_from_slice(KEY_MARKER),
        None => {}
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Masks quoted secret values and private keys, which the text patterns can miss or split, then
/// redacts each line, since some rules apply only to a single line or to text without an `&`,
/// and then the whole text, so every pattern sees full context. Lines go first so that an empty
/// assignment cannot take the next line's credential as its value. Each single-line rule needs
/// an `=` or `:`, so other lines skip that pass.
fn redact_text(bytes: &[u8]) -> String {
    redact_text_with_budget(bytes, PER_LINE_BUDGET)
}

/// [`redact_text`] with the per-line pass run once per distinct line, for at most `budget`
/// distinct lines. The first line past that and all after it are withheld, since a line's
/// credential can sit on the lines after its key, which a marker in its place would hide.
pub(super) fn redact_text_with_budget(bytes: &[u8], budget: usize) -> String {
    let masked = mask_spans(bytes);
    let mut checked: HashMap<&str, String> = HashMap::new();
    let mut lines = Vec::new();
    for line in masked.split('\n') {
        if !line.contains(['=', ':']) {
            lines.push(line.to_owned());
            continue;
        }
        let room = checked.len() < budget;
        match checked.entry(line) {
            Entry::Occupied(done) => lines.push(done.get().clone()),
            Entry::Vacant(new) if room => {
                lines.push(new.insert(redact_sensitive_text(line)).clone())
            }
            Entry::Vacant(_) => {
                lines.push(UNCHECKED_REST.to_owned());
                break;
            }
        }
    }
    redact_sensitive_text(lines.join("\n"))
}

/// Up to its cap of a child's output, redacted once in [`Self::finish`] so that no pattern
/// depends on how the stream was chunked.
pub(super) struct RedactedCapture {
    raw: Vec<u8>,
    cap: usize,
}

impl RedactedCapture {
    pub(super) fn new() -> Self {
        Self::with_cap(READ_CAP)
    }

    pub(super) fn with_cap(cap: usize) -> Self {
        Self {
            raw: Vec::new(),
            cap,
        }
    }

    /// Keeps `bytes` up to the cap; true when some were dropped.
    pub(super) fn push(&mut self, bytes: &[u8]) -> bool {
        let room = (self.cap - self.raw.len()).min(bytes.len());
        self.raw.extend_from_slice(&bytes[..room]);
        room < bytes.len()
    }

    pub(super) fn finish(mut self, truncated: bool) -> String {
        if truncated {
            // A credential cut off part-way may match no pattern, even one split at whitespace
            // such as a card number, so the partial last line goes.
            let tail = self
                .raw
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i + 1);
            self.raw.truncate(tail);
        }
        let mut out = redact_text(&self.raw);
        if truncated {
            out.push_str("\n[output truncated]");
        }
        out
    }
}

/// Up to [`READ_CAP`] bytes of `stream`, kept by [`RedactedCapture`] until EOF or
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
    // Redaction runs a pattern set per line, so it stays off the async workers; if it fails,
    // nothing of the capture is emitted.
    tokio::task::spawn_blocking(move || capture.finish(truncated))
        .await
        .unwrap_or_else(|_| "\n[output truncated]".to_owned())
}
