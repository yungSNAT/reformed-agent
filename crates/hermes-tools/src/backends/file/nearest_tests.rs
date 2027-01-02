// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

const FILE: &str = "fn main() {\n    let total = compute(1, 2);\n    println!(\"{total}\");\n}\n\nfn compute(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

fn reference_line_bigrams(line: &str) -> Vec<(char, char)> {
    let mut bigrams = Vec::new();
    let mut prev: Option<char> = None;
    let mut push = |ch: char| {
        if let Some(p) = prev {
            bigrams.push((p, ch));
        }
        prev = Some(ch);
    };
    for (idx, word) in line.split_whitespace().enumerate() {
        if idx > 0 {
            push(' ');
        }
        word.chars().for_each(&mut push);
    }
    if let Some(p) = prev {
        bigrams.push((p, '\n'));
    }
    bigrams
}

fn reference_slide_height(
    grams: &[Vec<(char, char)>],
    wanted: &HashMap<(char, char), u64>,
    wanted_total: u64,
    height: usize,
    needle_lines: usize,
    best: &mut Option<(usize, usize, f64)>,
) {
    let (mut window, mut shared, mut total) = (HashMap::<(char, char), u64>::new(), 0u64, 0u64);
    for (end, added) in grams.iter().enumerate() {
        for gram in added {
            let have = window.entry(*gram).or_default();
            if *have < wanted.get(gram).copied().unwrap_or(0) {
                shared += 1;
            }
            *have += 1;
            total += 1;
        }
        if end >= height {
            for gram in &grams[end - height] {
                let have = window.get_mut(gram).expect("gram counted on entry");
                *have -= 1;
                if *have < wanted.get(gram).copied().unwrap_or(0) {
                    shared -= 1;
                }
                total -= 1;
            }
        }
        if end + 1 >= height {
            let candidate = (
                end + 1 - height,
                height,
                2.0 * shared as f64 / (total + wanted_total) as f64,
            );
            if is_better(candidate, *best, needle_lines) {
                *best = Some(candidate);
            }
        }
    }
}

fn reference_best_window(lines: &[&str], needle: &str) -> Option<(usize, usize, f64)> {
    let mut wanted = HashMap::<(char, char), u64>::new();
    let mut wanted_total = 0u64;
    let needle_lines = needle.lines().count().max(1);
    for gram in needle.lines().flat_map(reference_line_bigrams) {
        *wanted.entry(gram).or_default() += 1;
        wanted_total += 1;
    }
    if wanted_total == 0 {
        return None;
    }
    let grams: Vec<Vec<(char, char)>> = lines.iter().map(|l| reference_line_bigrams(l)).collect();
    let mut best: Option<(usize, usize, f64)> = None;
    let min_height = needle_lines.saturating_sub(1).max(1);
    let max_height = (needle_lines + 1).min(lines.len());
    for height in min_height..=max_height {
        reference_slide_height(
            &grams,
            &wanted,
            wanted_total,
            height,
            needle_lines,
            &mut best,
        );
    }
    best.filter(|(_, _, score)| *score >= MIN_SIMILARITY)
}

fn to_bits(result: Option<(usize, usize, f64)>) -> Option<(usize, usize, u64)> {
    result.map(|(start, height, score)| (start, height, score.to_bits()))
}

fn collect_line_bigrams(line: &str) -> Vec<(char, char)> {
    let mut out = Vec::new();
    for_each_line_bigram(line, |gram| out.push(gram));
    out
}

fn next_seed(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state
}

fn synth_line(state: &mut u64, alphabet: &[char]) -> String {
    let len = (next_seed(state) % 28) as usize;
    let mut line = String::with_capacity(len);
    for _ in 0..len {
        let idx = (next_seed(state) as usize) % alphabet.len();
        line.push(alphabet[idx]);
    }
    line
}

#[test]
fn one_changed_word_points_at_the_right_lines() {
    let hint = closest_span_hint(FILE, "fn compute(a: i64, b: i32) -> i32 {\n    a + b\n}");
    assert!(hint.contains("Closest match (lines 6-8,"), "{hint}");
    assert!(hint.contains("Use read_file"), "{hint}");
}

#[test]
fn whitespace_difference_points_at_the_right_line() {
    let hint = closest_span_hint(FILE, "let  total =  compute(1,2);");
    assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
}

#[test]
fn unrelated_search_returns_no_span() {
    assert_eq!(
        closest_span_hint(FILE, "SELECT * FROM users WHERE id = 7;"),
        ""
    );
    assert_eq!(closest_span_hint("", "anything"), "");
    assert_eq!(closest_span_hint(FILE, "  \n"), "");
}

