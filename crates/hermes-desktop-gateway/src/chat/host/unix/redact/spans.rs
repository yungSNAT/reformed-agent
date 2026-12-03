const PEM_BEGIN: &[u8] = b"-----BEGIN";
const PEM_END: &[u8] = b"-----END";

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

/// End of the first `-----END[A-Z ]*PRIVATE KEY-----` line, the only close
/// `redact_sensitive_text` accepts for a private key.
fn private_key_close_end(buf: &[u8]) -> Option<usize> {
    let mut pos = 0;
    while let Some(rel) = buf[pos..].windows(PEM_END.len()).position(|w| w == PEM_END) {
        let label = pos + rel + PEM_END.len();
        let close = label_end(buf, label);
        if buf[label..close].ends_with(b"PRIVATE KEY") && buf[close..].starts_with(b"-----") {
            return Some(close + 5);
        }
        pos = label;
    }
    None
}

/// End of the `[A-Z ]*` label that starts at `from`.
fn label_end(buf: &[u8], from: usize) -> usize {
    from + buf[from..]
        .iter()
        .take_while(|b| b.is_ascii_uppercase() || **b == b' ')
        .count()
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
        // The END search starts after the header's own dashes, as `redact_sensitive_text` does.
        let head = label_end(buf, start + PEM_BEGIN.len());
        let body = head
            + if buf[head..].starts_with(b"-----") {
                5
            } else {
                0
            };
        let end = private_key_close_end(&buf[body..]).map(|n| body + n);
        blocks.push((start, end));
        let Some(end) = end else { break };
        pos = end;
    }
    blocks
}

pub(super) fn open_private_key_start(buf: &[u8]) -> Option<usize> {
    private_key_blocks(buf)
        .last()
        .and_then(|&(s, e)| e.is_none().then_some(s))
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

pub(super) fn scan_quoted_secrets(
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

pub(super) fn unclosed_quoted_secret(buf: &[u8]) -> Option<(usize, usize, u8)> {
    scan_quoted_secrets(buf, None)
}

pub(super) fn unresolved_start(buf: &[u8]) -> Option<usize> {
    match (
        open_private_key_start(buf),
        unclosed_quoted_secret(buf).map(|(start, _, _)| start),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub(super) fn protected_spans(buf: &[u8]) -> Vec<(usize, usize)> {
    merged_spans(buf, true)
}

/// [`protected_spans`] without an unclosed quoted value or private key, which run to the end.
pub(super) fn closed_spans(buf: &[u8]) -> Vec<(usize, usize)> {
    merged_spans(buf, false)
}

fn merged_spans(buf: &[u8], with_unclosed: bool) -> Vec<(usize, usize)> {
    let mut quoted = Vec::new();
    let unclosed = scan_quoted_secrets(buf, Some(&mut quoted));
    let mut raw: Vec<(usize, usize)> = quoted.into_iter().map(|(ks, _, cq)| (ks, cq + 1)).collect();
    if let Some((ks, _, _)) = unclosed.filter(|_| with_unclosed) {
        raw.push((ks, buf.len()));
    }
    let open_end = with_unclosed.then_some(buf.len());
    raw.extend(
        private_key_blocks(buf)
            .into_iter()
            .filter_map(|(s, e)| e.or(open_end).map(|e| (s, e))),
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

pub(super) fn is_protected_cut(spans: &[(usize, usize)], cut: usize) -> bool {
    let idx = spans.partition_point(|&(s, _)| s < cut);
    idx.checked_sub(1).is_some_and(|i| cut < spans[i].1)
}

/// [`closed_spans`] holding a closed private key; a quoted value overlapping one is inside it.
pub(super) fn key_spans(buf: &[u8]) -> Vec<(usize, usize)> {
    let keys = private_key_blocks(buf);
    closed_spans(buf)
        .into_iter()
        .filter(|&(s, e)| {
            keys.iter()
                .any(|&(k, end)| end.is_some() && s <= k && k < e)
        })
        .collect()
}

/// Start of the span that strictly contains `cut`, otherwise `cut`.
pub(super) fn clamp_to_span(spans: &[(usize, usize)], cut: usize) -> usize {
    spans
        .iter()
        .find(|&&(s, e)| s < cut && cut < e)
        .map_or(cut, |&(s, _)| s)
}
