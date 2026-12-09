//! Bounded, diagnostic-preserving presentation normalizer for terminal tool output (B4.1).
//!
//! Applies only to human/model-facing terminal output after ANSI stripping and secret
//! redaction. Preserves exit codes, stdout/stderr separation, and actionable diagnostics,
//! and skips normalization when the executed command already invokes `rtk`.

pub const MAX_LINE_BYTES: usize = 1024 * 1024;
pub const GIANT_JSON_BYTES: usize = 2000;
const JSON_PREVIEW_BYTES: usize = 200;
const DIAG_EXCERPT_RADIUS: usize = 80;
const HEAD_CLEAN: usize = 5;
const TAIL_CLEAN: usize = 10;
const HEAD_NORMAL: usize = 15;
const TAIL_NORMAL: usize = 25;
const HEAD_FAIL: usize = 20;
const TAIL_FAIL: usize = 40;
const MAX_DIAG_EXCERPTS: usize = 12;

const ERROR_TOKENS: &[&str] = &["error", "fail", "exception", "panic", "traceback", "fatal"];

const PROGRESS_PREFIXES: &[&str] = &[
    "Compiling ",
    "Checking ",
    "Downloading ",
    "Downloaded ",
    "Fetching ",
    "Updating ",
    "Installing ",
    "Building ",
    "Linking ",
    "Pulling ",
    "Extracting ",
    "Unpacking ",
    "Waiting ",
    "Loading ",
    "Resolving ",
    "Locking ",
    "Packing ",
    "Uploading ",
    "Generating ",
];

#[derive(Debug, Default, Clone, Copy)]
struct StreamSignals {
    saw_error: bool,
    saw_warning: bool,
}

#[derive(Debug, Clone)]
struct LineItem {
    text: String,
    is_diag: bool,
}

/// Returns true when every non-empty top-level statement in `command` explicitly invokes
/// `rtk`/`rtk.exe` directly or as the final stage of an unquoted pipeline.
pub fn is_already_compressed_command(command: &str) -> bool {
    let stmts = split_unquoted_statements(command);
    let mut non_empty = 0usize;
    for stmt in stmts {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            continue;
        }
        non_empty += 1;
        let pipes = split_unquoted_pipes(trimmed);
        if !stage_invokes_rtk(pipes[pipes.len() - 1]) {
            return false;
        }
    }
    non_empty > 0
}

fn split_unquoted_statements(cmd: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = cmd.as_bytes();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < b.len() {
        let ch = b[i];
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == b'\'' || ch == b'"' {
            quote = Some(ch);
            i += 1;
            continue;
        }
        if ch == b';' || ch == b'\n' {
            out.push(&cmd[start..i]);
            start = i + 1;
            i += 1;
            continue;
        }
        if i + 1 < b.len() && ((ch == b'&' && b[i + 1] == b'&') || (ch == b'|' && b[i + 1] == b'|'))
        {
            out.push(&cmd[start..i]);
            start = i + 2;
            i += 2;
            continue;
        }
        i += 1;
    }
    out.push(&cmd[start..]);
    out
}

fn split_unquoted_pipes(stmt: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = stmt.as_bytes();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    for (i, &ch) in b.iter().enumerate() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == b'\'' || ch == b'"' {
            quote = Some(ch);
        } else if ch == b'|' {
            out.push(&stmt[start..i]);
            start = i + 1;
        }
    }
    out.push(&stmt[start..]);
    out
}

fn stage_invokes_rtk(stage: &str) -> bool {
    for tok in stage.split_whitespace() {
        if tok.contains('=') && !tok.starts_with('-') {
            continue;
        }
        let base = executable_basename(tok);
        if matches!(base, "env" | "sudo" | "command" | "time" | "nice") {
            continue;
        }
        return base.eq_ignore_ascii_case("rtk") || base.eq_ignore_ascii_case("rtk.exe");
    }
    false
}

fn executable_basename(token: &str) -> &str {
    let trimmed = token.trim_matches(['"', '\'']);
    trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed)
}

