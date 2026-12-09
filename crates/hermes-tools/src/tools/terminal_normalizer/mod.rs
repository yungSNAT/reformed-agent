//! Bounded, diagnostic-preserving presentation normalizer for terminal tool output (B4.1).
//!
//! Applies only to human/model-facing terminal output after ANSI stripping and secret
//! redaction. Preserves exit codes, stdout/stderr separation, and actionable diagnostics,
//! and skips normalization when the executed command already invokes `rtk`.

mod parse;
pub use parse::is_already_compressed_command;
use parse::{is_stack_frame, strip_leading_timestamp};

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
    is_error: bool,
    is_warning: bool,
}

impl LineItem {
    fn is_diag(&self) -> bool {
        self.is_error || self.is_warning
    }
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
    let mut any_line_bounded = false;
    for raw_with_cr in line_slice {
        let raw = raw_with_cr.strip_suffix('\r').unwrap_or(raw_with_cr);
        let (line_err, line_warn) = scan_raw_line_signals(raw);
        signals.saw_error |= line_err;
        signals.saw_warning |= line_warn;
        let collapsed_cr = collapse_cr_bs(raw);
        let (bounded, was_bounded) = bound_and_truncate_line(&collapsed_cr);
        any_line_bounded |= was_bounded;
        processed.push(LineItem {
            text: bounded,
            is_error: line_err,
            is_warning: line_warn,
        });
    }

    let bounded_baseline = if any_line_bounded {
        let mut s = processed
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if trailing_nl && !s.ends_with('\n') {
            s.push('\n');
        }
        Some(s)
    } else {
        None
    };

    let collapsed = collapse_repeats_and_progress(&processed);
    let (head_cap, tail_cap) = select_budget(exit_code, signals);
    let preserve_middle = signals.saw_error || signals.saw_warning || exit_code != 0;
    let rendered = apply_head_tail_budget(&collapsed, head_cap, tail_cap, preserve_middle);

    let mut out = rendered.join("\n");
    if trailing_nl && !out.ends_with('\n') {
        out.push('\n');
    }

