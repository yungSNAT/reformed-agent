//! Exit-0 masked test-failure detection and shared runner summary parsers.

use std::mem;

use super::parse::{
    executable_basename, normalize_line_continuations, split_command_statements,
    split_unquoted_pipes, strip_leading_timestamp,
};

#[path = "diagnostic_header.rs"]
mod diagnostic_header;

pub use diagnostic_header::summarize_diagnostic_header;

/// Non-mutating warning banner prepended when a test command exits 0 yet reports failures.
pub const HIDDEN_TEST_FAILURE_BANNER: &str =
    "[warning: command exited 0 but test output reported failures]";

const RUNNER_CARGO: u8 = 1 << 0;
const RUNNER_PYTEST: u8 = 1 << 1;
const RUNNER_JS: u8 = 1 << 2;
const RUNNER_GO: u8 = 1 << 3;
const RUNNER_UNITTEST: u8 = 1 << 4;

const SIMPLE_WRAPPERS: &[&str] = &[
    "env", "timeout", "sudo", "nice", "time", "nohup", "exec", "rtk", "stdbuf", "setsid", "npx",
    "pnpx", "bunx",
];
const RUN_WRAPPERS: &[&str] = &["uv", "poetry", "pipenv", "pdm"];
const JS_PKG_RUNNERS: &[&str] = &["npm", "pnpm", "yarn"];
const WRAPPER_VALUE_OPTS: &[(&str, &[&str])] = &[
    ("env", &["-u", "--unset", "-C", "--chdir", "-S"]),
    ("timeout", &["-k", "--kill-after", "-s", "--signal"]),
    ("sudo", &["-u", "-g", "-C", "-h"]),
    ("nice", &["-n"]),
    ("time", &["-f", "-o", "--format", "--output"]),
    ("stdbuf", &["-i", "-o", "-e"]),
    ("npx", &["-p", "--package"]),
    ("pnpx", &["-p", "--package"]),
    ("bunx", &["-p", "--package"]),
    ("run", &["--with", "-p", "--python", "--directory", "-C"]),
];
const CARGO_VALUE_OPTS: &[&str] = &["--manifest-path", "-C", "--config", "--color", "-Z"];
const PYTHON_VALUE_OPTS: &[&str] = &["-W", "-X", "--check-hash-based-pycs"];
const DIRECT_RUNNERS: &[(&str, u8)] = &[
    ("pytest", RUNNER_PYTEST),
    ("py.test", RUNNER_PYTEST),
    ("pytest-3", RUNNER_PYTEST),
    ("jest", RUNNER_JS),
    ("vitest", RUNNER_JS),
    ("cargo-nextest", RUNNER_CARGO),
    ("gotestsum", RUNNER_GO),
    ("unittest", RUNNER_UNITTEST),
];

/// Returns `true` when `exit_code == 0`, `command` invokes a recognized test runner, and
/// `stream` contains a failure summary from that runner.
#[must_use]
pub fn detect_hidden_test_failure(command: &str, exit_code: i32, stream: &str) -> bool {
    if exit_code != 0 || stream.is_empty() {
        return false;
    }
    let runners = detect_invoked_runners(command);
    if runners == 0 {
        return false;
    }
    stream
        .lines()
        .flat_map(|line| line.split('\r'))
        .any(|seg| segment_reports_failure(seg, runners))
}

fn detect_invoked_runners(command: &str) -> u8 {
    let normalized = normalize_line_continuations(command);
    let Some(stmts) = split_command_statements(&normalized) else {
        return 0;
    };
    let mut mask = 0u8;
    for stmt in stmts {
        let trimmed = stmt.trim();
        if !trimmed.is_empty() {
            for stage in split_unquoted_pipes(trimmed) {
                mask |= classify_stage(stage);
            }
        }
    }
    mask
}

#[derive(Default)]
struct WordScanner {
    words: Vec<String>,
    cur: String,
    in_word: bool,
    quote: Option<char>,
}

