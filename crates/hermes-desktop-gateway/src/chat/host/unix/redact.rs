use hermes_intelligence::redact::redact_sensitive_text;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

mod spans;

use spans::{
    clamp_to_span, closed_spans, key_spans, open_private_key_start, scan_quoted_secrets,
    unclosed_quoted_secret,
};

/// Bytes read from each of a child's streams; the rest is drained and dropped.
const READ_CAP: usize = 1 << 20;

/// Ranges `mask_spans` replaces whole: each closed private key with any quoted value
/// overlapping it, and each closed quoted secret value outside them.
fn replaced_ranges(bytes: &[u8]) -> Vec<(usize, usize, String)> {
    let keys = key_spans(bytes);
    let mut completed = Vec::new();
    scan_quoted_secrets(bytes, Some(&mut completed));
    let mut ranges: Vec<(usize, usize, String)> = keys
        .iter()
        .map(|&(s, e)| (s, e, "[REDACTED PRIVATE KEY]".to_owned()))
        .collect();
    ranges.extend(
        completed
            .into_iter()
            .filter(|&(ks, _, _)| !keys.iter().any(|&(s, e)| s <= ks && ks < e))
            .map(|(_, oq, cq)| {
                let q = bytes[oq] as char;
                (oq, cq + 1, format!("{q}[REDACTED]{q}"))
            }),
    );
    ranges.sort_unstable_by_key(|r| r.0);
    ranges
}

/// `bytes` with each closed private key and quoted secret value replaced by a marker, and an
/// unclosed one replaced from its start, or the start of a closed span around it, to the end.
fn mask_spans(bytes: &[u8]) -> String {
    let len = bytes.len();
    let closed = closed_spans(bytes);
    // A key opened inside a closed quoted value ends with it, as a key body holds no quotes.
    let key = open_private_key_start(bytes)
        .filter(|&p| clamp_to_span(&closed, p) == p)
        .unwrap_or(len);
    let quoted = unclosed_quoted_secret(bytes).filter(|&(_, oq, _)| oq < key);
    let cut = clamp_to_span(&closed, quoted.map_or(key, |(_, oq, _)| oq));
    let mut out = Vec::with_capacity(len);
    let mut cursor = 0;
    for (start, end, marker) in replaced_ranges(bytes) {
        if start >= cut {
            break;
        }
        out.extend_from_slice(&bytes[cursor..start]);
        out.extend_from_slice(marker.as_bytes());
        cursor = end;
    }
    out.extend_from_slice(&bytes[cursor..cut]);
    match quoted {
        Some((_, _, q)) => {
            out.push(q);
            out.extend_from_slice(b"[REDACTED]");
        }
        None if key < len => out.extend_from_slice(b"[REDACTED PRIVATE KEY]"),
        None => {}
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Masks quoted secret values and private keys, which the text patterns can miss or split, then
/// redacts the whole text, so every pattern sees full context, and then each line again, since
/// some rules apply only to a single line or to text without an `&`.
fn redact_text(bytes: &[u8]) -> String {
    let whole = redact_sensitive_text(mask_spans(bytes));
    whole
        .split('\n')
        .map(redact_sensitive_text)
        .collect::<Vec<_>>()
        .join("\n")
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
    capture.finish(truncated)
}
