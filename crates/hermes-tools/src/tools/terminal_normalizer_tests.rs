use std::fmt::Write;

use super::*;

#[test]
fn stack_frames_survive_a_nonzero_exit_without_error_keywords() {
    let mut lines: Vec<_> = (0..100).map(|i| format!("processing item {i}")).collect();
    lines[35] = "at src/main.rs:24".to_owned();
    let text = lines.join("\n");
    assert!(normalize_terminal_stream(&text, 1, false).contains("at src/main.rs:24"));
    assert!(!normalize_terminal_stream(&text, 0, false).contains("at src/main.rs:24"));
}

#[test]
fn a_short_progress_rewrite_does_not_need_a_diagnostic_header() {
    let text = format!("{}\rwarning: unused value\n", "loading ".repeat(20));
    assert_eq!(
        normalize_terminal_stream(&text, 0, false),
        "warning: unused value\n"
    );
    let mut at_limit: Vec<_> = (0..HEAD_NORMAL + TAIL_NORMAL)
        .map(|i| format!("item {i}"))
        .collect();
    at_limit[0] = text.trim_end().to_string();
    let output = normalize_terminal_stream(&at_limit.join("\n"), 0, false);
    assert!(output.starts_with("warning: unused value\n"));
}

#[test]
fn bounded_baseline_respects_the_original_line_ending() {
    assert_eq!(finalize_stream_output(&["new".into()], false, "old"), "old");
    let (lines, _, _) = process_stream_lines(&["text"]);
    assert_eq!(build_bounded_baseline(&lines, false), "text");
    assert_eq!(build_bounded_baseline(&lines, true), "text\n");
}

#[test]
fn detects_rtk_command_invocations_without_false_positives() {
    assert!(is_already_compressed_command("rtk cargo test"));
    assert!(is_already_compressed_command(
        "RUST_LOG=info rtk.exe git status"
    ));
    assert!(is_already_compressed_command(
        "sudo env FOO=1 /usr/local/bin/rtk ls"
    ));
    assert!(is_already_compressed_command(
        "cargo test | rtk pipe -f cargo-test"
    ));
    assert!(is_already_compressed_command(
        "rtk git status && rtk git diff"
    ));
    assert!(is_already_compressed_command("rtk ls; rtk git log"));
    assert!(!is_already_compressed_command(
        "cargo test && rtk git status"
    ));
    assert!(!is_already_compressed_command("echo 'a | rtk b'"));
    assert!(!is_already_compressed_command("echo \"a && rtk b\""));
    assert!(!is_already_compressed_command("cargo test"));
    assert!(!is_already_compressed_command("echo rtk is installed"));
    assert!(!is_already_compressed_command(""));
}