impl WordScanner {
    fn step_quoted(
        &mut self,
        q: char,
        ch: char,
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    ) {
        if q == '"' && ch == '\\' {
            if let Some(esc) = chars.next_if(|&c| c == '"' || c == '\\') {
                self.cur.push(esc);
                return;
            }
        }
        if ch == q {
            self.quote = None;
        } else {
            self.cur.push(ch);
        }
    }

    fn step_unquoted(&mut self, ch: char, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        if ch == '\\' {
            if let Some(esc) =
                chars.next_if(|&c| c.is_ascii_whitespace() || matches!(c, '\'' | '"'))
            {
                self.cur.push(esc);
                self.in_word = true;
                return;
            }
        }
        if matches!(ch, '\'' | '"') {
            self.quote = Some(ch);
            self.in_word = true;
        } else if ch.is_ascii_whitespace() {
            if self.in_word {
                self.words.push(mem::take(&mut self.cur));
                self.in_word = false;
            }
        } else {
            self.cur.push(ch);
            self.in_word = true;
        }
    }
}

fn split_stage_words(stage: &str) -> Vec<String> {
    let cleaned = stage
        .trim()
        .trim_start_matches(|c: char| matches!(c, '(' | '{' | '!') || c.is_ascii_whitespace())
        .trim_end_matches(|c: char| matches!(c, ')' | '}') || c.is_ascii_whitespace());
    let mut scanner = WordScanner::default();
    let mut chars = cleaned.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = scanner.quote {
            scanner.step_quoted(q, ch, &mut chars);
        } else {
            scanner.step_unquoted(ch, &mut chars);
        }
    }
    if scanner.in_word {
        scanner.words.push(scanner.cur);
    }
    scanner.words
}

fn is_env_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn redir_skip_count(word: &str) -> usize {
    let stripped = word.trim_start_matches(|c: char| c.is_ascii_digit());
    let Some(rest) = stripped
        .strip_prefix(">>")
        .or_else(|| stripped.strip_prefix("&>"))
        .or_else(|| stripped.strip_prefix(['>', '<']))
    else {
        return 0;
    };
    if rest.is_empty() {
        2
    } else {
        1
    }
}

fn normalize_exe_name(word: &str) -> String {
    let base = executable_basename(word).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    base
}

fn wrapper_flag_step(exe: &str, tok: &str) -> usize {
    if exe == "env" && is_env_assignment(tok) {
        return 1;
    }
    if !tok.starts_with('-') {
        return 0;
    }
    let takes_arg = WRAPPER_VALUE_OPTS
        .iter()
        .any(|(name, opts)| *name == exe && opts.contains(&tok));
    if takes_arg {
        2
    } else {
        1
    }
}

fn advance_wrapper_flags(exe: &str, words: &[String], idx: &mut usize) {
    *idx += 1;
    while *idx < words.len() {
        let tok = words[*idx].as_str();
        if tok == "--" {
            *idx += 1;
            break;
        }
        let step = wrapper_flag_step(exe, tok);
        if step == 0 {
            break;
        }
        *idx += step;
    }
    if exe == "timeout" && *idx < words.len() {
        *idx += 1;
    }
}

fn try_advance_command_builtin(words: &[String], idx: &mut usize) -> Option<bool> {
    let mut scan = *idx + 1;
    while scan < words.len() && words[scan].starts_with('-') && words[scan] != "--" {
        if matches!(words[scan].as_str(), "-v" | "-V") {
            return None;
        }
        scan += 1;
    }
    advance_wrapper_flags("command", words, idx);
    Some(true)
}

fn try_advance_run_wrapper(words: &[String], idx: &mut usize) -> bool {
    let mut scan = *idx + 1;
    while scan < words.len() && words[scan].starts_with('-') {
        scan += 1;
    }
    if words.get(scan).map(String::as_str) != Some("run") {
        return false;
    }
    *idx = scan;
    advance_wrapper_flags("run", words, idx);
    true
}