#[test]
fn crlf_and_lf_produce_the_same_hint() {
    let needle = "let total = compute(2, 2);";
    let hint = closest_span_hint(FILE, needle);
    assert!(!hint.is_empty());
    assert_eq!(closest_span_hint(&FILE.replace('\n', "\r\n"), needle), hint);
}

#[tokio::test]
async fn hints_require_read_permission_and_fit_the_scan_budget() {
    let tmp = tempfile::tempdir().unwrap();
    let blocked = tmp.path().join(".envrc");
    let ordinary = tmp.path().join("main.rs");
    let needle = "let total = compute(2, 2);";
    assert_eq!(readable_span_hint(&blocked, FILE, needle).await, "");
    let mut content = FILE.to_owned();
    content.push_str(&"x".repeat(MAX_INPUT_BYTES - content.len() - needle.len()));
    std::fs::write(&ordinary, &content).unwrap();
    let hint = readable_span_hint(&ordinary, &content, needle).await;
    assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
    content.push('x');
    std::fs::write(&ordinary, &content).unwrap();
    assert_eq!(readable_span_hint(&ordinary, &content, needle).await, "");
}

#[cfg(unix)]
#[tokio::test]
async fn non_utf8_path_gets_no_hint() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp
        .path()
        .join(std::ffi::OsStr::from_bytes(b"main-\xff.rs"));
    std::fs::write(&path, FILE).unwrap();
    assert_eq!(
        readable_span_hint(&path, FILE, "let total = compute(2, 2);").await,
        ""
    );
}

#[cfg(windows)]
#[tokio::test]
async fn non_utf8_path_gets_no_hint() {
    use std::os::windows::ffi::OsStringExt;

    let bad = std::ffi::OsString::from_wide(&[b'm' as u16, 0xD800]);
    let path = std::path::PathBuf::from(bad);
    assert_eq!(
        readable_span_hint(&path, FILE, "let total = compute(2, 2);").await,
        ""
    );
}

#[test]
fn equally_close_windows_pick_the_first() {
    let content = "alpha\nlet value = 1;\nbeta\nlet value = 1;\n";
    let hint = closest_span_hint(content, "let value = 2;");
    assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
}

#[tokio::test]
async fn patch_not_found_error_names_the_closest_span_without_echoing_it() {
    use crate::tools::file::PatchBackend;
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("main.rs");
    std::fs::write(&path, FILE).expect("write file");
    let backend = super::super::LocalPatchBackend::new();
    let path = path.to_str().unwrap();
    for replace_all in [false, true] {
        let err = backend
            .patch_file(
                path,
                "let sum = add(1, 2);\n    println!(\"{sum}\");",
                "x",
                replace_all,
            )
            .await
            .expect_err("no match");
        let message = err.to_string();
        assert!(message.contains("Closest match (lines 2-3,"), "{message}");
        assert!(message.contains("Use read_file"), "{message}");
        assert!(!message.contains("compute(1, 2)"), "{message}");
        assert!(!message.contains("{total}"), "{message}");
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), FILE);
}

#[test]
fn helpers_and_boundary_conditions_are_exact() {
    assert_eq!(
        collect_line_bigrams("ab cd ef"),
        vec![
            ('a', 'b'),
            ('b', ' '),
            (' ', 'c'),
            ('c', 'd'),
            ('d', ' '),
            (' ', 'e'),
            ('e', 'f'),
            ('f', '\n'),
        ]
    );
    assert!(!is_better((1, 2, 0.8), Some((1, 2, 0.8)), 2));
    assert!(is_better((0, 2, 0.8), Some((1, 2, 0.8)), 2));
    assert!(!is_better((2, 2, 0.8), Some((1, 2, 0.8)), 2));
    assert!(is_better((5, 2, 0.8), Some((0, 3, 0.8)), 2));

    assert_eq!(best_window(&[], "hello world"), None);
    assert_eq!(best_window(&["hello world"], ""), None);
    assert_eq!(
        best_window(&["a", "b"], "line1\nline2\nline3\nline4\nline5"),
        None
    );

    let shorter = best_window(
        &["fn alpha_one()", "fn beta_two()"],
        "fn alpha_one()\nfn beta_two()\nfn gamma_three()",
    )
    .expect("shorter window matches");
    assert_eq!((shorter.0, shorter.1), (0, 2));

    let taller = best_window(
        &["fn alpha_one()", "x", "fn beta_two()"],
        "fn alpha_one()\nfn beta_two()",
    )
    .expect("taller window matches");
    assert_eq!((taller.0, taller.1), (0, 3));
}