    // Enforce the hard line-size bound independently of the optional compression guard.
    let baseline = bounded_baseline.as_deref().unwrap_or(text);
    if out.len() < baseline.len() {
        out
    } else {
        baseline.to_string()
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

fn apply_backspaces_preserving_diag(s: &str) -> String {
    if !s.contains('\x08') {
        return s.to_string();
    }
    let (raw_err, raw_warn) = scan_raw_line_signals(s);
    let mut chars: Vec<char> = Vec::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '\x08' {
            chars.pop();
        } else {
            chars.push(ch);
        }
    }
    let clean: String = chars.into_iter().collect();
    let (clean_err, clean_warn) = scan_raw_line_signals(&clean);
    let lost_err = raw_err && !clean_err;
    let lost_warn = !raw_err && raw_warn && !clean_warn;
    if lost_err || lost_warn {
        let preserved_raw = s.replace('\x08', "");
        return format!("{preserved_raw} [overwritten by: {clean}]");
    }
    clean
}

/// Collapses carriage-return overwrites (`\r`) and backspaces (`\x08`) for clean display,
/// preserving earlier overwritten errors (even if followed by warnings) and overwritten
/// warnings so actionable diagnostic evidence is never erased.
fn collapse_cr_bs(raw: &str) -> String {
    if !raw.contains('\r') {
        return apply_backspaces_preserving_diag(raw);
    }
    let segments: Vec<&str> = raw.split('\r').filter(|s| !s.is_empty()).collect();
    let Some(&last_seg) = segments.last() else {
        return String::new();
    };
    let final_clean = apply_backspaces_preserving_diag(last_seg);
    let (final_err, final_warn) = scan_raw_line_signals(&final_clean);
    let earlier = &segments[..segments.len() - 1];
    if !final_err {
        if let Some(err_seg) = earlier.iter().find(|s| scan_raw_line_signals(s).0) {
            return format!(
                "{} [overwritten by: {final_clean}]",
                apply_backspaces_preserving_diag(err_seg)
            );
        }
    }
    if !final_err && !final_warn {
        if let Some(warn_seg) = earlier.iter().find(|s| scan_raw_line_signals(s).1) {
            return format!(
                "{} [overwritten by: {final_clean}]",
                apply_backspaces_preserving_diag(warn_seg)
            );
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

fn bound_and_truncate_line(line: &str) -> (String, bool) {
    let trimmed = line.trim_start();
    let is_json_like = trimmed.starts_with('{') || trimmed.starts_with('[');
    if is_json_like && line.len() > GIANT_JSON_BYTES {
        let cut = line.floor_char_boundary(JSON_PREVIEW_BYTES.min(line.len()));
        let preview = &line[..cut];
        if let Some(pos) = find_diagnostic_beyond(line, cut) {
            let start = line.floor_char_boundary(pos.saturating_sub(DIAG_EXCERPT_RADIUS));
            let end = line.floor_char_boundary((pos + DIAG_EXCERPT_RADIUS).min(line.len()));
            return (
                format!(
                    "{preview}... [diag excerpt: ...{}...] [truncated JSON-like line: {} bytes, not valid JSON]",
                    &line[start..end],
                    line.len()
                ),
                true,
            );
        }
        return (
            format!(
                "{preview}... [truncated JSON-like line: {} bytes, not valid JSON]",
                line.len()
            ),
            true,
        );
    }
    if line.len() > MAX_LINE_BYTES {
        let cut = line.floor_char_boundary(MAX_LINE_BYTES);
        let preview = &line[..cut];
        if let Some(pos) = find_diagnostic_beyond(line, cut) {
            let start = line.floor_char_boundary(pos.saturating_sub(DIAG_EXCERPT_RADIUS));
            let end = line.floor_char_boundary((pos + DIAG_EXCERPT_RADIUS).min(line.len()));
            return (
                format!(
                    "{preview}... [diag excerpt: ...{}...] [truncated overlong line: {} bytes]",
                    &line[start..end],
                    line.len()
                ),
                true,
            );
        }
        return (
            format!(
                "{preview}... [truncated overlong line: {} bytes]",
                line.len()
            ),
            true,
        );
    }
    (line.to_string(), false)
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

        if !cur_key.is_empty() && !cur.is_diag() && !is_stack_frame(&cur.text) {
            let mut j = i + 1;
            while j < lines.len()
                && !lines[j].is_diag()
                && !is_stack_frame(&lines[j].text)
                && strip_leading_timestamp(&lines[j].text) == cur_key
            {
                j += 1;
            }
            if j - i >= 3 {
                out.push(cur.clone());
                out.push(LineItem {
                    text: format!("  ... (repeated {} more times)", j - i - 1),
                    is_error: false,
                    is_warning: false,
                });
                i = j;
                continue;
            }
        }

        if !cur.is_diag() && !is_stack_frame(&cur.text) {
            if let Some(prefix) = progress_prefix(cur_key) {
                let mut j = i + 1;
                while j < lines.len() {
                    let next = &lines[j];
                    if next.is_diag()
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
                        is_error: false,
                        is_warning: false,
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

    let mut selected_indices: Vec<usize> = Vec::new();
    if preserve_middle {
        // Prioritize errors > warnings > stack frames, then restore original stream order.
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        let mut frames = Vec::new();
        for (idx, item) in middle.iter().enumerate() {
            if item.is_error {
                errors.push(idx);
            } else if item.is_warning {
                warnings.push(idx);
            } else if is_stack_frame(&item.text) {
                frames.push(idx);
            }
        }
        for bucket in [errors, warnings, frames] {
            for idx in bucket {
                if selected_indices.len() >= MAX_DIAG_EXCERPTS {
                    break;
                }
                selected_indices.push(idx);
            }
        }
        selected_indices.sort_unstable();
    }

    let mut out = Vec::with_capacity(head.len() + tail.len() + selected_indices.len() + 2);
    out.extend(head.iter().map(|l| l.text.clone()));
    let omitted = middle.len().saturating_sub(selected_indices.len());
    if omitted > 0 {
        out.push(format!(
            "... ({omitted} lines omitted; showing {} head, {} tail)",
            head.len(),
            tail.len()
        ));
    }
    if !selected_indices.is_empty() {
        out.push(format!(
            "[preserved {} diagnostic lines from omitted middle]",
            selected_indices.len()
        ));
        for idx in selected_indices {
            out.push(middle[idx].text.clone());
        }
    }
    out.extend(tail.iter().map(|l| l.text.clone()));
    out
}

#[cfg(test)]
#[path = "../terminal_normalizer_tests.rs"]
mod tests;