fn try_advance_wrapper(exe: &str, words: &[String], idx: &mut usize) -> Option<bool> {
    if exe == "command" {
        return try_advance_command_builtin(words, idx);
    }
    if SIMPLE_WRAPPERS.contains(&exe) {
        advance_wrapper_flags(exe, words, idx);
        return Some(true);
    }
    Some(RUN_WRAPPERS.contains(&exe) && try_advance_run_wrapper(words, idx))
}

fn classify_stage(stage: &str) -> u8 {
    let words = split_stage_words(stage);
    let mut idx = 0usize;
    while idx < words.len() {
        if is_env_assignment(&words[idx]) {
            idx += 1;
            continue;
        }
        let skip = redir_skip_count(&words[idx]);
        if skip > 0 {
            idx = (idx + skip).min(words.len());
            continue;
        }
        let exe = normalize_exe_name(&words[idx]);
        match try_advance_wrapper(&exe, &words, &mut idx) {
            None => return 0,
            Some(true) => continue,
            Some(false) => return classify_command_head(&exe, &words[idx + 1..]),
        }
    }
    0
}

fn classify_command_head(exe: &str, args: &[String]) -> u8 {
    if let Some(&(_, bit)) = DIRECT_RUNNERS.iter().find(|&&(name, _)| name == exe) {
        return bit;
    }
    if JS_PKG_RUNNERS.contains(&exe) {
        return classify_js_pkg_runner(exe, args);
    }
    if is_python_exe(exe) {
        return classify_python(args);
    }
    match exe {
        "cargo" => classify_cargo(args),
        "go" => u8::from(args.first().map(String::as_str) == Some("test")) * RUNNER_GO,
        "node" => u8::from(classify_js_target(args)) * RUNNER_JS,
        _ => 0,
    }
}

fn classify_cargo(args: &[String]) -> u8 {
    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok.starts_with('+') {
            i += 1;
        } else if tok.starts_with('-') {
            i += if CARGO_VALUE_OPTS.contains(&tok) {
                2
            } else {
                1
            };
        } else {
            return u8::from(matches!(tok, "test" | "t" | "nextest")) * RUNNER_CARGO;
        }
    }
    0
}

