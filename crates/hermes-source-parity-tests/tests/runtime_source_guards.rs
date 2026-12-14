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

fn scan_code_braces(line: &str, state: &mut BraceScanState, depth: &mut usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut saw_open = false;
    while i < bytes.len() {
        if let Some(next) = advance_in_literal_or_comment(bytes, i, state) {
            i = next;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            break;
        }
        if let Some(next) = try_enter_literal_or_comment(bytes, i, state) {
            i = next;
            continue;
        }
        match bytes[i] {
            b'{' => {
                *depth += 1;
                saw_open = true;
            }
            b'}' => *depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    saw_open
}

fn strip_cfg_test_blocks(text: &str, cfg_test: &Regex) -> String {
    let mut out = String::with_capacity(text.len());
    let mut state = BraceScanState::default();
    let mut skip_pending = false;
    let mut brace_depth: usize = 0;
    for line in text.lines() {
        let mut keep = true;
        if brace_depth > 0 {
            keep = false;
            scan_code_braces(line, &mut state, &mut brace_depth);
        } else if skip_pending {
            keep = false;
            let saw_open = scan_code_braces(line, &mut state, &mut brace_depth);
            if saw_open
                || (brace_depth == 0
                    && !state.in_string
                    && state.raw_hashes.is_none()
                    && state.block_comment_depth == 0
                    && line.contains(';'))
            {
                skip_pending = false;
            }
        } else if cfg_test.is_match(line) {
            keep = false;
            skip_pending = true;
            state = BraceScanState::default();
        }
        if keep {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

#[test]
fn strip_cfg_test_blocks_preserves_production_code_after_inline_tests() {
    let cfg_test = Regex::new(r"(?m)^\s*#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]").unwrap();
    let sample = r##"fn before() { a.lock_or_recover(); }
#[cfg(test)]
mod tests {
    const OPEN: &str = "{";
    const RAW: &str = r#"{{"#;
    const CH: char = '{';
    // comment with {
    /* block comment with { */
    fn helper() { b.lock().unwrap(); }
}
fn after() { c.lock().unwrap(); }
"##;
    let stripped = strip_cfg_test_blocks(sample, &cfg_test);
    assert!(!stripped.contains("b.lock().unwrap()"));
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
