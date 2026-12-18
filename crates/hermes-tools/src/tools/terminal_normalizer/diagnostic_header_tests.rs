use super::*;

#[test]
fn returns_none_for_empty_or_plain_outputs() {
    assert_eq!(summarize_diagnostic_header(""), None);
    assert_eq!(
        summarize_diagnostic_header("step 1 ok\nstep 2 ok\nfinished cleanly\n"),
        None
    );
    assert_eq!(
        summarize_diagnostic_header("--- a.rs\n+++ b.rs\nno hunk here\n"),
        None
    );
    assert_eq!(
        summarize_diagnostic_header("+++ orphan.rs\n@@ -1 +1 @@\n+line\nTest Suites: 0 total\n"),
        None
    );
}

#[test]
fn summarizes_git_and_plain_unified_diffs_accurately() {
    let git_diff = [
        "diff --git a/src/a.rs b/src/a.rs",
        "index 1111111..2222222 100644",
        "--- a/src/a.rs",
        "+++ b/src/a.rs",
        "@@ -1,3 +1,4 @@",
        " context",
        "--- old comment",
        "-removed line",
        "+error: patched literal inside diff",
        "+test result: FAILED. 0 passed; 1 failed",
        "",
        "\\ No newline at end of file",
        "non-diff trailer exits hunk",
        "+not counted outside hunk",
        "diff --git a/src/b.rs b/src/b.rs",
        "rename from src/old.rs",
        "rename to src/b.rs",
        "diff --git a/src/c.rs b/src/c.rs",
        "--- a/src/c.rs",
        "+++ b/src/c.rs",
        "@@ -10,2 +10,2 @@",
        "-old c",
        "+new c",
    ]
    .join("\n");
    assert_eq!(
        summarize_diagnostic_header(&git_diff),
        Some("[diff: 3F +3/-3]".to_string())
    );
}

#[test]
fn summarizes_plain_unified_diffs_without_git_headers() {
    let plain_diff = [
        "--- a.txt",
        "+++ b.txt",
        "@@ -1,2 +1,3 @@",
        "-old",
        "+new 1",
        "+new 2",
        "--- c.txt",
        "+++ d.txt",
        "@@ -5 +5 @@",
        "-x",
    ]
    .join("\n");
    assert_eq!(
        summarize_diagnostic_header(&plain_diff),
        Some("[diff: 2F +2/-2]".to_string())
    );
}