/// Normalizes a single redacted terminal stream (`stdout` or `stderr`) for presentation.
pub fn normalize_terminal_stream(text: &str, exit_code: i32, already_compressed: bool) -> String {
    if text.is_empty() || already_compressed {
        return text.to_string();
    }

    let raw_lines: Vec<&str> = text.split('\n').collect();
    let trailing_nl = text.ends_with('\n');
    let line_slice = if trailing_nl {
        &raw_lines[..raw_lines.len() - 1]
    } else {
        &raw_lines[..]
    };

    let mut signals = StreamSignals::default();
    let mut processed = Vec::with_capacity(line_slice.len());
    for raw_with_cr in line_slice {
        let raw = raw_with_cr.strip_suffix('\r').unwrap_or(raw_with_cr);
        let (line_err, line_warn) = scan_raw_line_signals(raw);
        signals.saw_error |= line_err;
        signals.saw_warning |= line_warn;
        let collapsed_cr = collapse_cr_bs(raw);
        let bounded = bound_and_truncate_line(&collapsed_cr);
        processed.push(LineItem {
            text: bounded,
            is_diag: line_err || line_warn,
        });
    }

    let collapsed = collapse_repeats_and_progress(&processed);
    let (head_cap, tail_cap) = select_budget(exit_code, signals);
    let preserve_middle = signals.saw_error || signals.saw_warning || exit_code != 0;
    let rendered = apply_head_tail_budget(&collapsed, head_cap, tail_cap, preserve_middle);

    let mut out = rendered.join("\n");
    if trailing_nl && !out.ends_with('\n') {
        out.push('\n');
    }

    // Never-worse guard: only return normalized output when it strictly reduces length.
    if out.len() < text.len() {
        out
    } else {
        text.to_string()
    }
}

fn scan_raw_line_signals(raw: &str) -> (bool, bool) {
    let mut err = false;
    let mut warn = false;
    for seg in raw.split(['\r', '\x08']) {
        let lower = seg.to_ascii_lowercase();
        if ERROR_TOKENS.iter().any(|tok| lower.contains(tok)) {
            err = true;
        }
        if lower.contains("warning") || lower.contains("warn") {
            warn = true;
        }
    }
    (err, warn)
}

/// Collapses carriage-return overwrites (`\r`) and backspaces (`\x08`) for clean display,
/// preserving any earlier overwritten diagnostic segment so error evidence is not erased.
fn collapse_cr_bs(raw: &str) -> String {
    let apply_bs = |s: &str| -> String {
        if !s.contains('\x08') {
            return s.to_string();
        }
        let mut chars: Vec<char> = Vec::with_capacity(s.len());
        for ch in s.chars() {
            if ch == '\x08' {
                chars.pop();
            } else {
                chars.push(ch);
            }
        }
        chars.into_iter().collect()
    };
    if !raw.contains('\r') {
        return apply_bs(raw);
    }
    let segments: Vec<&str> = raw.split('\r').filter(|s| !s.is_empty()).collect();
    let Some(&last_seg) = segments.last() else {
        return String::new();
    };
    let final_clean = apply_bs(last_seg);
    let (final_err, final_warn) = scan_raw_line_signals(&final_clean);
    if !(final_err || final_warn) {
        if let Some(diag_seg) = segments[..segments.len() - 1].iter().find(|s| {
            let (e, w) = scan_raw_line_signals(s);
            e || w
        }) {
            return format!("{} [overwritten by: {final_clean}]", apply_bs(diag_seg));
        }
    }
    final_clean
}

fn find_diagnostic_beyond(line: &str, cut: usize) -> Option<usize> {
    let lower = line.to_ascii_lowercase();
    let find_in = |tokens: &[&str]| -> Option<usize> {
        tokens
            .iter()
            .filter_map(|tok| {
                lower
                    .match_indices(tok)
                    .find(|(idx, m)| idx + m.len() > cut)
                    .map(|(idx, _)| idx)
            })
            .min()
    };
    find_in(ERROR_TOKENS).or_else(|| find_in(&["warning", "warn"]))
}

