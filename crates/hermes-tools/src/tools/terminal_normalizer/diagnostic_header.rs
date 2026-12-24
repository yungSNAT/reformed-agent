//! Single-pass compact typed diagnostic summary headers for diff, test, and build outputs.

use std::borrow::Cow;
use std::fmt::Write;

use super::{count_before_keyword, parse_ascii_u64, parse_unittest_counts, strip_label_prefix};
use crate::tools::terminal_normalizer::parse::strip_leading_timestamp;

const MAX_FIRST_EXCERPT_BYTES: usize = 60;

/// Scans `output` in a single pass and returns a compact 1-line diagnostic header badge
/// for unified diff, test-runner, or compiler/build outputs, or `None` for plain text.
#[must_use]
pub fn summarize_diagnostic_header(output: &str) -> Option<String> {
    if output.is_empty() {
        return None;
    }
    let mut diff = DiffTracker::default();
    let mut tests = TestTracker::default();
    let mut build = BuildTracker::default();
    for raw_line in output.lines() {
        if diff.feed(raw_line) {
            continue;
        }
        let visible = raw_line.trim_end_matches('\r');
        let last_seg = visible.rsplit_once('\r').map_or(visible, |(_, tail)| tail);
        let trimmed = strip_leading_timestamp(last_seg);
        if !trimmed.is_empty() && !tests.feed(trimmed) {
            build.feed(trimmed.trim_end());
        }
    }
    tests
        .format_badge()
        .or_else(|| diff.format_badge())
        .or_else(|| build.format_badge())
}

#[derive(Debug, Default)]
struct DiffTracker {
    git_headers: usize,
    unified_files: usize,
    hunks: usize,
    added: usize,
    removed: usize,
    saw_minus_header: bool,
    remaining: (usize, usize),
}

impl DiffTracker {
    fn feed(&mut self, line: &str) -> bool {
        if self.remaining != (0, 0) && self.feed_hunk(line) {
            return true;
        }
        self.remaining = (0, 0);
        if line.starts_with("diff --git ") {
            self.git_headers += 1;
        } else if let Some(ranges) = line.strip_prefix("@@ -").and_then(|s| s.split_once(" @@")) {
            if let Some((old, new)) = ranges.0.split_once(" +") {
                self.remaining = (range_length(old), range_length(new));
                self.hunks += 1;
            }
        } else if self.saw_minus_header && line.starts_with("+++ ") {
            self.unified_files += 1;
        }
        self.saw_minus_header = line.starts_with("--- ");
        false
    }

    fn feed_hunk(&mut self, line: &str) -> bool {
        let (old, new) = &mut self.remaining;
        match line.as_bytes().first() {
            Some(b'+') if *new > 0 => {
                *new -= 1;
                self.added += 1;
            }
            Some(b'-') if *old > 0 => {
                *old -= 1;
                self.removed += 1;
            }
            Some(b' ') | None if *old > 0 && *new > 0 => {
                *old -= 1;
                *new -= 1;
            }
            Some(b'\\') => {}
            _ => return false,
        }
        true
    }

    fn format_badge(&self) -> Option<String> {
        let files = if self.git_headers > 0 {
            self.git_headers
        } else if self.unified_files > 0 && self.hunks > 0 {
            self.unified_files
        } else {
            return None;
        };
        Some(format!(
            "[diff: {files}F +{}/-{}]",
            self.added, self.removed
        ))
    }
}

fn range_length(range: &str) -> usize {
    range
        .split_once(',')
        .map_or(1, |(_, n)| n.parse().unwrap_or(0))
}

fn parse_pytest_elapsed(elapsed: &str) -> Option<()> {
    let elapsed = if let Some((seconds, clock)) = elapsed.split_once(" (") {
        let mut fields = clock.strip_suffix(')')?.split(':');
        for _ in 0..3 {
            parse_ascii_u64(fields.next()?)?;
        }
        if fields.next().is_some() {
            return None;
        }
        seconds
    } else {
        elapsed
    };
    let seconds = elapsed.strip_suffix('s')?;
    if let Some((whole, fraction)) = seconds.split_once('.') {
        parse_ascii_u64(whole)?;
        parse_ascii_u64(fraction)?;
    } else {
        parse_ascii_u64(seconds)?;
    }
    Some(())
}

/// Quiet pytest omits the surrounding equals signs but retains the elapsed time.
pub(super) fn pytest_counts(line: &str) -> Option<(u64, u64, u64)> {
    let line = line.trim_end();
    let has_lead = line.starts_with("===");
    if has_lead != line.ends_with("===") {
        return None;
    }
    if !has_lead && !line.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let body = line.trim_matches('=').trim();
    let counts = if let Some((counts, elapsed)) = body.rsplit_once(" in ") {
        parse_pytest_elapsed(elapsed)?;
        counts
    } else if has_lead {
        body
    } else {
        return None;
    };
    let (mut passed, mut failed, mut skipped) = (0u64, 0u64, 0u64);
    for item in counts.split(',') {
        let (number, status) = item.trim().split_once(' ')?;
        let n = parse_ascii_u64(number)?;
        match status {
            "passed" | "subtests passed" => passed = passed.saturating_add(n),
            "failed" | "error" | "errors" | "subtests failed" => failed = failed.saturating_add(n),
            "skipped" | "subtests skipped" => skipped = skipped.saturating_add(n),
            "warning" | "warnings" | "deselected" | "xfailed" | "xpassed" | "rerun" | "reruns" => {}
            _ => return None,
        }
    }
    Some((passed, failed, skipped))
}