#[test]
fn summarizes_cargo_and_pytest_test_outputs() {
    let cargo_multi = [
        "warning: unused variable `x`",
        "test result: ok. 10 passed; 0 failed; 1 ignored; 0 measured",
        "test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured",
    ]
    .join("\n");
    assert_eq!(
        summarize_diagnostic_header(&cargo_multi),
        Some("[tests: 12 passed, 2 failed, 1 skipped]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("test result: FAILED. 12 passed; 2 failed; 0 ignored\n"),
        Some("[tests: 12 passed, 2 failed]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header(
            "Summary [   0.312s] 1 test run: 1 passed, 0 failed, 0 skipped\n"
        ),
        Some("[tests: 1 passed, 0 failed]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header(
            "Summary [   0.500s] 6 tests run: 4 passed, 1 failed, 1 skipped\n"
        ),
        Some("[tests: 4 passed, 1 failed, 1 skipped]".to_string())
    );
    let pytest =
        "=== test session starts ===\n=== 2 failed, 1 error, 5 passed, 1 skipped in 0.4s ===\n";
    assert_eq!(
        summarize_diagnostic_header(pytest),
        Some("[tests: 5 passed, 3 failed, 1 skipped]".to_string())
    );
}

#[test]
fn summarizes_js_go_and_unittest_outputs() {
    let jest_both =
        "Test Suites: 1 failed, 2 passed, 3 total\nTests:       2 failed, 12 passed, 14 total\n";
    assert_eq!(
        summarize_diagnostic_header(jest_both),
        Some("[tests: 12 passed, 2 failed]".to_string())
    );
    let jest_suites = "Test Suites: 1 failed, 2 passed, 3 total\nTests:       0 total\n";
    assert_eq!(
        summarize_diagnostic_header(jest_suites),
        Some("[tests: 2 passed, 1 failed]".to_string())
    );
    let vitest =
        " Test Files  1 failed | 1 passed (2)\n      Tests  2 failed | 8 passed | 1 skipped (11)\n";
    assert_eq!(
        summarize_diagnostic_header(vitest),
        Some("[tests: 8 passed, 2 failed, 1 skipped]".to_string())
    );

    let go_verbose =
        "--- PASS: TestA\n--- PASS: TestB\n--- FAIL: TestC\n--- SKIP: TestD\nFAIL\tpkg\t0.02s\n";
    assert_eq!(
        summarize_diagnostic_header(go_verbose),
        Some("[tests: 2 passed, 1 failed, 1 skipped]".to_string())
    );
    let go_pkgs = "ok  \tpkg/a\t0.01s\nok\tpkg/b\t0.02s\nFAIL\tpkg/c\t0.03s\n";
    assert_eq!(
        summarize_diagnostic_header(go_pkgs),
        Some("[tests: 2 passed, 1 failed]".to_string())
    );
}

#[test]
fn summarizes_unittest_outputs_and_ignores_malformed_lines() {
    assert_eq!(
        summarize_diagnostic_header("Ran 1 test in 0.001s\n\nOK\n"),
        Some("[tests: 1 passed, 0 failed]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("Ran 10 tests in 0.02s\n\nOK (skipped=2)\n"),
        Some("[tests: 8 passed, 0 failed, 2 skipped]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header(
            "Ran 14 tests in 0.03s\n\nFAILED (failures=1, errors=1, skipped=1)\n"
        ),
        Some("[tests: 11 passed, 2 failed, 1 skipped]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("FAILED (failures=2)\n"),
        Some("[tests: 0 passed, 2 failed]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header(
            "Ran abc tests in 0.1s\nRan 3 items\nOK (unclosed\nFAILED (failures=0)\n"
        ),
        None
    );
}

#[test]
fn summarizes_rust_and_multi_compiler_build_outputs() {
    let cargo_build = [
        "Compiling app v0.1.0",
        "warning: unused variable: `y`",
        "warning[unused_imports]: unused import",
        "Compiling...\r[2026-12-18T10:00:00Z] error[E0382]: borrow of moved value: `x`",
        "error: mismatched types",
        "warning: `app` (bin \"app\") generated 2 warnings",
        "error: could not compile `app` (bin \"app\") due to 2 previous errors",
        "error: aborting due to 2 previous errors",
    ]
    .join("\n");
    assert_eq!(
        summarize_diagnostic_header(&cargo_build),
        Some("[build: 2E 2W | first: error[E0382]: borrow of moved value: `x`]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("warning: deprecated item\nwarning: dead code\n"),
        Some("[build: 0E 2W | first: warning: deprecated item]".to_string())
    );
    let multi_compiler = [
        "src/main.c:42:10: fatal error: missing.h: No such file",
        "src/main.c:18:9: warning: unused parameter",
        "src/app.ts(10,5): error TS2322: Type mismatch",
        "src/app.ts:10:5 - error TS2322: Type mismatch",
        "src/app.ts:10:5 - warning TS6133: unused var",
        "src/app.py:12: error: Incompatible types",
        "fatal error: top-level abort",
    ]
    .join("\n");
    assert_eq!(
        summarize_diagnostic_header(&multi_compiler),
        Some(
            "[build: 5E 2W | first: src/main.c:42:10: fatal error: missing.h: No such file]"
                .to_string()
        )
    );
}

#[test]
fn truncates_long_utf8_build_excerpts_and_rejects_non_compiler_prose() {
    let long_err = format!("error[E0382]: {}", "🦀".repeat(25));
    let badge = summarize_diagnostic_header(&long_err).expect("long error should produce badge");
    assert!(
        badge.starts_with("[build: 1E 0W | first: error[E0382]: "),
        "unexpected badge prefix: {badge}"
    );
    assert!(
        badge.ends_with("...]"),
        "truncated badge must end with ...]"
    );
    let excerpt = badge
        .strip_prefix("[build: 1E 0W | first: ")
        .and_then(|s| s.strip_suffix(']'))
        .expect("badge format should match");
    assert!(
        excerpt.len() <= 60,
        "excerpt byte length {} must stay <= 60",
        excerpt.len()
    );
    assert_eq!(
        summarize_diagnostic_header("{\"msg\": \"fatal error: quota\"}\nplain: error: ignored\n"),
        None
    );
}