fn bound_and_truncate_line(line: &str) -> String {
    let trimmed = line.trim_start();
    let is_json_like = trimmed.starts_with('{') || trimmed.starts_with('[');
    if is_json_like && line.len() > GIANT_JSON_BYTES {
        let cut = line.floor_char_boundary(JSON_PREVIEW_BYTES.min(line.len()));
        let preview = &line[..cut];
        if let Some(pos) = find_diagnostic_beyond(line, cut) {
            let start = line.floor_char_boundary(pos.saturating_sub(DIAG_EXCERPT_RADIUS));
            let end = line.floor_char_boundary((pos + DIAG_EXCERPT_RADIUS).min(line.len()));
            return format!(
                "{preview}... [diag excerpt: ...{}...] [truncated JSON-like line: {} bytes, not valid JSON]",
                &line[start..end],
                line.len()
            );
        }
        return format!(
            "{preview}... [truncated JSON-like line: {} bytes, not valid JSON]",
            line.len()
        );
    }
    if line.len() > MAX_LINE_BYTES {
        let cut = line.floor_char_boundary(MAX_LINE_BYTES);
        let preview = &line[..cut];
        return format!(
            "{preview}... [truncated overlong line: {} bytes]",
            line.len()
        );
    }
    line.to_string()
}

fn is_stack_frame(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("at ")
        || trimmed.starts_with("File \"")
        || trimmed.starts_with("in ")
        || trimmed.starts_with("--> ")
        || trimmed.starts_with("caused by:")
        || trimmed.starts_with("Caused by:")
        || trimmed.starts_with("note:")
        || trimmed.starts_with("help:")
        || trimmed.starts_with("panicked at")
        || trimmed.split_once(": ").is_some_and(|(n, r)| {
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !r.is_empty()
        })
}

fn strip_leading_timestamp(line: &str) -> &str {
    let s = line.trim_start();
    if let Some(rest) = s.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            if looks_like_bracket_ts(&rest[..end]) {
                let after = &rest[end + 1..];
                if after.is_empty() || after.as_bytes()[0].is_ascii_whitespace() {
                    return after.trim_start();
                }
            }
        }
    }
    let b = s.as_bytes();
    if b.len() >= 19
        && looks_like_ymd(&b[..10])
        && (b[10] == b'T' || b[10] == b' ')
        && looks_like_hms(&b[11..19])
    {
        if let Some(suffix) = parse_ts_suffix_end(&b[19..]) {
            return s[19 + suffix..].trim_start();
        }
    }
    if b.len() >= 8 && looks_like_hms(&b[..8]) {
        if let Some(suffix) = parse_ts_suffix_end(&b[8..]) {
            return s[8 + suffix..].trim_start();
        }
    }
    s
}

fn looks_like_bracket_ts(inside: &str) -> bool {
    let b = inside.as_bytes();
    if b.len() >= 19
        && looks_like_ymd(&b[..10])
        && (b[10] == b'T' || b[10] == b' ')
        && looks_like_hms(&b[11..19])
    {
        return parse_ts_suffix_end(&b[19..]) == Some(b.len() - 19);
    }
    if b.len() >= 8 && looks_like_hms(&b[..8]) {
        return parse_ts_suffix_end(&b[8..]) == Some(b.len() - 8);
    }
    b.len() == 10 && looks_like_ymd(b)
}

fn parse_ts_suffix_end(tail: &[u8]) -> Option<usize> {
    let mut i = 0;
    if i < tail.len() && (tail[i] == b'.' || tail[i] == b',') {
        i += 1;
        let start = i;
        while i < tail.len() && tail[i].is_ascii_digit() && i - start < 9 {
            i += 1;
        }
        if i == start {
            return None;
        }
    }
    if i < tail.len() && (tail[i] == b'Z' || tail[i] == b'z') {
        i += 1;
    } else if i + 5 <= tail.len()
        && (tail[i] == b'+' || tail[i] == b'-')
        && tail[i + 1].is_ascii_digit()
        && tail[i + 2].is_ascii_digit()
    {
        let hh = (tail[i + 1] - b'0') * 10 + (tail[i + 2] - b'0');
        let (mm_off, step) = if i + 6 <= tail.len()
            && tail[i + 3] == b':'
            && tail[i + 4].is_ascii_digit()
            && tail[i + 5].is_ascii_digit()
        {
            (i + 4, 6)
        } else if tail[i + 3].is_ascii_digit() && tail[i + 4].is_ascii_digit() {
            (i + 3, 5)
        } else {
            return None;
        };
        let mm = (tail[mm_off] - b'0') * 10 + (tail[mm_off + 1] - b'0');
        if hh > 23 || mm > 59 {
            return None;
        }
        i += step;
    }
    (i == tail.len() || tail[i].is_ascii_whitespace()).then_some(i)
}

