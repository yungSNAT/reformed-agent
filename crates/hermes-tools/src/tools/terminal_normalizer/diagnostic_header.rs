//! Single-pass compact typed diagnostic summary headers for diff, test, and build outputs.

use std::borrow::Cow;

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
        diff.feed(raw_line);
        let visible = raw_line.trim_end_matches('\r');
        let last_seg = visible.rsplit_once('\r').map_or(visible, |(_, tail)| tail);
        let trimmed = strip_leading_timestamp(last_seg);
        if !trimmed.is_empty() && !tests.feed(trimmed) {
            build.feed(trimmed.trim_end());
        }
    }
    if diff.git_headers > 0 {
        return diff.format_badge();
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
    in_hunk: bool,
}

impl DiffTracker {
    fn feed(&mut self, line: &str) {
        if self.feed_header(line) || !self.in_hunk {
            return;
        }
        match line.as_bytes().first().copied() {
            Some(b'+') => self.added += 1,
            Some(b'-') => self.removed += 1,
            Some(b' ' | b'\\') | None => {}
            Some(_) => self.in_hunk = false,
        }
    }

    fn feed_header(&mut self, line: &str) -> bool {
        if line.starts_with("diff --git ") {
            self.git_headers += 1;
            self.saw_minus_header = false;
            self.in_hunk = false;
            return true;
        }
        if line.strip_prefix("@@ -").is_some_and(|r| r.contains(" @@")) {
            self.saw_minus_header = false;
            self.hunks += 1;
            self.in_hunk = true;
            return true;
        }
        if !(self.in_hunk && self.git_headers > 0) && self.feed_file_markers(line) {
            return true;
        }
        self.saw_minus_header = false;
        false
    }

    fn feed_file_markers(&mut self, line: &str) -> bool {
        if line.starts_with("--- ") {
            self.saw_minus_header = true;
            self.in_hunk = false;
            return true;
        }
        if line.starts_with("+++ ") {
            if self.saw_minus_header && self.git_headers == 0 {
                self.unified_files += 1;
            }
            self.saw_minus_header = false;
            self.in_hunk = false;
            return true;
        }
        false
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

#[derive(Debug, Default)]
struct TestTracker {
    saw_summary: bool,
    counts: (u64, u64, u64),
    go_tests: (u64, u64, u64),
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
        if trimmed.starts_with("test result: ") {
            self.record(
                count_before_keyword(trimmed, "passed"),
                count_before_keyword(trimmed, "failed"),
                count_before_keyword(trimmed, "ignored"),
            );
            return true;
        }
        if trimmed.starts_with("Summary [")
            && (trimmed.contains("tests run:") || trimmed.contains("test run:"))
        {
            self.record(
                count_before_keyword(trimmed, "passed"),
                count_before_keyword(trimmed, "failed"),
                count_before_keyword(trimmed, "skipped"),
            );
            return true;
        }
        self.feed_pytest_banner(trimmed)
    }

    fn feed_pytest_banner(&mut self, trimmed: &str) -> bool {
        if !trimmed.starts_with("===") {
            return false;
        }
        let body = trimmed.trim_matches(|c: char| c == '=' || c.is_ascii_whitespace());
        let passed = count_before_keyword(body, "passed");
        let failed = count_before_keyword(body, "failed")
            .saturating_add(count_before_keyword(body, "error"))
            .saturating_add(count_before_keyword(body, "errors"));
        let skipped = count_before_keyword(body, "skipped");
        if passed.saturating_add(failed).saturating_add(skipped) == 0 {
            return false;
        }
        self.record(passed, failed, skipped);
        true
    }

    fn feed_js(&mut self, trimmed: &str) -> bool {
        if let Some(rest) = strip_label_prefix(trimmed, &["Tests"]) {
            let (p, f, s) = (
                count_before_keyword(rest, "passed"),
                count_before_keyword(rest, "failed"),
                count_before_keyword(rest, "skipped"),
            );
            if p.saturating_add(f).saturating_add(s) > 0 {
                self.record(p, f, s);
                return true;
            }
        }
        if let Some(rest) = strip_label_prefix(trimmed, &["Test Suites", "Test Files"]) {
            let (p, f) = (
                count_before_keyword(rest, "passed"),
                count_before_keyword(rest, "failed"),
            );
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
            self.go_tests.0 += 1;
        } else if trimmed.starts_with("--- FAIL:") {
            self.go_tests.1 += 1;
        } else if trimmed.starts_with("--- SKIP:") {
            self.go_tests.2 += 1;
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
        let (p, f, s) = if self.saw_summary {
            self.counts
        } else if self
            .go_tests
            .0
            .saturating_add(self.go_tests.1)
            .saturating_add(self.go_tests.2)
            > 0
        {
            self.go_tests
        } else if self.go_pkgs.0.saturating_add(self.go_pkgs.1) > 0 {
            (self.go_pkgs.0, self.go_pkgs.1, 0)
        } else if self.js_suites.0 {
            (self.js_suites.1, self.js_suites.2, 0)
        } else {
            return None;
        };
        if s > 0 {
            Some(format!("[tests: {p} passed, {f} failed, {s} skipped]"))
        } else {
            Some(format!("[tests: {p} passed, {f} failed]"))
        }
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
    for &(pat, sev) in PATTERNS {
        let Some((prefix, _)) = trimmed.split_once(pat) else {
            continue;
        };
        let valid = prefix
            .as_bytes()
            .last()
            .is_some_and(|&b| b.is_ascii_digit() || b == b')')
            && (prefix.contains(':') || prefix.contains('('));
        if valid {
            return Some(sev);
        }
    }
    None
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
