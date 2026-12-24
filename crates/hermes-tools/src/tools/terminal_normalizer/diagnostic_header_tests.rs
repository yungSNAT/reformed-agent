use super::*;

#[test]
fn returns_none_for_empty_or_plain_outputs() {
    for prose in [
        "Summary [pending] 2 failed",
        "retrying tests run: 2 failed",
        "step 1: error: reported by server",
        "note: status: warning: needs review",
        "warning[missing closing bracket",
        "some other [label]: message",
    ] {
        assert_eq!(summarize_diagnostic_header(prose), None, "{prose}");
    }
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
fn git_diff_takes_precedence_over_an_unchanged_test_summary() {
    let diff = "diff --git a/log b/log\n@@ -1 +1 @@\n test result: ok. 1 passed; 0 failed\n";
    assert_eq!(
        summarize_diagnostic_header(diff).as_deref(),
        Some("[diff: 1F +0/-0]")
    );
}

#[test]
fn exhausted_hunk_ranges_stop_counting_even_in_incomplete_patches() {
    for (range, body, totals) in [
        ("-1 +1", "+new\n+extra\n-old", "+1/-0"),
        ("-1 +1", "-old\n-extra\n+new", "+0/-1"),
        ("-1 +1", "+new\n context\n-old", "+1/-0"),
        ("-1 +1", "-old\n context\n+new", "+0/-1"),
        ("-1,2 +1", " context\n+extra\n-old", "+0/-0"),
        ("-1 +1", "-old\n+new\n+extra", "+1/-1"),
    ] {
        let diff = format!("diff --git a/a b/a\n@@ {range} @@\n{body}");
        assert_eq!(
            summarize_diagnostic_header(&diff),
            Some(format!("[diff: 1F {totals}]")),
            "{diff}"
        );
    }
}

#[test]
fn a_backtick_in_a_warning_does_not_make_it_a_cargo_footer() {
    let line = "warning: `value` is unused";
    assert_eq!(
        summarize_diagnostic_header(line),
        Some(format!("[build: 0E 1W | first: {line}]"))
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
        " context",
        "-old",
        "+new 1",
        "+new 2",
        "--- c.txt",
        "+++ d.txt",
        "@@ -5 +5,0 @@",
        "-x",
    ]
    .join("\n");
    assert_eq!(
        summarize_diagnostic_header(&plain_diff),
        Some("[diff: 2F +2/-2]".to_string())
    );
}

#[test]
fn keeps_file_markers_inside_plain_hunks() {
    let diff = "--- a.txt\n+++ b.txt\n@@ -1 +1 @@\n--- old\n+++ new\n";
    assert_eq!(
        summarize_diagnostic_header(diff).as_deref(),
        Some("[diff: 1F +1/-1]")
    );
    let more =
        "--- c\n+++ d\n@@ -0,0 +1,2 @@ label\n+++ first\n\\ No newline at end of file\n+second";
    assert_eq!(
        summarize_diagnostic_header(&format!("{diff}{more}")).as_deref(),
        Some("[diff: 2F +3/-1]")
    );
}

#[test]
fn suppressed_blank_context_still_consumes_both_hunk_ranges() {
    let diff = "--- a\n+++ b\n@@ -1,2 +1,2 @@\n\n-old\n+new\n--- c\n+++ d\n@@ -1 +1 @@\n-x\n+y";
    assert_eq!(
        summarize_diagnostic_header(diff).as_deref(),
        Some("[diff: 2F +2/-2]")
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
        Some("[suites: 2 passed, 1 failed]".to_string())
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
        Some("[tests: 2 passed, 1 failed, 1 skipped, packages failed: 1]".to_string())
    );
    let go_pkgs = "ok  \tpkg/a\t0.01s\nok\tpkg/b\t0.02s\nFAIL\tpkg/c\t0.03s\n";
    assert_eq!(
        summarize_diagnostic_header(go_pkgs),
        Some("[packages: 2 passed, 1 failed]".to_string())
    );
}

#[test]
fn keeps_package_failures_separate_from_mixed_test_counts() {
    let go = "--- PASS: TestA\nok  \tpkg/a\t0.01s\nFAIL\tpkg/b [build failed]\n";
    assert_eq!(
        summarize_diagnostic_header(go).as_deref(),
        Some("[tests: 1 passed, 0 failed, packages failed: 1]")
    );
    let mixed = format!("{go}2 passed, 1 failed in 0.02s");
    assert_eq!(
        summarize_diagnostic_header(&mixed).as_deref(),
        Some("[tests: 3 passed, 1 failed, packages failed: 1]")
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

#[test]
fn handles_pytest_whitespace_symmetry_subtests_diffs_and_earliest_build_severity() {
    assert_eq!(
        summarize_diagnostic_header("=== 1 failed, 2 passed in 0.02s ===   \n"),
        Some("[tests: 2 passed, 1 failed]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("=== 1 failed === \n"),
        Some("[tests: 0 passed, 1 failed]".to_string())
    );
    assert_eq!(summarize_diagnostic_header("=== 1 failed in 0.02s\n"), None);
    assert_eq!(summarize_diagnostic_header("1 failed in 0.02s ===\n"), None);
    assert_eq!(
        summarize_diagnostic_header(
            "=== 1 subtests failed, 2 subtests passed, 1 subtests skipped in 0.1s ===\n"
        ),
        Some("[tests: 2 passed, 1 failed, 1 skipped]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("test result: pending\nerror: real failure\n"),
        Some("[build: 1E 0W | first: error: real failure]".to_string())
    );
    let plain_diff = "--- a/log\n+++ b/log\n@@ -1 +1 @@\n test result: ok. 1 passed; 0 failed\n";
    assert_eq!(
        summarize_diagnostic_header(plain_diff),
        Some("[diff: 1F +0/-0]".to_string())
    );
    let test_with_diff = "assertion failed: diff --git a/x b/x\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    assert_eq!(
        summarize_diagnostic_header(test_with_diff),
        Some("[tests: 0 passed, 1 failed]".to_string())
    );
    assert_eq!(
        summarize_diagnostic_header("src/main.c:10:5: warning: macro FOO(1): error: deprecated\n"),
        Some(
            "[build: 0E 1W | first: src/main.c:10:5: warning: macro FOO(1): error: deprecated]"
                .to_string()
        )
    );
}