#[test]
fn skips_empty_short_or_already_compressed_streams() {
    assert_eq!(normalize_terminal_stream("", 0, false), "");
    let short = "ok line 1\nok line 2\n";
    assert_eq!(normalize_terminal_stream(short, 0, false), short);
    let long_clean = (1..=80)
        .map(|i| format!("step {i} completed ok"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_eq!(normalize_terminal_stream(&long_clean, 0, true), long_clean);
}

#[test]
fn truncates_giant_json_with_diagnostic_excerpt_and_overlong_lines() {
    let pad = "a".repeat(2100);
    let giant = format!("{{\"data\":\"{pad}\",\"msg\":\"fatal error: quota exceeded\"}}\nafter\n");
    let out = normalize_terminal_stream(&giant, 0, false);
    assert!(out.contains("[diag excerpt:"));
    assert!(out.contains("fatal error: quota exceeded"));
    assert!(out.contains("not valid JSON]"));
    assert!(out.ends_with("after\n"));

    let plain_json = format!("{{\"data\":\"{}\"}}\n", "🦀".repeat(600));
    let j_out = normalize_terminal_stream(&plain_json, 0, false);
    assert!(j_out.contains("[truncated JSON-like line:"));
    assert!(!j_out.contains("[diag excerpt:"));

    let overlong = "x".repeat(MAX_LINE_BYTES + 100);
    let o_out = normalize_terminal_stream(&overlong, 0, false);
    assert!(o_out.contains("[truncated overlong line:"));
}

#[test]
fn collapses_cr_bs_while_preserving_sticky_overwritten_diagnostics() {
    let mut lines: Vec<String> = (1..=80).map(|i| format!("step {i} ok")).collect();
    lines[30] = "fatal error: disk full\rprogress 100% done\x08!".to_string();
    let input = lines.join("\n") + "\n";
    let out = normalize_terminal_stream(&input, 0, false);
    // Sticky error disables clean-success squelch (uses 20 head / 40 tail instead of 5 / 10)
    // AND preserves the overwritten diagnostic text.
    assert!(out.contains("showing 20 head, 40 tail"));
    assert!(out.contains("fatal error: disk full [overwritten by: progress 100% don!]"));

    // Windows CRLF lines must never be erased by CR collapsing.
    let crlf = "line one\r\nline two\r\n";
    assert_eq!(
        normalize_terminal_stream(crlf, 0, false),
        "line one\nline two\n"
    );
    assert_eq!(collapse_cr_bs("\r\r"), "");
}

#[test]
fn collapses_timestamped_repeats_and_progress_but_exempts_diagnostics_and_stack_frames() {
    let input = [
        "[2026-12-09T12:00:01Z] heartbeat ok",
        "[2026-12-09T12:00:02Z] heartbeat ok",
        "[2026-12-09T12:00:03Z] heartbeat ok",
        "[2026-12-09T12:00:04Z] heartbeat ok",
        "2026-12-09 12:00:05,5-0500 Compiling alpha v1",
        "2026-12-09 12:00:06.12+02:00 Compiling beta v1",
        "12:00:07.500 Compiling gamma v1",
        "[12:00:08] Compiling delta v1",
        "[2026-12-09] Compiling error-crate failed",
        "  0: std::panicking::begin_panic",
        "  at src/main.rs:42",
        "12:34:56alpha distinct op",
        "12:34:56beta distinct op",
        "12:34:56gamma distinct op",
    ]
    .join("\n")
        + "\n";
    let out = normalize_terminal_stream(&input, 0, false);
    assert!(out.contains("repeated 3 more times"));
    assert!(out.contains("2 more 'Compiling' lines"));
    assert!(out.contains("Compiling error-crate failed"));
    assert!(out.contains("0: std::panicking::begin_panic"));
    assert!(out.contains("12:34:56beta distinct op"));

    // Invalid timestamp suffixes are rejected conservatively.
    assert_eq!(strip_leading_timestamp("12:34:56. x"), "12:34:56. x");
    assert_eq!(strip_leading_timestamp("12:34:56+12x y"), "12:34:56+12x y");
    assert_eq!(
        strip_leading_timestamp("[not-a-ts] keep"),
        "[not-a-ts] keep"
    );
}

#[test]
fn clean_warning_and_failure_retention_budgets_and_middle_excerpts() {
    let lines: Vec<String> = (1..=100)
        .map(|i| format!("step {i} completed ok"))
        .collect();
    let clean = lines.join("\n") + "\n";
    let clean_out = normalize_terminal_stream(&clean, 0, false);
    assert!(clean_out.contains("showing 5 head, 10 tail"));

    let mut warn_lines = lines.clone();
    warn_lines[30] = "warning: deprecated api".to_string();
    let warn_out = normalize_terminal_stream(&(warn_lines.join("\n") + "\n"), 0, false);
    assert!(warn_out.contains("showing 15 head, 25 tail"));
    assert!(warn_out.contains("warning: deprecated api"));

    let mut fail_lines = lines.clone();
    for (k, slot) in fail_lines.iter_mut().enumerate().take(40).skip(22) {
        *slot = format!("error detail {k}");
    }
    let fail_out = normalize_terminal_stream(&(fail_lines.join("\n") + "\n"), 1, false);
    assert!(fail_out.contains("showing 20 head, 40 tail"));
    assert!(fail_out.contains("[preserved 12 diagnostic lines from omitted middle]"));

    // Never-worse guard: when all middle lines are preserved (omitted == 0), returns raw unchanged.
    let mut exact: Vec<String> = (1..=65).map(|i| format!("ok {i}")).collect();
    for (k, slot) in exact.iter_mut().enumerate().take(25).skip(20) {
        *slot = format!("error mid {k}");
    }
    let exact_raw = exact.join("\n");
    assert_eq!(normalize_terminal_stream(&exact_raw, 1, false), exact_raw);
}

#[test]
fn covers_remaining_edge_cases() {
    assert!(!is_already_compressed_command("FOO=1"));
    assert_eq!(collapse_cr_bs("loading 10%\rloading 100%"), "loading 100%");
    assert_eq!(collapse_cr_bs("loading\rfatal error"), "fatal error");
    assert_eq!(
        strip_leading_timestamp("2026-12-09T12:34:56+99:99 msg"),
        "2026-12-09T12:34:56+99:99 msg"
    );
    assert_eq!(
        strip_leading_timestamp("[12:34:56]no-ws"),
        "[12:34:56]no-ws"
    );
    assert_eq!(strip_leading_timestamp("[unclosed"), "[unclosed");
    assert_eq!(
        normalize_terminal_stream("Compiling a\nCompiling b\n", 0, false),
        "Compiling a\nCompiling b\n"
    );
}

#[test]
fn alcuin_r1_regressions_cr_bs_overlong_priority_stack_frames_ts_ranges_and_shell_escapes() {
    // 1. Overwritten error survives subsequent warning AND backspace-only erasure.
    let cr_err_warn = collapse_cr_bs("fatal error: disk full\rwarning: retrying");
    assert!(cr_err_warn.contains("fatal error: disk full"));
    assert!(cr_err_warn.contains("warning: retrying"));
    let cr_warn_ok = collapse_cr_bs("warning: slow\rok done");
    assert!(cr_warn_ok.contains("warning: slow"));
    let bs_erased = collapse_cr_bs(&format!("fatal error{}", "\x08".repeat(11)));
    assert!(bs_erased.contains("fatal error"));

    // 2 & 3. Overlong non-JSON line preserves error past 1 MiB AND never_worse never restores >1 MiB line.
    let over_with_err = format!("{} fatal error at end", "x".repeat(MAX_LINE_BYTES + 10));
    let over_out = normalize_terminal_stream(&over_with_err, 0, false);
    assert!(over_out.contains("fatal error at end"));
    assert!(over_out.contains("[truncated overlong line:"));
    let just_over = "y".repeat(MAX_LINE_BYTES + 1);
    let just_out = normalize_terminal_stream(&just_over, 0, false);
    assert!(just_out.contains("[truncated overlong line:"));

    // 4. Middle retention prioritizes errors over warnings and keeps original order.
    let mut mixed: Vec<String> = (1..=100).map(|i| format!("ok {i}")).collect();
    for (k, slot) in mixed.iter_mut().enumerate().take(34).skip(22) {
        *slot = format!("warning {k}");
    }
    mixed[36] = "  at src/late.rs:9".to_string();
    mixed[38] = "fatal error: root cause".to_string();
    let mixed_out = normalize_terminal_stream(&(mixed.join("\n") + "\n"), 1, false);
    assert!(mixed_out.contains("fatal error: root cause"));

    // 5. Timestamped stack frames are NOT collapsed as exact repeats.
    let ts_frames =
        "12:00:01 at src/main.rs:42\n12:00:02 at src/main.rs:42\n12:00:03 at src/main.rs:42\n";
    assert_eq!(normalize_terminal_stream(ts_frames, 0, false), ts_frames);

    // 6. Impossible calendar/clock timestamps are rejected.
    assert_eq!(
        strip_leading_timestamp("2026-99-99T12:00:00Z x"),
        "2026-99-99T12:00:00Z x"
    );
    assert_eq!(strip_leading_timestamp("99:99:99 x"), "99:99:99 x");
    assert_eq!(
        strip_leading_timestamp("2026-12-00 12:00:00 x"),
        "2026-12-00 12:00:00 x"
    );
    assert_eq!(
        strip_leading_timestamp("2026-ab-01 12:00:00 x"),
        "2026-ab-01 12:00:00 x"
    );

    // 7. Standalone &, escaped delimiters, and unclosed quotes are conservative.
    assert!(!is_already_compressed_command("rtk ls & cargo test"));
    assert!(!is_already_compressed_command("echo \\| rtk"));
    assert!(!is_already_compressed_command("rtk \"unclosed"));
    assert!(!is_already_compressed_command("echo \\; rtk"));

    // r2 regressions:
    // (1) Hard 1 MiB bound: output len <= MAX_LINE_BYTES even for MAX_LINE_BYTES + 1 and with diag excerpt.
    assert!(over_out.len() <= MAX_LINE_BYTES);
    assert!(just_out.len() <= MAX_LINE_BYTES);
    // (2) Distinct overwritten diagnostics of equal severity are preserved; leading \x08 keeps clean text.
    let same_sev = collapse_cr_bs("error: disk full\rerror: retrying");
    assert!(same_sev.contains("error: disk full") && same_sev.contains("error: retrying"));
    assert_eq!(collapse_cr_bs("\x08error: leading bs"), "error: leading bs");
    assert_eq!(collapse_cr_bs("error: ok\x08k"), "error: ok");
    // (3) Diagnostic formed via backspace correction is classified and preserved in middle.
    let mut bs_formed: Vec<String> = (1..=80).map(|i| format!("ok {i}")).collect();
    bs_formed[30] = "erX\x08ror: disk full".to_string();
    let bs_out = normalize_terminal_stream(&(bs_formed.join("\n") + "\n"), 0, false);
    assert!(bs_out.contains("showing 20 head, 40 tail"));
    assert!(bs_out.contains("error: disk full"));
    // (4) Shell comments and redirections (&> / 2>&1).
    assert!(!is_already_compressed_command("echo ok # | rtk"));
    assert!(!is_already_compressed_command("echo ok|#comment"));
    assert!(is_already_compressed_command("rtk cargo test;#comment\n"));
    assert!(is_already_compressed_command("rtk cargo test 2>&1"));
    assert!(is_already_compressed_command("rtk cargo test &> out.log"));

    // r3 regressions:
    // (1) Never-worse guard cannot restore a raw line > MAX_LINE_BYTES shrunk by \x08.
    let raw_over = format!(
        "{}\x08xy\nerror: a\rerror: b",
        "x".repeat(MAX_LINE_BYTES - 1)
    );
    let raw_over_out = normalize_terminal_stream(&raw_over, 1, false);
    assert!(raw_over_out.lines().all(|l| l.len() <= MAX_LINE_BYTES));
    // (2) Diagnostic formed then erased via backspaces is preserved in omitted middle.
    let mut bs_erased: Vec<String> = (1..=80).map(|i| format!("ok {i}")).collect();
    bs_erased[30] = format!("erX\x08ror: disk full{}done", "\x08".repeat(16));
    let bs_erased_out = normalize_terminal_stream(&(bs_erased.join("\n") + "\n"), 0, false);
    assert!(bs_erased_out.contains("error: disk full"));
    // (3) Excerpt space reservation never drops an earlier diagnostic near the boundary.
    let two_diags = format!(
        "{}error: first{}error: second",
        "x".repeat(MAX_LINE_BYTES - 80),
        "x".repeat(300)
    );
    let two_diags_out = normalize_terminal_stream(&two_diags, 1, false);
    assert!(two_diags_out.len() <= MAX_LINE_BYTES);
    assert!(two_diags_out.contains("error: first"));
    // (4) Escaped whitespace/redirection and >| clobber are not misclassified.
    assert!(!is_already_compressed_command(
        "rtk echo foo\\ # ; printf raw"
    ));
    assert!(!is_already_compressed_command("rtk echo \\>& printf raw"));
    assert!(!is_already_compressed_command("echo ok >| rtk"));

    // r4 regressions:
    // (1) Multiple overwritten backspace diagnostics are all retained.
    let multi_bs = format!(
        "erX\x08ror: disk full{}erX\x08ror: network down{}done",
        "\x08".repeat(16),
        "\x08".repeat(19),
    );
    let multi_bs_out = collapse_cr_bs(&multi_bs);
    assert!(multi_bs_out.contains("error: disk full"));
    assert!(multi_bs_out.contains("error: network down"));
    // Long continuous erase (> 512 bytes) still captures earlier diagnostic in linear time.
    let long_erase = format!("error: disk full{}{}", "x".repeat(600), "\x08".repeat(616));
    assert!(collapse_cr_bs(&long_erase).contains("error: disk full"));
    let many_bs = format!("{}{}", "x".repeat(16 * 1024), "a\x08".repeat(10_000));
    assert_eq!(collapse_cr_bs(&many_bs).len(), 16 * 1024);
    // (2) Boundary stabilization preserves first diagnostic across multi-step cut shrink.
    let three_diags = format!(
        "{}error: lost{}error: kept{}error: end",
        "x".repeat(MAX_LINE_BYTES - 190),
        "x".repeat(114),
        "x".repeat(144),
    );
    let three_diags_out = normalize_terminal_stream(&three_diags, 1, false);
    assert!(three_diags_out.len() <= MAX_LINE_BYTES);
    assert!(three_diags_out.contains("error: lost"));
    // (3) Shell line continuation (\ + newline) does not turn comments into RTK pipelines.
    assert!(!is_already_compressed_command("echo raw \\\n# | rtk"));
    assert!(is_already_compressed_command(
        "rtk echo 'a\\\nb' \\\n&& rtk ls \"x\\y\""
    ));
    // r5 regressions:
    // (1) Overlapping backspace window preserves diagnostics crossing the 512-byte boundary.
    let boundary_bs = format!(
        "error: disk full{}{}done",
        "x".repeat(498),
        "\x08".repeat(514),
    );
    assert!(collapse_cr_bs(&boundary_bs).contains("error: disk full"));
    // (2) Backslash-newline inside a shell comment does not continue the comment line.
    assert!(!is_already_compressed_command(
        "rtk ls # comment \\\nprintf raw"
    ));
    // r6/r7 regressions: escaped whitespace before # (even across consecutive continuations).
    assert!(!is_already_compressed_command("echo foo\\ # \\\n# | rtk"));
    assert!(!is_already_compressed_command(
        "echo foo\\ \\\n# \\\n# | rtk"
    ));
}

#[test]
fn normalize_with_command_prepends_banner_on_exit0_hidden_test_failures() {
    let short_fail =
        "running 1 test\ntest foo ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let warned =
        normalize_terminal_stream_with_command("cargo test | tee out.log", 0, short_fail, false);
    assert!(
        warned.starts_with(&format!("{HIDDEN_TEST_FAILURE_BANNER}\n")),
        "exit-0 cargo test failure must prepend warning banner"
    );
    assert!(warned.ends_with(short_fail));
    assert_eq!(
        normalize_terminal_stream_with_command("cargo test | tee out.log", 0, &warned, false),
        warned
    );
    let rtk_fail = normalize_terminal_stream_with_command("rtk cargo test", 0, short_fail, true);
    assert_eq!(
        rtk_fail,
        format!("{HIDDEN_TEST_FAILURE_BANNER}\n{short_fail}")
    );
}

#[test]
fn recompaction_keeps_the_original_total_after_summary_lines_are_omitted() {
    let raw = (0..100)
        .map(|i| format!("test result: FAILED. 0 passed; 1 failed; finished in {i}.00s\n"))
        .collect::<String>();
    for command in ["cargo test", "cat log"] {
        let once = normalize_terminal_stream_with_command(command, 0, &raw, false);
        assert!(once.matches("test result:").count() < 100);
        let twice = normalize_terminal_stream_with_command(command, 0, &once, false);
        assert!(twice.contains("[tests: 0 passed, 100 failed]"));
        assert_eq!(twice.matches("[tests:").count(), 1);
    }
}

#[test]
fn repeated_compaction_keeps_one_suite_or_package_badge() {
    for (command, summary, label) in [
        ("jest", "Test Suites: 1 failed, 1 total", "suites"),
        ("go test", "FAIL\tpkg/c\t0.03s", "packages"),
    ] {
        let mut stream = (0..100).map(|i| format!("{i:0100}\n")).collect::<String>();
        stream.push_str(summary);
        for _ in 0..2 {
            stream = normalize_terminal_stream_with_command(command, 0, &stream, false);
            let badge = format!("[{label}: 0 passed, 1 failed]");
            assert_eq!(stream.matches(&badge).count(), 1, "{label}");
        }
    }
}

#[test]
fn a_raw_badge_cannot_hide_a_failing_test_summary() {
    let mut raw = String::from("[tests: 2 passed, 0 failed]\n");
    for i in 0..100 {
        let _ = writeln!(raw, "case {i:0100}");
    }
    raw.push_str("test result: FAILED. 0 passed; 1 failed\n");
    let shown = normalize_terminal_stream(&raw, 1, false);
    assert!(shown.starts_with("[tests: 0 passed, 1 failed]"));
    assert!(shown.contains("\n[tests: 2 passed, 0 failed]\n"));
}

#[test]
fn only_a_marked_diagnostic_badge_prevents_a_new_summary() {
    let text = "test result: ok. 1 passed; 0 failed";
    for first in [
        "[tests: starting] (before compaction)",
        "[tests: 1 (before compaction)",
        "[output] (before compaction)",
        "[diff: 2F +4/-2]",
    ] {
        let mut rendered = vec![first.to_string()];
        maybe_prepend_diagnostic_header(&mut rendered, text, true);
        assert_eq!(
            rendered[0],
            "[tests: 1 passed, 0 failed] (before compaction)"
        );
    }
    for badge in ["[diff: 2F +4/-2]", "[build: 1E 0W | first: error: typo]"] {
        let badge = format!("{badge}{SUMMARY_MARKER}");
        let mut rendered = vec![badge.clone()];
        maybe_prepend_diagnostic_header(&mut rendered, text, true);
        assert_eq!(rendered, [badge]);
    }
}

#[test]
fn repeated_compaction_keeps_one_warning_above_the_badge() {
    let mut stream = (0..100).map(|i| format!("{i:0100}\n")).collect::<String>();
    stream.push_str("test result: FAILED. 0 passed; 1 failed\n");
    for _ in 0..2 {
        stream = normalize_terminal_stream_with_command("cargo test", 0, &stream, false);
        assert!(stream.starts_with(&format!("{HIDDEN_TEST_FAILURE_BANNER}\n[tests:")));
        assert_eq!(stream.matches(HIDDEN_TEST_FAILURE_BANNER).count(), 1);
        assert_eq!(stream.matches("[tests:").count(), 1);
    }
}

#[test]
fn normalize_with_command_omits_banner_on_nonzero_passing_or_non_test_commands() {
    let short_fail =
        "running 1 test\ntest foo ... FAILED\ntest result: FAILED. 0 passed; 1 failed; 0 ignored\n";
    let nonzero =
        normalize_terminal_stream_with_command("cargo test | tee out.log", 101, short_fail, false);
    assert!(
        !nonzero.contains(HIDDEN_TEST_FAILURE_BANNER),
        "non-zero exit must not emit exit-0 warning banner"
    );
    let passing = "test result: ok. 5 passed; 0 failed; 0 ignored\n";
    assert_eq!(
        normalize_terminal_stream_with_command("cargo test | tee out.log", 0, passing, false),
        passing
    );
    assert_eq!(
        normalize_terminal_stream_with_command("rtk cargo test", 0, passing, true),
        passing
    );
    assert_eq!(
        normalize_terminal_stream_with_command(
            "echo \"test result: FAILED.\"",
            0,
            short_fail,
            false
        ),
        short_fail
    );
    assert_eq!(
        normalize_terminal_stream_with_command("cargo test", 0, "", false),
        ""
    );
}

#[test]
fn normalize_emits_compact_diagnostic_headers_on_compacted_streams() {
    let mut build_lines: Vec<String> = (1..=80)
        .map(|i| format!("Compiling crate_{i} v0.1.0"))
        .collect();
    build_lines.push("warning: unused variable: `y`".to_string());
    build_lines.push("error[E0382]: borrow of moved value: `x`".to_string());
    build_lines.push("error: mismatched types".to_string());
    let build_out = normalize_terminal_stream(&(build_lines.join("\n") + "\n"), 1, false);
    assert!(
        build_out.starts_with(
            "[build: 2E 1W | first: error[E0382]: borrow of moved value: `x`] (before compaction)\n"
        ),
        "compacted build output should start with typed build badge"
    );

    let mut diff_lines = vec![
        "diff --git a/src/lib.rs b/src/lib.rs".to_string(),
        "--- a/src/lib.rs".to_string(),
        "+++ b/src/lib.rs".to_string(),
        "@@ -1,40 +1,45 @@".to_string(),
    ];
    diff_lines.extend((1..=30).map(|i| format!("+added line {i}")));
    diff_lines.extend((1..=10).map(|i| format!("-removed line {i}")));
    let diff_out = normalize_terminal_stream(&(diff_lines.join("\n") + "\n"), 0, false);
    assert!(
        diff_out.starts_with("[diff: 1F +30/-10] (before compaction)\n"),
        "compacted diff output should start with typed diff badge"
    );

    let mut test_lines: Vec<String> = (1..=85).map(|i| format!("test case_{i} ... ok")).collect();
    test_lines.push("test case_fail ... FAILED".to_string());
    test_lines.push("test result: FAILED. 85 passed; 1 failed; 0 ignored".to_string());
    let test_out = normalize_terminal_stream_with_command(
        "cargo test | tee out.log",
        0,
        &(test_lines.join("\n") + "\n"),
        false,
    );
    assert!(
        test_out.starts_with(&format!(
            "{HIDDEN_TEST_FAILURE_BANNER}\n[tests: 85 passed, 1 failed] (before compaction)\n"
        )),
        "compacted hidden test failure should stack warning banner over test badge"
    );
}