pub(super) fn js_counts(line: &str, labels: &[&str]) -> Option<(u64, u64, u64)> {
    let rest = strip_label_prefix(line, labels)?
        .trim()
        .trim_end_matches('.');
    let counts = if let Some((counts, total)) = rest.rsplit_once(" (") {
        parse_ascii_u64(total.strip_suffix(')')?)?;
        counts
    } else {
        rest
    };
    let (mut passed, mut failed, mut skipped) = (0u64, 0u64, 0u64);
    for item in counts.split([',', '|']) {
        let (number, status) = item.trim().split_once(' ')?;
        let n = parse_ascii_u64(number)?;
        match status {
            "passed" => passed = passed.saturating_add(n),
            "failed" => failed = failed.saturating_add(n),
            "skipped" => skipped = skipped.saturating_add(n),
            "pending" | "todo" | "total" => {}
            _ => {
                parse_ascii_u64(status.strip_prefix("of ")?.strip_suffix(" total")?)?;
            }
        }
    }
    Some((passed, failed, skipped))
}

#[derive(Debug, Default)]
struct TestTracker {
    saw_summary: bool,
    counts: (u64, u64, u64),
    go_pkgs: (u64, u64),
    js_suites: (bool, u64, u64),
    unittest_ran: Option<u64>,
}

impl TestTracker {
    fn feed(&mut self, trimmed: &str) -> bool {
        self.feed_cargo_or_pytest(trimmed)
            || self.feed_js(trimmed)
            || self.feed_go(trimmed)
            || self.feed_unittest(trimmed)
    }

    fn record(&mut self, passed: u64, failed: u64, skipped: u64) {
        self.saw_summary = true;
        self.counts.0 = self.counts.0.saturating_add(passed);
        self.counts.1 = self.counts.1.saturating_add(failed);
        self.counts.2 = self.counts.2.saturating_add(skipped);
    }

    fn feed_cargo_or_pytest(&mut self, trimmed: &str) -> bool {
        if trimmed.starts_with("test result: ok.") || trimmed.starts_with("test result: FAILED.") {
            self.record(
                count_before_keyword(trimmed, "passed"),
                count_before_keyword(trimmed, "failed"),
                count_before_keyword(trimmed, "ignored"),
            );
            return true;
        }
        if let Some((passed, failed, skipped)) = super::nextest_counts(trimmed, false) {
            self.record(passed, failed, skipped);
            return true;
        }
        let Some((passed, failed, skipped)) = pytest_counts(trimmed) else {
            return false;
        };
        if passed.saturating_add(failed).saturating_add(skipped) == 0 {
            return false;
        }
        self.record(passed, failed, skipped);
        true
    }

    fn feed_js(&mut self, trimmed: &str) -> bool {
        if let Some((p, f, s)) = js_counts(trimmed, &["Tests"]) {
            if p.saturating_add(f).saturating_add(s) > 0 {
                self.record(p, f, s);
                return true;
            }
        }
        if let Some((p, f, _)) = js_counts(trimmed, &["Test Suites", "Test Files"]) {
            if p.saturating_add(f) > 0 {
                self.js_suites.0 = true;
                self.js_suites.1 = self.js_suites.1.saturating_add(p);
                self.js_suites.2 = self.js_suites.2.saturating_add(f);
                return true;
            }
        }
        false
    }

    fn feed_go(&mut self, trimmed: &str) -> bool {
        if trimmed.starts_with("--- PASS:") {
            self.record(1, 0, 0);
        } else if trimmed.starts_with("--- FAIL:") {
            self.record(0, 1, 0);
        } else if trimmed.starts_with("--- SKIP:") {
            self.record(0, 0, 1);
        } else if trimmed.starts_with("ok  \t") || trimmed.starts_with("ok\t") {
            self.go_pkgs.0 += 1;
        } else if trimmed.starts_with("FAIL\t") {
            self.go_pkgs.1 += 1;
        } else {
            return false;
        }
        true
    }

    fn feed_unittest(&mut self, trimmed: &str) -> bool {
        let line = trimmed.trim_end();
        if let Some(ran) = parse_unittest_ran(line) {
            self.unittest_ran = Some(ran);
            return true;
        }
        if let (Some(total), Some(skipped)) = (self.unittest_ran, parse_unittest_ok_skipped(line)) {
            self.record(total.saturating_sub(skipped), 0, skipped);
            self.unittest_ran = None;
            return true;
        }
        if let Some((inner, _)) = line
            .strip_prefix("FAILED (")
            .and_then(|r| r.split_once(')'))
        {
            let (failed, skipped) = parse_unittest_counts(inner);
            if failed > 0 {
                let passed = self.unittest_ran.take().map_or(0, |total| {
                    total.saturating_sub(failed.saturating_add(skipped))
                });
                self.record(passed, failed, skipped);
                return true;
            }
        }
        false
    }