fn looks_like_ymd(b: &[u8]) -> bool {
    b.len() == 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5].is_ascii_digit()
        && b[6].is_ascii_digit()
        && b[7] == b'-'
        && b[8].is_ascii_digit()
        && b[9].is_ascii_digit()
}

fn looks_like_hms(b: &[u8]) -> bool {
    b.len() == 8
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b':'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5] == b':'
        && b[6].is_ascii_digit()
        && b[7].is_ascii_digit()
}

fn progress_prefix(stripped: &str) -> Option<&'static str> {
    PROGRESS_PREFIXES
        .iter()
        .copied()
        .find(|prefix| stripped.starts_with(prefix))
}

fn collapse_repeats_and_progress(lines: &[LineItem]) -> Vec<LineItem> {
    let mut out = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let cur = &lines[i];
        let cur_key = strip_leading_timestamp(&cur.text);

        if !cur_key.is_empty() && !cur.is_diag && !is_stack_frame(&cur.text) {
            let mut j = i + 1;
            while j < lines.len()
                && !lines[j].is_diag
                && !is_stack_frame(&lines[j].text)
                && strip_leading_timestamp(&lines[j].text) == cur_key
            {
                j += 1;
            }
            if j - i >= 3 {
                out.push(cur.clone());
                out.push(LineItem {
                    text: format!("  ... (repeated {} more times)", j - i - 1),
                    is_diag: false,
                });
                i = j;
                continue;
            }
        }

        if !cur.is_diag && !is_stack_frame(&cur.text) {
            if let Some(prefix) = progress_prefix(cur_key) {
                let mut j = i + 1;
                while j < lines.len() {
                    let next = &lines[j];
                    if next.is_diag
                        || is_stack_frame(&next.text)
                        || progress_prefix(strip_leading_timestamp(&next.text)) != Some(prefix)
                    {
                        break;
                    }
                    j += 1;
                }
                if j - i >= 3 {
                    out.push(cur.clone());
                    out.push(LineItem {
                        text: format!("  ... ({} more '{}' lines)", j - i - 2, prefix.trim_end()),
                        is_diag: false,
                    });
                    out.push(lines[j - 1].clone());
                    i = j;
                    continue;
                }
            }
        }

        out.push(cur.clone());
        i += 1;
    }
    out
}

fn select_budget(exit_code: i32, signals: StreamSignals) -> (usize, usize) {
    if signals.saw_error || exit_code != 0 {
        return (HEAD_FAIL, TAIL_FAIL);
    }
    if !signals.saw_warning {
        return (HEAD_CLEAN, TAIL_CLEAN);
    }
    (HEAD_NORMAL, TAIL_NORMAL)
}

fn apply_head_tail_budget(
    lines: &[LineItem],
    head_cap: usize,
    tail_cap: usize,
    preserve_middle: bool,
) -> Vec<String> {
    if lines.len() <= head_cap + tail_cap {
        return lines.iter().map(|l| l.text.clone()).collect();
    }
    let head = &lines[..head_cap];
    let middle = &lines[head_cap..lines.len() - tail_cap];
    let tail = &lines[lines.len() - tail_cap..];

    let mut preserved = Vec::new();
    if preserve_middle {
        for item in middle {
            if item.is_diag || is_stack_frame(&item.text) {
                preserved.push(item.text.clone());
                if preserved.len() >= MAX_DIAG_EXCERPTS {
                    break;
                }
            }
        }
    }

    let mut out = Vec::with_capacity(head.len() + tail.len() + preserved.len() + 2);
    out.extend(head.iter().map(|l| l.text.clone()));
    let omitted = middle.len().saturating_sub(preserved.len());
    if omitted > 0 {
        out.push(format!(
            "... ({omitted} lines omitted; showing {} head, {} tail)",
            head.len(),
            tail.len()
        ));
    }
    if !preserved.is_empty() {
        out.push(format!(
            "[preserved {} diagnostic lines from omitted middle]",
            preserved.len()
        ));
        out.extend(preserved);
    }
    out.extend(tail.iter().map(|l| l.text.clone()));
    out
}

#[cfg(test)]
#[path = "terminal_normalizer_tests.rs"]
mod tests;
