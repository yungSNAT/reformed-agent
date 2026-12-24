//! Exit-0 masked test-failure detection and shared runner summary parsers.

use std::mem;

use super::parse::{
    executable_basename, split_unquoted_pipes, split_unquoted_statements, strip_leading_timestamp,
    strip_line_continuations,
};

#[path = "diagnostic_header.rs"]
mod diagnostic_header;

pub use diagnostic_header::summarize_diagnostic_header;

/// Non-mutating warning banner prepended when a test command exits 0 yet reports failures.
pub const HIDDEN_TEST_FAILURE_BANNER: &str =
    "[warning: command exited 0 but test output reported failures]";

const RUNNER_CARGO: u8 = 1;
const RUNNER_PYTEST: u8 = 1 << 1;
const RUNNER_JS: u8 = 1 << 2;
const RUNNER_GO: u8 = 1 << 3;
const RUNNER_UNITTEST: u8 = 1 << 4;

const SIMPLE_WRAPPERS: &[&str] = &[
    "command", "env", "timeout", "sudo", "nice", "time", "nohup", "exec", "rtk", "stdbuf",
    "setsid", "npx", "pnpx", "bunx",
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
    ("exec", &["-a"]),
    (
        "js_exec",
        &["-p", "--package", "-c", "--call", "-w", "--workspace"],
    ),
    ("dlx", &["-p", "--package"]),
    (
        "run",
        &[
            "--with",
            "-p",
            "--python",
            "--directory",
            "-C",
            "--project",
            "--group",
            "--extra",
            "--package",
            "-w",
        ],
    ),
    ("npm", &["--prefix", "-w", "--workspace", "--userconfig"]),
    ("pnpm", &["-C", "--dir", "-F", "--filter"]),
    ("yarn", &["--cwd"]),
    (
        "node",
        &[
            "-C",
            "--conditions",
            "-r",
            "--require",
            "--import",
            "--loader",
            "--experimental-loader",
        ],
    ),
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

const SHELL_KEYWORDS: &[&str] = &["if", "elif", "then", "else", "do", "while", "until", "!"];

fn detect_invoked_runners(command: &str) -> u8 {
    let normalized = strip_line_continuations(command);
    let Some(stmts) = split_unquoted_statements(&normalized) else {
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
        .strip_prefix("&>>")
        .or_else(|| stripped.strip_prefix("<<<"))
        .or_else(|| stripped.strip_prefix("<<-"))
        .or_else(|| stripped.strip_prefix(">>"))
        .or_else(|| stripped.strip_prefix("<<"))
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

fn skip_flags<'a>(exe: &str, mut words: &'a [String]) -> &'a [String] {
    let value_opts = WRAPPER_VALUE_OPTS
        .iter()
        .find_map(|&(name, opts)| (name == exe).then_some(opts))
        .unwrap_or_default();
    while let [word, rest @ ..] = words {
        let tok = word.as_str();
        if tok == "--" {
            return rest;
        }
        if (exe == "command" && matches!(tok, "-v" | "-V" | "-pv" | "-pV" | "-vp" | "-Vp"))
            || (exe == "node"
                && (matches!(
                    tok,
                    "-" | "-e" | "-p" | "-pe" | "-ep" | "--eval" | "--print"
                ) || tok.starts_with("--eval=")
                    || tok.starts_with("--print=")))
        {
            return &[];
        }
        if !(tok.starts_with('-') || (exe == "env" && is_env_assignment(tok))) {
            break;
        }
        words = if value_opts.contains(&tok) {
            rest.get(1..).unwrap_or_default()
        } else {
            rest
        };
    }
    words
}

fn classify_stage(stage: &str) -> u8 {
    let words = split_stage_words(stage);
    let mut remaining = words.as_slice();
    while let [word, args @ ..] = remaining {
        remaining = args;
        if is_env_assignment(word) || SHELL_KEYWORDS.contains(&word.as_str()) {
            continue;
        }
        match redir_skip_count(word) {
            1 => continue,
            2 => {
                remaining = args.get(1..).unwrap_or_default();
                continue;
            }
            _ => {}
        }
        let exe = normalize_exe_name(word);
        if SIMPLE_WRAPPERS.contains(&exe.as_str()) {
            remaining = skip_flags(&exe, args);
            if exe == "timeout" {
                remaining = remaining.get(1..).unwrap_or_default();
            }
        } else if RUN_WRAPPERS.contains(&exe.as_str()) {
            let [command, rest @ ..] = skip_flags("run", args) else {
                return 0;
            };
            if command != "run" {
                return 0;
            }
            remaining = skip_flags("run", rest);
        } else {
            return classify_command_head(&exe, args);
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
        "node" => u8::from(classify_js_target(skip_flags(exe, args))) * RUNNER_JS,
        _ => 0,
    }
}

fn classify_cargo(args: &[String]) -> u8 {
    let mut args = args.iter().map(String::as_str);
    while let Some(tok) = args.next() {
        if tok.starts_with('+') {
            continue;
        }
        if !tok.starts_with('-') {
            return match tok {
                "test" | "t" | "nextest" => RUNNER_CARGO,
                _ => 0,
            };
        }
        if CARGO_VALUE_OPTS.contains(&tok) {
            args.next();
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
    let mut args = args.iter().map(String::as_str);
    while let Some(tok) = args.next() {
        if tok == "-m" {
            return match args.next() {
                Some("pytest") => RUNNER_PYTEST,
                Some("unittest") => RUNNER_UNITTEST,
                _ => 0,
            };
        }
        if tok == "-" || tok == "--" || tok.starts_with("-c") || !tok.starts_with('-') {
            return 0;
        }
        if PYTHON_VALUE_OPTS.contains(&tok) {
            args.next();
        }
    }
    0
}

fn classify_js_pkg_runner(exe: &str, args: &[String]) -> u8 {
    let [command, rest @ ..] = skip_flags(exe, args) else {
        return 0;
    };
    let is_js = match command.as_str() {
        "test" | "jest" | "vitest" => true,
        "t" => exe == "npm",
        "run" => rest
            .first()
            .is_some_and(|s| s == "test" || s.starts_with("test:") || s.starts_with("test-")),
        "exec" => classify_js_target(skip_flags("js_exec", rest)),
        "dlx" => classify_js_target(skip_flags("dlx", rest)),
        _ => false,
    };
    u8::from(is_js) * RUNNER_JS
}

fn classify_js_target(args: &[String]) -> bool {
    let Some(target) = args.first() else {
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
        || nextest_counts(trimmed, true).is_some_and(|(_, failed, _)| failed > 0)
}

fn nextest_counts(line: &str, include_stress: bool) -> Option<(u64, u64, u64)> {
    let (_, run) = line.strip_prefix("Summary [")?.split_once("] ")?;
    let (runs, rest) = run.trim_start().split_once(' ')?;
    // A fail-fast summary reports completed/total instead of a single count.
    if let Some((completed, total)) = runs.split_once('/') {
        parse_ascii_u64(completed)?;
        parse_ascii_u64(total)?;
    } else {
        parse_ascii_u64(runs)?;
    }
    let (unit, counts) = rest.split_once(": ")?;
    match unit {
        "test run" | "tests run" => {}
        // A failed iteration warrants a warning but is not a test count.
        "stress run iteration" | "stress run iterations" if include_stress => {}
        _ => return None,
    }
    let extra = counts.split(',').filter_map(|item| {
        let (count, status) = item.trim().split_once(' ')?;
        matches!(status, "timed out" | "exec failed")
            .then(|| parse_ascii_u64(count))
            .flatten()
    });
    Some((
        count_before_keyword(counts, "passed"),
        extra.fold(count_before_keyword(counts, "failed"), u64::saturating_add),
        count_before_keyword(counts, "skipped"),
    ))
}

fn pytest_line_failed(trimmed: &str) -> bool {
    diagnostic_header::pytest_counts(trimmed).is_some_and(|(_, failed, _)| failed > 0)
}

fn js_line_failed(trimmed: &str) -> bool {
    diagnostic_header::js_counts(trimmed, &["Tests", "Test Suites", "Test Files"])
        .is_some_and(|(_, failed, _)| failed > 0)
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

#[cfg(test)]
#[path = "nextest_tests.rs"]
mod nextest_tests;