    fn format_badge(&self) -> Option<String> {
        let mut badge = if self.saw_summary {
            let (p, f, s) = self.counts;
            let mut tests = format!("[tests: {p} passed, {f} failed");
            if s > 0 {
                let _ = write!(tests, ", {s} skipped");
            }
            if self.js_suites.2 > 0 && f == 0 {
                let _ = write!(tests, ", suites failed: {}", self.js_suites.2);
            }
            tests
        } else if self.js_suites.0 {
            format!(
                "[suites: {} passed, {} failed",
                self.js_suites.1, self.js_suites.2
            )
        } else if self.go_pkgs != (0, 0) {
            return Some(format!(
                "[packages: {} passed, {} failed]",
                self.go_pkgs.0, self.go_pkgs.1
            ));
        } else {
            return None;
        };
        if self.go_pkgs.1 > 0 {
            let _ = write!(badge, ", packages failed: {}", self.go_pkgs.1);
        }
        badge.push(']');
        Some(badge)
    }
}

fn parse_unittest_ran(line: &str) -> Option<u64> {
    let (num, tail) = line.strip_prefix("Ran ")?.split_once(' ')?;
    (tail.starts_with("test in ") || tail.starts_with("tests in "))
        .then(|| parse_ascii_u64(num))
        .flatten()
}

fn parse_unittest_ok_skipped(line: &str) -> Option<u64> {
    if line == "OK" {
        return Some(0);
    }
    let (inner, _) = line.strip_prefix("OK (")?.split_once(')')?;
    Some(parse_unittest_counts(inner).1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuildSeverity {
    Error,
    Warning,
}

#[derive(Debug, Default)]
struct BuildTracker<'a> {
    errors: usize,
    warnings: usize,
    first_error: Option<&'a str>,
    first_warning: Option<&'a str>,
}

impl<'a> BuildTracker<'a> {
    fn feed(&mut self, trimmed: &'a str) {
        match classify_build_line(trimmed) {
            Some(BuildSeverity::Error) => {
                self.errors += 1;
                self.first_error.get_or_insert(trimmed);
            }
            Some(BuildSeverity::Warning) => {
                self.warnings += 1;
                self.first_warning.get_or_insert(trimmed);
            }
            None => {}
        }
    }

    fn format_badge(&self) -> Option<String> {
        let first = self.first_error.or(self.first_warning)?;
        let excerpt = compact_excerpt(first, MAX_FIRST_EXCERPT_BYTES);
        Some(format!(
            "[build: {}E {}W | first: {excerpt}]",
            self.errors, self.warnings
        ))
    }
}

fn classify_build_line(trimmed: &str) -> Option<BuildSeverity> {
    if trimmed.starts_with("error: could not compile ")
        || trimmed.starts_with("error: aborting due to ")
        || (trimmed.starts_with("warning: `") && trimmed.contains(") generated "))
    {
        return None;
    }
    classify_build_prefix(trimmed).or_else(|| classify_build_located(trimmed))
}

fn classify_build_prefix(trimmed: &str) -> Option<BuildSeverity> {
    if trimmed.starts_with("error:")
        || trimmed.starts_with("fatal error:")
        || (trimmed.starts_with("error[") && trimmed.contains("]:"))
    {
        return Some(BuildSeverity::Error);
    }
    if trimmed.starts_with("warning:")
        || (trimmed.starts_with("warning[") && trimmed.contains("]:"))
    {
        return Some(BuildSeverity::Warning);
    }
    None
}

fn classify_build_located(trimmed: &str) -> Option<BuildSeverity> {
    const PATTERNS: &[(&str, BuildSeverity)] = &[
        (": fatal error:", BuildSeverity::Error),
        (": error:", BuildSeverity::Error),
        (": error TS", BuildSeverity::Error),
        (" - error TS", BuildSeverity::Error),
        (": warning:", BuildSeverity::Warning),
        (": warning TS", BuildSeverity::Warning),
        (" - warning TS", BuildSeverity::Warning),
    ];
    let mut best: Option<(usize, BuildSeverity)> = None;
    for &(pat, sev) in PATTERNS {
        let Some((prefix, _)) = trimmed.split_once(pat) else {
            continue;
        };
        let valid = prefix
            .as_bytes()
            .last()
            .is_some_and(|&b| b.is_ascii_digit() || b == b')')
            && (prefix.contains(':') || prefix.contains('('));
        if valid && best.is_none_or(|(pos, _)| prefix.len() < pos) {
            best = Some((prefix.len(), sev));
        }
    }
    best.map(|(_, sev)| sev)
}

fn compact_excerpt(text: &str, max_bytes: usize) -> Cow<'_, str> {
    if text.len() <= max_bytes {
        return Cow::Borrowed(text);
    }
    let cut = text.floor_char_boundary(max_bytes.saturating_sub(3));
    Cow::Owned(format!("{}...", &text[..cut]))
}

#[cfg(test)]
#[path = "diagnostic_header_tests.rs"]
mod tests;