fn is_python_exe(exe: &str) -> bool {
    exe == "py"
        || exe
            .strip_prefix("python")
            .is_some_and(|r| r.is_empty() || r.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

fn classify_python(args: &[String]) -> u8 {
    let mut i = 0usize;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "-m" {
            return match args.get(i + 1).map(String::as_str) {
                Some("pytest") => RUNNER_PYTEST,
                Some("unittest") => RUNNER_UNITTEST,
                _ => 0,
            };
        }
        if tok == "-c" || !tok.starts_with('-') {
            return 0;
        }
        i += if PYTHON_VALUE_OPTS.contains(&tok) {
            2
        } else {
            1
        };
    }
    0
}

fn classify_js_pkg_runner(exe: &str, args: &[String]) -> u8 {
    let Some(i) = args.iter().position(|a| !a.starts_with('-')) else {
        return 0;
    };
    let is_js = match args[i].as_str() {
        "test" | "jest" | "vitest" => true,
        "t" => exe == "npm",
        "run" => args
            .get(i + 1)
            .is_some_and(|s| s == "test" || s.starts_with("test:") || s.starts_with("test-")),
        "exec" | "dlx" => classify_js_target(&args[i + 1..]),
        _ => false,
    };
    u8::from(is_js) * RUNNER_JS
}

fn classify_js_target(args: &[String]) -> bool {
    let Some(target) = args
        .iter()
        .find(|a| a.as_str() != "--" && !a.starts_with('-'))
    else {
        return false;
    };
    let name = normalize_exe_name(target);
    let stem = name
        .strip_suffix(".mjs")
        .or_else(|| name.strip_suffix(".cjs"))
        .or_else(|| name.strip_suffix(".js"))
        .unwrap_or(&name);
    matches!(stem, "jest" | "vitest")
}

type RunnerCheck = (u8, fn(&str) -> bool);

fn segment_reports_failure(seg: &str, runners: u8) -> bool {
    let trimmed = strip_leading_timestamp(seg);
    if trimmed.is_empty() {
        return false;
    }
    const CHECKS: &[RunnerCheck] = &[
        (RUNNER_CARGO, cargo_line_failed),
        (RUNNER_PYTEST, pytest_line_failed),
        (RUNNER_JS, js_line_failed),
        (RUNNER_GO, go_line_failed),
        (RUNNER_UNITTEST, unittest_line_failed),
    ];
    CHECKS
        .iter()
        .any(|&(bit, check)| (runners & bit) != 0 && check(trimmed))
}

fn cargo_line_failed(trimmed: &str) -> bool {
    trimmed.starts_with("test result: FAILED.")
        || (trimmed.starts_with("Summary [") && count_before_keyword(trimmed, "failed") > 0)
}

fn pytest_line_failed(trimmed: &str) -> bool {
    trimmed.starts_with("===") && {
        let body = trimmed.trim_matches(|c: char| c == '=' || c.is_ascii_whitespace());
        count_before_keyword(body, "failed")
            .saturating_add(count_before_keyword(body, "error"))
            .saturating_add(count_before_keyword(body, "errors"))
            > 0
    }
}

fn js_line_failed(trimmed: &str) -> bool {
    strip_label_prefix(trimmed, &["Tests", "Test Suites", "Test Files"])
        .is_some_and(|rest| count_before_keyword(rest, "failed") > 0)
}

fn go_line_failed(trimmed: &str) -> bool {
    trimmed.starts_with("--- FAIL:") || trimmed.starts_with("FAIL\t")
}

fn unittest_line_failed(trimmed: &str) -> bool {
    trimmed
        .strip_prefix("FAILED (")
        .and_then(|rest| rest.split_once(')'))
        .is_some_and(|(inner, _)| parse_unittest_counts(inner).0 > 0)
}

fn strip_label_prefix<'a>(trimmed: &'a str, labels: &[&str]) -> Option<&'a str> {
    for label in labels {
        let Some(rest) = trimmed.strip_prefix(label) else {
            continue;
        };
        if let Some(after) = rest.strip_prefix(':') {
            return Some(after);
        }
        if rest.as_bytes().first().is_some_and(u8::is_ascii_whitespace) {
            return Some(rest);
        }
    }
    None
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse::<u64>().ok())
        .flatten()
}

fn count_before_keyword(text: &str, keyword: &str) -> u64 {
    let mut total = 0u64;
    let mut prev: Option<u64> = None;
    for raw in text.split(|c: char| {
        c.is_ascii_whitespace() || matches!(c, ',' | ';' | '|' | '(' | ')' | '[' | ']' | '=' | ':')
    }) {
        let tok = raw.trim_end_matches('.');
        if tok.is_empty() {
            continue;
        }
        if tok.eq_ignore_ascii_case(keyword) {
            total = total.saturating_add(prev.take().unwrap_or(0));
        } else {
            prev = parse_ascii_u64(tok);
        }
    }
    total
}

fn parse_unittest_counts(inner: &str) -> (u64, u64) {
    let (mut failed, mut skipped) = (0u64, 0u64);
    for part in inner.split(',') {
        let Some((key, val)) = part.split_once('=') else {
            continue;
        };
        let Some(n) = parse_ascii_u64(val.trim()) else {
            continue;
        };
        match key.trim() {
            "failures" | "errors" | "unexpected successes" => failed = failed.saturating_add(n),
            "skipped" => skipped = skipped.saturating_add(n),
            _ => {}
        }
    }
    (failed, skipped)
}

#[cfg(test)]
#[path = "test_summary_tests.rs"]
mod tests;