#[test]
fn ascii_whitespace_and_unicode_bigrams_match_reference() {
    for byte in 0u8..=127u8 {
        let fast_ws = byte == b' ' || (0x09..=0x0d).contains(&byte);
        assert_eq!(fast_ws, (byte as char).is_whitespace(), "byte {byte:#x}");
    }
    let samples = [
        "",
        "   \t\x0b\x0c\r  ",
        "x",
        "  a\x0bb\tc   d  ",
        "café\u{00a0}naïve\u{3000}函数",
        "\u{2003}🚀\u{00a0}🔥\u{2003}",
        "   \u{00a0}\u{2003}  ",
    ];
    let lut: Vec<u32> = (0..ASCII_SLOTS as u32).collect();
    for sample in samples {
        let expected = reference_line_bigrams(sample);
        assert_eq!(collect_line_bigrams(sample), expected, "sample {sample:?}");
        if sample.is_ascii() {
            let mut ids = Vec::new();
            let total = encode_ascii_line(sample.as_bytes(), &lut, &mut ids);
            let decoded: Vec<(char, char)> = ids
                .into_iter()
                .map(|id| (((id >> 7) as u8) as char, ((id & 0x7f) as u8) as char))
                .collect();
            assert_eq!(total as usize, expected.len(), "total {sample:?}");
            assert_eq!(decoded, expected, "ascii fast path {sample:?}");
        }
    }
}

#[test]
fn unicode_and_mixed_inputs_match_reference_bit_for_bit() {
    let unicode_lines = [
        "fn café_value() -> i32 {",
        "    let 数据 = compute(1, 2);",
        "    println!(\"🚀 {数据}\");",
        "}",
    ];
    let cases = [
        (
            &unicode_lines[..],
            "let 数据 = compute(1, 3);\nprintln!(\"🚀 {数据}\");",
        ),
        (&unicode_lines[..], "let value = compute(1, 2);"),
        (&["alpha", "beta", "gamma"], "café naïve 🚀"),
        (&["aaaaaa", "aaaa", "aaaaaa"], "aaaaa\naaaaa"),
        (&["single_line"], "single_line"),
    ];
    for (lines, needle) in cases {
        assert_eq!(
            to_bits(best_window(lines, needle)),
            to_bits(reference_best_window(lines, needle)),
            "needle={needle:?}"
        );
    }
}

#[test]
fn property_equivalence_across_generated_corpora() {
    let ascii: Vec<char> = "abcde012 \t\x0b".chars().collect();
    let mixed: Vec<char> = "abcé中🚀 \t\u{00a0}".chars().collect();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for case_idx in 0..160 {
        let alphabet = if case_idx % 2 == 0 { &ascii } else { &mixed };
        let n_lines = (next_seed(&mut state) % 30) as usize;
        let owned: Vec<String> = (0..n_lines)
            .map(|_| synth_line(&mut state, alphabet))
            .collect();
        let lines: Vec<&str> = owned.iter().map(String::as_str).collect();
        let needle_h = 1 + (next_seed(&mut state) % 6) as usize;
        let mut needle = String::new();
        for idx in 0..needle_h {
            if idx > 0 {
                needle.push('\n');
            }
            if n_lines > 0 && !next_seed(&mut state).is_multiple_of(3) {
                let pick = (next_seed(&mut state) as usize) % n_lines;
                needle.push_str(lines[pick]);
            } else {
                needle.push_str(&synth_line(&mut state, alphabet));
            }
        }
        assert_eq!(
            to_bits(best_window(&lines, &needle)),
            to_bits(reference_best_window(&lines, &needle)),
            "generated case {case_idx}"
        );
    }
}

#[test]
fn large_corpus_matches_reference_bit_for_bit() {
    let large_owned: Vec<String> = (0..1600)
        .map(|i| {
            format!(
                "fn handler_step_{i:04}(input: &str, idx: usize) -> usize {{ input.len() + {i} }}"
            )
        })
        .collect();
    let large_lines: Vec<&str> = large_owned.iter().map(String::as_str).collect();
    let large_needle: String = (1100..1115)
        .map(|i| {
            format!(
                "fn handler_step_{i:04}(input: &str, idx: u64) -> usize {{ input.len() + {i} }}\n"
            )
        })
        .collect();
    assert_eq!(
        to_bits(best_window(&large_lines, &large_needle)),
        to_bits(reference_best_window(&large_lines, &large_needle))
    );
}
