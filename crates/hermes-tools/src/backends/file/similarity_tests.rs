// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::*;
use crate::backends::file::LocalPatchBackend;
use crate::tools::file::PatchBackend;

const NO_LINES: [usize; 0] = [];

/// Independent textbook 2D-table LCS ratio used as an equivalence oracle.
fn reference_sequence_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let mut dp = vec![vec![0usize; b_chars.len() + 1]; a_chars.len() + 1];
    for (i, &ch_a) in a_chars.iter().enumerate() {
        for (j, &ch_b) in b_chars.iter().enumerate() {
            dp[i + 1][j + 1] = if ch_a == ch_b {
                dp[i][j] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    (2.0 * dp[a_chars.len()][b_chars.len()] as f64) / (a_chars.len() + b_chars.len()) as f64
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn sample_string(state: &mut u64, alphabet: &[char], max_len: usize) -> String {
    let len = (next_u64(state) as usize) % (max_len + 1);
    let mut out = String::new();
    for _ in 0..len {
        let idx = (next_u64(state) as usize) % alphabet.len();
        out.push(alphabet[idx]);
    }
    out
}

fn assert_pair_equivalence(a: &str, b: &str) {
    let expected = reference_sequence_similarity(a, b);
    let actual = sequence_similarity(a, b);
    assert_eq!(
        actual.to_bits(),
        expected.to_bits(),
        "sequence_similarity mismatch for ({a:?}, {b:?}): actual={actual}, expected={expected}"
    );

    let above = f64::from_bits(expected.to_bits() + 1);
    let below = if expected > 0.0 {
        f64::from_bits(expected.to_bits() - 1)
    } else {
        0.0
    };
    let thresholds = [
        0.0, 0.25, 0.50, 0.70, 0.80, 0.99, 1.0, expected, above, below,
    ];
    for threshold in thresholds {
        assert_eq!(
            sequence_similarity_at_least(a, b, threshold),
            expected >= threshold,
            "threshold mismatch for ({a:?}, {b:?}) at {threshold}"
        );
    }
}

#[test]
fn curated_pairs_match_reference_similarity_and_thresholds() {
    let pairs = [
        ("", ""),
        ("", "alpha"),
        ("alpha", ""),
        ("identical", "identical"),
        ("abc", "abcdef"),
        ("abcdef", "abef"),
        ("aaaa", "aa"),
        ("aba", "a"),
        ("xabcy", "zaybw"),
        ("zaybw", "xabcy"),
        ("abcdefghij", "klmnopqrst"),
        ("abcde12345", "54321edcba"),
        ("abcdefghij", "abcdefghix"),
        ("héllo 🌍!", "héxxo 🌍!"),
        ("ab", "ab🌍🌍🌍"),
        ("éé", "éééééé"),
        ("abc", "🌍🌍🌍🌍"),
        ("abc", "🌍🌍🌍🌍🌍"),
        ("    let total = 1;", "    let totals = 1;"),
        ("short", "a much longer string with very little overlap"),
    ];
    for (a, b) in pairs {
        assert_pair_equivalence(a, b);
        assert_pair_equivalence(b, a);
    }
}

#[test]
fn seeded_ascii_and_utf8_pairs_match_reference_to_the_ulp() {
    let ascii = ['a', 'b', 'c', 'd', ' ', '_'];
    let unicode = ['a', 'b', 'é', 'λ', '中', '🌍'];
    let mut state = 0x5eed_cafe_1234_5678_u64;

    for _ in 0..160 {
        let a = sample_string(&mut state, &ascii, 18);
        let b = sample_string(&mut state, &ascii, 18);
        assert_pair_equivalence(&a, &b);
    }
    for _ in 0..160 {
        let a = sample_string(&mut state, &unicode, 14);
        let b = sample_string(&mut state, &unicode, 14);
        assert_pair_equivalence(&a, &b);
    }
}

#[test]
fn exact_threshold_boundaries_at_half_seventy_and_eighty() {
    // 0.50: 10 vs 30 => 20/40 = 0.50; 10 vs 31 => 20/41 < 0.50
    let ten = "a".repeat(10);
    let thirty = format!("{ten}{}", "x".repeat(20));
    let thirty_one = format!("{thirty}x");
    assert!(
        sequence_similarity_at_least(&ten, &thirty, 0.50),
        "20/40 should meet 0.50"
    );
    assert!(
        !sequence_similarity_at_least(&ten, &thirty_one, 0.50),
        "20/41 should fall below 0.50"
    );

    // 0.70: 7 vs 13 => 14/20 = 0.70; 7 vs 14 => 14/21 < 0.70
    let seven = "b".repeat(7);
    let thirteen = format!("{seven}{}", "y".repeat(6));
    let fourteen = format!("{thirteen}y");
    assert!(
        sequence_similarity_at_least(&seven, &thirteen, 0.70),
        "14/20 should meet 0.70"
    );
    assert!(
        !sequence_similarity_at_least(&seven, &fourteen, 0.70),
        "14/21 should fall below 0.70"
    );

    // 0.80: 2 vs 3 => 4/5 = 0.80; 2 vs 4 => 4/6 < 0.80
    assert!(
        sequence_similarity_at_least("ab", "abx", 0.80),
        "4/5 should meet 0.80"
    );
    assert!(
        !sequence_similarity_at_least("ab", "abxy", 0.80),
        "4/6 should fall below 0.80"
    );

    assert!(length_upper_bound_meets(0, 0, 1.0));
    assert!(!length_upper_bound_meets(0, 0, f64::NAN));
    assert!(!length_upper_bound_meets(0, 5, 0.50));
    assert!(length_upper_bound_meets(2, 3, 0.80));
    assert!(!length_upper_bound_meets(2, 4, 0.80));
}

#[test]
fn special_float_thresholds_and_empty_inputs_behave_consistently() {
    let inputs = [
        ("", ""),
        ("", "a"),
        ("a", ""),
        ("abc", "abc"),
        ("abc", "abd"),
    ];
    let thresholds = [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        -0.5,
        -0.0,
        0.0,
        f64::MIN_POSITIVE,
        1.0,
        1.000_1,
    ];
    for (a, b) in inputs {
        let exact = sequence_similarity(a, b);
        for threshold in thresholds {
            assert_eq!(
                sequence_similarity_at_least(a, b, threshold),
                exact >= threshold,
                "special threshold mismatch for ({a:?}, {b:?}) at {threshold:?}"
            );
        }
    }
}

#[test]
fn large_mismatched_inputs_reject_without_quadratic_work() {
    let short = "let total = 42;";
    let huge = "x".repeat(2_000_000);

    let started = Instant::now();
    for _ in 0..1_000 {
        assert!(
            !sequence_similarity_at_least(short, &huge, 0.50),
            "15 vs 2M chars cannot meet 0.50"
        );
        assert!(
            !sequence_similarity_at_least(&huge, short, 0.50),
            "2M vs 15 chars cannot meet 0.50"
        );
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "O(1) prefilter took unexpectedly long: {elapsed:?}"
    );

    // Block anchor skips the huge mismatched candidate middle without joining it.
    let haystack = [
        "fn target() {",
        huge.as_str(),
        "}",
        "fn target() {",
        "    let total = 41;",
        "}",
    ];
    let needle = ["fn target() {", "    let total = 42;", "}"];
    assert_eq!(
        find_block_anchor_lines(&haystack, &needle),
        [3],
        "should skip the 2M mismatched block and select the matching second block"
    );
}

#[test]
fn block_anchor_and_context_aware_line_helpers_enforce_floors() {
    // Block anchor edge cases and single (0.50) vs multi (0.70) thresholds.
    assert_eq!(find_block_anchor_lines(&["a", "b"], &["a"]), NO_LINES);
    assert_eq!(find_block_anchor_lines(&["a"], &["a", "b"]), NO_LINES);
    assert_eq!(
        find_block_anchor_lines(&["x", "y", "z"], &["a", "b"]),
        NO_LINES
    );
    assert_eq!(find_block_anchor_lines(&["a", "b", "c"], &["a", "b"]), [0]);

    // Two candidates: first has middle similarity 0.60 (< 0.70), second has 0.80 (>= 0.70).
    let multi = ["begin", "abcdefXXXX", "end", "begin", "abcdefghXX", "end"];
    let needle = ["begin", "abcdefghij", "end"];
    assert_eq!(find_block_anchor_lines(&multi, &needle), [3]);

    // Context-aware edge cases: empty, too short, 1-line, 2-line, and interior mismatch.
    assert_eq!(find_context_aware_lines(&["a"], &[]), NO_LINES);
    assert_eq!(find_context_aware_lines(&["a"], &["a", "b"]), NO_LINES);
    assert_eq!(
        find_context_aware_lines(&["unrelated", "let value = 10;"], &["let value = 11;"]),
        [1]
    );
    assert_eq!(
        find_context_aware_lines(
            &["fn compute(x: i32) {", "    return x + 10;"],
            &["fn compute(x: i64) {", "    return x + 11;"],
        ),
        [0]
    );
    assert_eq!(
        find_context_aware_lines(
            &[
                "let start_line = 1;",
                "completely different",
                "let finish_line = 1;"
            ],
            &[
                "let start_line = 2;",
                "expected middle text",
                "let finish_line = 2;"
            ],
        ),
        NO_LINES
    );
}

#[test]
fn block_anchor_accepts_a_haystack_exactly_as_long_as_the_needle() {
    assert_eq!(find_block_anchor_lines(&["a", "b"], &["a", "b"]), [0]);
    let block = ["begin", "abcdefghij", "end"];
    assert_eq!(find_block_anchor_lines(&block, &block), [0]);
}

#[test]
fn context_aware_line_rejects_a_window_when_either_edge_line_differs() {
    // "let value = 1x;" pairs share 14 of 15 chars (28/30); "zzzz" vs a 15-char
    // line is at most 8/19, below the 0.80 floor.
    let needle = ["let value = 11;", "let other = 11;"];
    assert_eq!(
        find_context_aware_lines(&["let value = 10;", "let other = 10;"], &needle),
        [0]
    );
    assert_eq!(
        find_context_aware_lines(&["let value = 10;", "zzzz"], &needle),
        NO_LINES
    );
    assert_eq!(
        find_context_aware_lines(&["zzzz", "let other = 10;"], &needle),
        NO_LINES
    );
}

#[test]
fn trivial_threshold_result_decides_only_the_trivial_cases() {
    assert_eq!(trivial_threshold_result("abc", "abd", 0.5), None);
    // a != b, so the ratio is below 1.0 and a 1.0 floor is decided without LCS.
    assert_eq!(trivial_threshold_result("abc", "abd", 1.0), Some(false));
    assert_eq!(trivial_threshold_result("", "abc", 0.5), Some(false));
    assert_eq!(trivial_threshold_result("abc", "", 0.5), Some(false));
    assert_eq!(trivial_threshold_result("abc", "abd", 0.0), Some(true));
    assert_eq!(trivial_threshold_result("abc", "abc", 0.5), Some(true));
    assert_eq!(trivial_threshold_result("abc", "abd", -0.5), Some(true));
    assert_eq!(trivial_threshold_result("abc", "abd", 1.5), Some(false));
}

#[test]
fn ascii_upper_bounds_refuse_only_pairs_that_cannot_meet_the_floor() {
    // Disjoint bytes: overlap 0, true ratio 0.
    assert!(!ascii_upper_bounds_allow(b"abcd", b"wxyz", 0.5));
    // Length bound 2 * 2 / 8 = 0.5 < 0.8; true ratio is also 0.5.
    assert!(!ascii_upper_bounds_allow(b"ab", b"abcdef", 0.8));
    // Anagram: overlap 4 gives bound 1.0; true ratio 2 * 3 / 8 = 0.75.
    assert!(ascii_upper_bounds_allow(b"abcd", b"abdc", 0.5));
}

#[test]
fn ascii_multiset_overlap_counts_each_byte_at_most_once_per_occurrence() {
    assert_eq!(ascii_multiset_overlap(b"a", b"aa"), 1);
    assert_eq!(ascii_multiset_overlap(b"aab", b"abab"), 3);
    assert_eq!(ascii_multiset_overlap(b"abc", b"xyz"), 0);
}

#[test]
fn upper_bounds_refuse_only_pairs_that_cannot_meet_the_floor() {
    // ASCII: disjoint bytes, true ratio 0.
    assert!(!upper_bounds_allow("abcd", "wxyz", 0.5));
    // Non-ASCII: 2 vs 12 bytes passes the byte bound (4/5 = 0.80), but 1 vs 3
    // chars caps the ratio at 2/4 = 0.50; true ratio 0.
    assert!(!upper_bounds_allow("é", "🌍🌍🌍", 0.8));
    // True ratios: 6/8 = 0.75 and 2/3.
    assert!(upper_bounds_allow("abcd", "abdc", 0.5));
    assert!(upper_bounds_allow("é", "éa", 0.5));
}

async fn apply_fuzzy_patch(initial: &str, needle: &str, replacement: &str) -> (String, String) {
    let dir = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("tempdir join")
        .expect("create tempdir");
    let path = dir.path().join("sample.rs");
    let path_str = path.to_str().expect("utf-8 temp path");
    tokio::fs::write(&path, initial)
        .await
        .expect("write initial file");
    let reply = LocalPatchBackend::new()
        .patch_file(path_str, needle, replacement, false)
        .await
        .expect("fuzzy patch should succeed");
    let parsed: Value = serde_json::from_str(&reply).expect("parse patch reply");
    let strategy = parsed["strategy"]
        .as_str()
        .expect("patch strategy string")
        .to_owned();
    let updated = tokio::fs::read_to_string(&path)
        .await
        .expect("read patched file");
    (strategy, updated)
}

#[tokio::test]
async fn end_to_end_block_anchor_patch_skips_large_mismatched_block() {
    let huge_noise = "z".repeat(100_000);
    let initial =
        format!("fn work() {{\n    {huge_noise}\n}}\nfn work() {{\n    let count = 10;\n}}\n");
    let (strategy, updated) = apply_fuzzy_patch(
        &initial,
        "fn work() {\n    let count = 11;\n}",
        "fn work() {\n    let count = 99;\n}",
    )
    .await;
    assert_eq!(strategy, "block_anchor");
    assert!(
        updated.ends_with("fn work() {\n    let count = 99;\n}\n"),
        "expected second block to be patched"
    );
}

#[tokio::test]
async fn end_to_end_context_aware_patch_applies_similar_lines() {
    let initial = "fn render_item() {\n    let label = \"old\";\n\n    println!(label);\n}\n";
    let (strategy, updated) = apply_fuzzy_patch(
        initial,
        "fn render_items() {\n    let labels = \"old\";\n\n    println!(labels);\n}",
        "fn render_item() {\n    let label = \"new\";\n}",
    )
    .await;
    assert_eq!(strategy, "context_aware");
    assert_eq!(updated, "fn render_item() {\n    let label = \"new\";\n}\n");
}
