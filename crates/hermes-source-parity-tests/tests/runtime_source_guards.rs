//! Source guards for the Rust runtime: no placeholder markers and no Python
//! execution paths. `scripts/check-runtime-placeholders.sh` and
//! `scripts/check-rust-runtime-no-python.sh` run these tests.
//!
//! Files are those `git ls-files --cached --others --exclude-standard` lists,
//! the set ripgrep searched when the guards were shell scripts.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;

const THIS_FILE: &str = "crates/hermes-source-parity-tests/tests/runtime_source_guards.rs";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_files(root: &Path, dirs: &[&str]) -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(dirs)
        .output()
        .expect("run git ls-files");
    assert!(output.status.success(), "git ls-files failed: {output:?}");
    String::from_utf8(output.stdout)
        .expect("git paths are UTF-8")
        .split('\0')
        .filter(|path| !path.is_empty() && *path != THIS_FILE)
        .map(str::to_owned)
        .collect()
}

/// Every `path:line: text` in `files` that `pattern` matches. A listed file
/// that no longer exists (deleted, not yet staged) is skipped.
fn hits(root: &Path, files: &[String], pattern: &Regex) -> Vec<String> {
    let mut found = Vec::new();
    for path in files {
        let bytes = match fs::read(root.join(path)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => panic!("could not read runtime source {path}: {error}"),
        };
        let text = String::from_utf8_lossy(&bytes);
        for (index, line) in text.lines().enumerate() {
            if pattern.is_match(line) {
                found.push(format!("{path}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    found
}

fn assert_clean(what: &str, found: Vec<String>) {
    assert!(found.is_empty(), "{what} detected:\n{}", found.join("\n"));
}

#[test]
#[should_panic(expected = "could not read runtime source")]
fn a_runtime_source_read_error_fails_the_guard() {
    let pattern = Regex::new("unused pattern").unwrap();
    hits(&repo_root(), &["crates".to_owned()], &pattern);
}

#[test]
fn runtime_has_no_placeholder_markers() {
    let root = repo_root();
    let pattern = Regex::new(
        r"(?i)not yet implemented|TODO: implement|unimplemented!\(|todo!\(|placeholder summary|stub-only|placeholder that records the join intent|minimal stub LLM",
    )
    .unwrap();
    let files: Vec<String> = repo_files(&root, &["crates", "scripts"])
        .into_iter()
        .filter(|path| !path.split('/').any(|part| part == "tests"))
        .collect();
    assert_clean("Runtime placeholder markers", hits(&root, &files, &pattern));
}

#[test]
fn rust_runtime_spawns_no_python() {
    let root = repo_root();
    let crates = repo_files(&root, &["crates"]);
    let spawn = Regex::new(
        r#"Command::new\("python|tokio::process::Command::new\("python|std::process::Command::new\("python"#,
    )
    .unwrap();
    assert_clean(
        "Rust runtime Python process spawns",
        hits(&root, &crates, &spawn),
    );
    let reference = Regex::new(
        r"agent_orchestration\.py|scripts/agent_orchestration\.py|HERMES_CONTEXTLATTICE_ORCH_SCRIPT|HERMES_KANBAN_CONTEXTLATTICE_SCRIPT",
    )
    .unwrap();
    assert_clean(
        "Rust runtime Python ContextLattice script references",
        hits(&root, &crates, &reference),
    );
    let python_default = Regex::new(
        r#"default: 'python'|default": "python"|Supports Python|primarily Python|run Python|py_compile"#,
    )
    .unwrap();
    let code_execution = [
        "crates/hermes-tools/src/tools/code_execution.rs".to_owned(),
        "crates/hermes-tools/src/backends/code_execution.rs".to_owned(),
    ];
    assert_clean(
        "Python-default code execution contract",
        hits(&root, &code_execution, &python_default),
    );
}

fn is_production_rust_file(path: &str) -> bool {
    if !path.ends_with(".rs") {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts
        .iter()
        .any(|part| matches!(*part, "tests" | "benches" | "examples"))
    {
        return false;
    }
    let name = parts.last().copied().unwrap_or_default();
    !(name == "tests.rs"
        || name.ends_with("_tests.rs")
        || name.ends_with("_test.rs")
        || name.starts_with("tests_")
        || name.starts_with("test_")
        || name.ends_with("_coverage_gen.rs"))
}

#[derive(Default)]
struct BraceScanState {
    in_string: bool,
    raw_hashes: Option<usize>,
    block_comment_depth: usize,
}

fn advance_in_literal_or_comment(
    bytes: &[u8],
    i: usize,
    state: &mut BraceScanState,
) -> Option<usize> {
    if state.block_comment_depth > 0 {
        if bytes[i..].starts_with(b"/*") {
            state.block_comment_depth += 1;
            return Some(i + 2);
        }
        if bytes[i..].starts_with(b"*/") {
            state.block_comment_depth -= 1;
            return Some(i + 2);
        }
        return Some(i + 1);
    }
    if let Some(hashes) = state.raw_hashes {
        if bytes[i] == b'"'
            && bytes[i + 1..].len() >= hashes
            && bytes[i + 1..i + 1 + hashes].iter().all(|b| *b == b'#')
        {
            state.raw_hashes = None;
            return Some(i + 1 + hashes);
        }
        return Some(i + 1);
    }
    if state.in_string {
        if bytes[i] == b'\\' {
            return Some(i + 2);
        }
        if bytes[i] == b'"' {
            state.in_string = false;
        }
        return Some(i + 1);
    }
    None
}

fn try_enter_literal_or_comment(
    bytes: &[u8],
    i: usize,
    state: &mut BraceScanState,
) -> Option<usize> {
    if bytes[i..].starts_with(b"/*") {
        state.block_comment_depth = 1;
        return Some(i + 2);
    }
    if bytes[i] == b'r' {
        let mut j = i + 1;
        while j < bytes.len() && bytes[j] == b'#' {
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'"' {
            state.raw_hashes = Some(j - i - 1);
            return Some(j + 1);
        }
    }
    if bytes[i] == b'"' {
        state.in_string = true;
        return Some(i + 1);
    }
    if bytes[i] == b'\'' {
        if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
            return Some(i + 4);
        }
        if i + 2 < bytes.len() && bytes[i + 2] == b'\'' {
            return Some(i + 3);
        }
    }
    None
}

fn blank_range(out: &mut [u8], start: usize, end: usize) {
    for b in &mut out[start..end] {
        if *b != b'\n' {
            *b = b' ';
        }
    }
}

fn step_skipped_token(
    bytes: &[u8],
    i: usize,
    state: &mut BraceScanState,
    skip_pending: &mut bool,
    brace_depth: &mut usize,
) -> usize {
    if let Some(next) = advance_in_literal_or_comment(bytes, i, state) {
        return next.min(bytes.len());
    }
    if bytes[i..].starts_with(b"//") {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j] != b'\n' {
            j += 1;
        }
        return j;
    }
    if let Some(next) = try_enter_literal_or_comment(bytes, i, state) {
        return next.min(bytes.len());
    }
    match bytes[i] {
        b'{' => {
            *brace_depth += 1;
            *skip_pending = false;
        }
        b'}' => *brace_depth = brace_depth.saturating_sub(1),
        b';' if *skip_pending && *brace_depth == 0 => *skip_pending = false,
        _ => {}
    }
    i + 1
}

fn strip_cfg_test_blocks(text: &str, cfg_test: &Regex) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut attr_ranges = cfg_test
        .find_iter(text)
        .map(|m| (m.start(), m.end()))
        .peekable();
    let mut state = BraceScanState::default();
    let mut skip_pending = false;
    let mut brace_depth: usize = 0;
    let mut i = 0;
    while i < bytes.len() {
        while attr_ranges.peek().is_some_and(|&(s, _)| s < i) {
            attr_ranges.next();
        }
        if !skip_pending && brace_depth == 0 {
            if let Some(&(s, e)) = attr_ranges.peek() {
                if s == i {
                    attr_ranges.next();
                    blank_range(&mut out, s, e);
                    skip_pending = true;
                    state = BraceScanState::default();
                    i = e;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        let next = step_skipped_token(bytes, i, &mut state, &mut skip_pending, &mut brace_depth);
        blank_range(&mut out, i, next);
        i = next;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn strip_cfg_test_blocks_preserves_production_code_after_inline_tests() {
    let cfg_test = Regex::new(r"(?m)^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]").unwrap();
    let sample = r##"fn before() { a.lock_or_recover(); }
#[cfg(test)]
// comment with ; should not terminate skip_pending
mod tests {
    const OPEN: &str = "{";
    const RAW: &str = r#"{{"#;
    const CH: char = '{';
    // comment with {
    /* block comment with { */
    fn helper() { b.lock().unwrap(); }
} fn same_line_after() { d.lock().unwrap(); }
fn after() { c.lock().unwrap(); }
"##;
    let stripped = strip_cfg_test_blocks(sample, &cfg_test);
    assert!(!stripped.contains("b.lock().unwrap()"));
    assert!(stripped.contains("d.lock().unwrap()"));
    assert!(stripped.contains("c.lock().unwrap()"));
}

#[test]
fn production_rust_uses_no_panicking_lock_unwrap() {
    let root = repo_root();
    let cfg_test = Regex::new(r"(?m)^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]").unwrap();
    let panicking_lock =
        Regex::new(r"\.(lock|read|write)\(\)\s*\.\s*(unwrap|expect)\s*\(").unwrap();
    let mut found = Vec::new();
    for path in repo_files(&root, &["crates"])
        .into_iter()
        .filter(|path| is_production_rust_file(path))
    {
        let Ok(text) = fs::read_to_string(root.join(&path)) else {
            continue;
        };
        let prod = strip_cfg_test_blocks(&text, &cfg_test);
        for m in panicking_lock.find_iter(&prod) {
            let line = prod[..m.start()].bytes().filter(|b| *b == b'\n').count() + 1;
            found.push(format!("{path}:{line}: {}", m.as_str().replace('\n', " ")));
        }
    }
    assert_clean("Production panicking lock unwrap/expect", found);
}
