use super::*;

#[test]
fn nextest_requires_a_test_run_before_counting_failures() {
    for line in [
        "Summary [requests] 2 succeeded, 1 timed out",
        "Summary [requests] 1 failed",
        "Summary [0.1s] no tests run: 1 exec failed",
        "Summary [0.1s] 3 requests run: 1 failed",
        "Summary [0.1s] 1/no tests run: 1 failed",
        "Summary [0.1s] no/2 tests run: 1 failed",
        "Summary [0.1s] 1/2/3 tests run: 1 failed",
    ] {
        assert!(
            !detect_hidden_test_failure("cargo test -- --nocapture", 0, line),
            "{line}"
        );
        assert_eq!(summarize_diagnostic_header(line), None, "{line}");
    }
}

#[test]
fn nextest_fail_fast_reports_a_partial_run() {
    let line = "Summary [   0.013s] 1/2 tests run: 0 passed, 1 failed, 0 skipped";
    assert!(detect_hidden_test_failure(
        "cargo nextest run | tee log",
        0,
        line
    ));
    assert_eq!(
        summarize_diagnostic_header(line).as_deref(),
        Some("[tests: 0 passed, 1 failed]")
    );
}

#[test]
fn nextest_stress_failures_warn_without_counting_iterations_as_tests() {
    let command = "cargo nextest run --stress-count 3 | grep Summary";
    for line in [
        "Summary [   0.009s] 1/1 stress run iteration: 0 passed, 1 failed",
        "Summary [   0.009s] 1 stress run iteration: 0 passed, 1 failed",
        "Summary [   0.013s] 1/3 stress run iterations: 0 passed, 1 failed",
        "Summary [   0.049s] 3/3 stress run iterations: 0 passed, 3 failed",
    ] {
        assert!(detect_hidden_test_failure(command, 0, line), "{line}");
        assert_eq!(summarize_diagnostic_header(line), None, "{line}");
    }
    for line in [
        "Summary [0.01s] 3/3 stress run iterations: 3 passed, 0 failed",
        "Summary [0.01s] x/3 stress run iterations: 1 failed",
        "Summary [0.01s] 3/3 other iterations: 1 failed",
    ] {
        assert!(!detect_hidden_test_failure(command, 0, line), "{line}");
    }
}

#[test]
fn nextest_non_pass_counts_agree_with_the_warning() {
    let command = "cargo nextest run | tee log";
    for status in ["timed out", "exec failed"] {
        let line = format!("Summary [ 2.004s] 2 tests run: 1 passed, 1 {status}, 5 skipped");
        assert!(detect_hidden_test_failure(command, 0, &line));
        assert_eq!(
            summarize_diagnostic_header(&line).as_deref(),
            Some("[tests: 1 passed, 1 failed, 5 skipped]")
        );
    }
    let mixed = "Summary [0.1s] 4 tests run: 1 timed out, 2 failed, 1 exec failed";
    assert_eq!(
        summarize_diagnostic_header(mixed).as_deref(),
        Some("[tests: 0 passed, 4 failed]")
    );
    for tail in ["0 timed out, 0 exec failed", "1 timed event, 1 exec action"] {
        assert!(!detect_hidden_test_failure(
            command,
            0,
            &format!("Summary [0.1s] 1 test run: 1 passed, {tail}")
        ));
    }
}
