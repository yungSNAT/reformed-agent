//! Character-budget truncation and EOF-safe pagination for `read_file`.
//!
//! Ensures exact-fit lines are never reported as clipped mid-line and
//! continuation offsets never point past the final line of a file.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Reason a `read_file` window was truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadTruncationKind {
    /// Output was trimmed to stay within the configured character budget.
    Budget,
    /// Output stopped at the requested line limit with unread lines remaining.
    LineLimit,
}

/// Structured result of evaluating pagination and optional char budget on a read slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadWindowOutcome {
    pub content: String,
    pub lines_kept: usize,
    pub end_line: Option<u64>,
    pub total_lines: Option<u64>,
    pub truncated: bool,
    pub truncated_by: Option<ReadTruncationKind>,
    pub truncated_lines: bool,
    pub next_offset: Option<u64>,
    pub hint: Option<String>,
}

#[derive(Deserialize)]
struct ReadBudgetFile {
    file_read_max_chars: Option<serde_json::Value>,
    tools: Option<ReadBudgetTools>,
}

#[derive(Deserialize)]
struct ReadBudgetTools {
    file_read_max_chars: Option<serde_json::Value>,
}

/// Evaluate line boundaries, EOF continuation, and optional char-budget trimming.
///
/// `offset_1based` is the 1-indexed starting line number. When `total_lines` is
/// known (or can be inferred because the slice reached EOF), `next_offset` is
/// omitted whenever no unread line remains. A line that fits exactly within
/// `max_chars` never sets `truncated_lines`.
pub fn evaluate_read_window(
    content: &str,
    offset_1based: u64,
    limit: Option<u64>,
    total_lines: Option<u64>,
    max_chars: Option<usize>,
) -> ReadWindowOutcome {
    let start_line = offset_1based.max(1);
    let raw_lines: Vec<&str> = content.lines().collect();
    let effective_total = infer_total_lines(start_line, limit, total_lines, raw_lines.len());

    let Some((&first_line, _)) = raw_lines.split_first() else {
        return ReadWindowOutcome {
            content: String::new(),
            lines_kept: 0,
            end_line: None,
            total_lines: effective_total,
            truncated: false,
            truncated_by: None,
            truncated_lines: false,
            next_offset: None,
            hint: None,
        };
    };

    if let Some(budget) = max_chars {
        let cap = budget.max(1);
        if logical_char_len(&raw_lines) > cap {
            return build_budget_outcome(&raw_lines, first_line, start_line, effective_total, cap);
        }
    }

    build_untruncated_or_paged_outcome(content, start_line, raw_lines.len(), effective_total)
}

/// Format a budget-truncated `ReadWindowOutcome` for tool text output.
pub(crate) fn format_budget_output(outcome: &ReadWindowOutcome) -> String {
    match &outcome.hint {
        Some(hint) if outcome.truncated_by == Some(ReadTruncationKind::Budget) => {
            format!("{}\n\n{hint}", outcome.content)
        }
        _ => outcome.content.clone(),
    }
}

/// Count logical lines in a local file off the async runtime in constant memory.
pub(crate) async fn count_local_file_lines(path: &Path) -> Option<u64> {
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || count_file_lines_sync(&owned))
        .await
        .ok()
        .flatten()
}

/// Load optional `file_read_max_chars` from Hermes config files without mutating env.
pub(crate) fn configured_file_read_max_chars(home_dir: Option<&str>) -> Option<usize> {
    let home = home_dir
        .map(PathBuf::from)
        .unwrap_or_else(hermes_config::paths::hermes_home);
    let mut configured = read_budget_file(&home.join("gateway.json"), true);
    for name in ["config.yaml", "cli-config.yaml"] {
        if let Some(val) = read_budget_file(&home.join(name), false) {
            configured = Some(val);
        }
    }
    configured
}

fn infer_total_lines(
    start_line: u64,
    limit: Option<u64>,
    total_lines: Option<u64>,
    returned_lines: usize,
) -> Option<u64> {
    if total_lines.is_some() {
        return total_lines;
    }
    let count = returned_lines as u64;
    if !limit.is_none_or(|lim| count < lim) {
        return None;
    }
    if count == 0 {
        return (start_line == 1).then_some(0);
    }
    start_line.saturating_sub(1).checked_add(count)
}

fn logical_char_len(lines: &[&str]) -> usize {
    let text_chars: usize = lines.iter().map(|line| line.chars().count()).sum();
    text_chars.saturating_add(lines.len().saturating_sub(1))
}

fn trim_lines_to_budget(
    lines: &[&str],
    first_line: &str,
    max_chars: usize,
) -> (String, usize, bool) {
    let mut kept: Vec<&str> = Vec::new();
    let mut running = 0usize;
    for &line in lines {
        let sep = usize::from(!kept.is_empty());
        let addition = line.chars().count().saturating_add(sep);
        if running.saturating_add(addition) > max_chars {
            break;
        }
        kept.push(line);
        running = running.saturating_add(addition);
    }
    if kept.is_empty() {
        let clamped: String = first_line.chars().take(max_chars).collect();
        return (clamped, 1, true);
    }
    (kept.join("\n"), kept.len(), false)
}

fn validated_next_offset(
    start_line: u64,
    lines_kept: usize,
    total_lines: Option<u64>,
) -> Option<u64> {
    let next = start_line.checked_add(lines_kept as u64)?;
    match total_lines {
        Some(total) if next > total => None,
        _ => Some(next),
    }
}

struct BudgetHintSpec {
    max_chars: usize,
    lines_kept: usize,
    start_line: u64,
    end_line: u64,
    total_lines: Option<u64>,
    next_offset: Option<u64>,
    truncated_lines: bool,
}

fn format_budget_hint(spec: &BudgetHintSpec) -> String {
    let range_scope = match spec.total_lines {
        Some(total) => format!(
            "showing lines {}-{} of {total}",
            spec.start_line, spec.end_line
        ),
        None => format!("showing lines {}-{}", spec.start_line, spec.end_line),
    };
    let mut hint = format!(
        "Output truncated at the {}-char read budget after \
         {} line(s) ({range_scope}).",
        spec.max_chars, spec.lines_kept
    );
    if let Some(next) = spec.next_offset {
        hint.push_str(&format!(" Use offset={next} to continue."));
    }
    if spec.truncated_lines {
        hint.push_str(
            " Note: the first line alone exceeded the budget and was \
             clamped mid-line; its remainder is not retrievable via offset.",
        );
    }
    hint
}

fn build_budget_outcome(
    raw_lines: &[&str],
    first_line: &str,
    start_line: u64,
    total_lines: Option<u64>,
    max_chars: usize,
) -> ReadWindowOutcome {
    let (trimmed, lines_kept, truncated_lines) =
        trim_lines_to_budget(raw_lines, first_line, max_chars);
    let end_line = start_line.saturating_add((lines_kept as u64).saturating_sub(1));
    let next_offset = if total_lines.is_none() && lines_kept == raw_lines.len() {
        None
    } else {
        validated_next_offset(start_line, lines_kept, total_lines)
    };
    let hint = format_budget_hint(&BudgetHintSpec {
        max_chars,
        lines_kept,
        start_line,
        end_line,
        total_lines,
        next_offset,
        truncated_lines,
    });
    ReadWindowOutcome {
        content: trimmed,
        lines_kept,
        end_line: Some(end_line),
        total_lines,
        truncated: true,
        truncated_by: Some(ReadTruncationKind::Budget),
        truncated_lines,
        next_offset,
        hint: Some(hint),
    }
}

fn build_untruncated_or_paged_outcome(
    content: &str,
    start_line: u64,
    lines_kept: usize,
    total_lines: Option<u64>,
) -> ReadWindowOutcome {
    let end_line = start_line.saturating_add((lines_kept as u64).saturating_sub(1));
    let next_offset =
        total_lines.and_then(|t| validated_next_offset(start_line, lines_kept, Some(t)));
    let (truncated, truncated_by, hint) = match (next_offset, total_lines) {
        (Some(next), Some(total)) => (
            true,
            Some(ReadTruncationKind::LineLimit),
            Some(format!(
                "Showing lines {start_line}-{end_line} of {total}. Use offset={next} to continue."
            )),
        ),
        _ => (false, None, None),
    };
    ReadWindowOutcome {
        content: content.to_owned(),
        lines_kept,
        end_line: Some(end_line),
        total_lines,
        truncated,
        truncated_by,
        truncated_lines: false,
        next_offset,
        hint,
    }
}

fn count_file_lines_sync(path: &Path) -> Option<u64> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut count = 0u64;
    while let 1.. = reader.skip_until(b'\n').ok()? {
        count = count.saturating_add(1);
    }
    Some(count)
}

fn parse_positive_usize(value: &serde_json::Value) -> Option<usize> {
    if let Some(n) = value.as_u64() {
        return usize::try_from(n).ok().filter(|v| *v > 0);
    }
    value
        .as_str()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
}

fn read_budget_file(path: &Path, is_json: bool) -> Option<usize> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: ReadBudgetFile = if is_json {
        serde_json::from_str(&text).ok()?
    } else {
        serde_yaml::from_str(&text).ok()?
    };
    parsed
        .file_read_max_chars
        .as_ref()
        .and_then(parse_positive_usize)
        .or_else(|| {
            parsed
                .tools
                .as_ref()
                .and_then(|t| t.file_read_max_chars.as_ref())
                .and_then(parse_positive_usize)
        })
}
