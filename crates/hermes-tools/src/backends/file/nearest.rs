//! Closest-span hint for a patch whose search text was not found.
//!
//! Scores every window of the file with as many lines as the search text,
//! plus or minus one, by character-bigram Dice similarity on
//! whitespace-collapsed lines. Windows slide incrementally, so the cost is
//! linear in the file size for each of the 3 window heights.

use std::collections::HashMap;
use std::fmt::Write as _;

/// Minimum similarity for a window to be shown.
const MIN_SIMILARITY: f64 = 0.5;
/// Most lines shown in a hint.
const MAX_LINES: usize = 40;
/// Most bytes of file content shown in a hint.
const MAX_BYTES: usize = 4096;

type Counts = HashMap<(char, char), u32>;

fn line_bigrams(line: &str) -> Vec<(char, char)> {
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

/// Compare candidate `(start, height, score)` against current best:
/// higher score wins, then height closer to `needle_lines`, then earliest start.
fn is_better(
    candidate: (usize, usize, f64),
    best: Option<(usize, usize, f64)>,
    needle_lines: usize,
) -> bool {
    let Some((bs, bh, bscore)) = best else {
        return true;
    };
    let (cs, ch, cscore) = candidate;
    if cscore != bscore {
        return cscore > bscore;
    }
    (ch.abs_diff(needle_lines), cs) < (bh.abs_diff(needle_lines), bs)
}

fn slide_height(
    grams: &[Vec<(char, char)>],
    wanted: &Counts,
    wanted_total: u64,
    height: usize,
    needle_lines: usize,
    best: &mut Option<(usize, usize, f64)>,
) {
    let (mut window, mut shared, mut total) = (Counts::new(), 0u64, 0u64);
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

/// Highest-scoring window as (start line index, line count, similarity).
/// Ties prefer the height closest to the search line count, then earliest start.
fn best_window(lines: &[&str], needle: &str) -> Option<(usize, usize, f64)> {
    let mut wanted = Counts::new();
    let mut wanted_total = 0u64;
    let needle_lines = needle.lines().count().max(1);
    for gram in needle.lines().flat_map(line_bigrams) {
        *wanted.entry(gram).or_default() += 1;
        wanted_total += 1;
    }
    if wanted_total == 0 || lines.is_empty() {
        return None;
    }
    let grams: Vec<Vec<(char, char)>> = lines.iter().map(|l| line_bigrams(l)).collect();
    let mut best: Option<(usize, usize, f64)> = None;
    for height in [needle_lines, needle_lines - 1, needle_lines + 1] {
        if height > 0 && height <= lines.len() {
            slide_height(
                &grams,
                &wanted,
                wanted_total,
                height,
                needle_lines,
                &mut best,
            );
        }
    }
    best.filter(|(_, _, score)| *score >= MIN_SIMILARITY)
}

/// Text to append to a not-found error: the closest span of `content` with
/// 1-based line numbers, or an empty string when nothing is similar enough.
pub(super) fn closest_span_hint(content: &str, needle: &str) -> String {
    let lines: Vec<&str> = content.split_terminator('\n').collect();
    let Some((start, height, score)) = best_window(&lines, needle) else {
        return String::new();
    };
    let mut body = String::new();
    let (mut shown, mut cut) = (0, false);
    for (offset, line) in lines[start..start + height].iter().enumerate() {
        let lineno = start + offset + 1;
        let row_len = lineno.ilog10() as usize + 3 + line.len();
        if shown == MAX_LINES || body.len() + row_len > MAX_BYTES {
            break;
        }
        let _ = writeln!(body, "{lineno}|{line}");
        shown += 1;
    }
    if shown == 0 {
        let prefix = format!("{}|", start + 1);
        let budget = MAX_BYTES.saturating_sub(prefix.len());
        let line = lines[start];
        let keep = line.floor_char_boundary(budget.min(line.len()));
        body = format!("{prefix}{}\n", &line[..keep]);
        (shown, cut) = (1, keep < line.len());
    }
    let last = start + shown;
    let more = if cut || shown < height {
        " (truncated)"
    } else {
        ""
    };
    format!(
        "\n\nClosest match (lines {}-{last}, {:.0}% similar){more}; copy the exact text from here:\n{}",
        start + 1,
        score * 100.0,
        body.trim_end_matches('\n'),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "fn main() {\n    let total = compute(1, 2);\n    println!(\"{total}\");\n}\n\nfn compute(a: i32, b: i32) -> i32 {\n    a + b\n}\n";

    #[test]
    fn one_changed_word_points_at_the_right_lines() {
        let hint = closest_span_hint(FILE, "fn compute(a: i64, b: i32) -> i32 {\n    a + b\n}");
        assert!(hint.contains("Closest match (lines 6-8,"), "{hint}");
        assert!(hint.contains("6|fn compute(a: i32, b: i32) -> i32 {\n7|    a + b\n8|}"));
    }

    #[test]
    fn whitespace_difference_points_at_the_right_line() {
        let hint = closest_span_hint(FILE, "let  total =  compute(1,2);");
        assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
        assert!(hint.contains("2|    let total = compute(1, 2);"));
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
    fn large_span_stays_within_the_cap() {
        let content: String = (0..500)
            .map(|i| format!("line {i} {}\n", "x".repeat(200)))
            .collect();
        let needle: String = content.lines().take(100).collect::<Vec<_>>().join("\n") + "!";
        let hint = closest_span_hint(&content, &needle);
        assert!(hint.contains("(truncated)"), "{hint}");
        let rows = hint.lines().filter(|l| l.contains('|')).count();
        assert!((1..=MAX_LINES).contains(&rows), "{rows}");
        assert!(hint.len() <= MAX_BYTES + 200, "{}", hint.len());

        let long_line = format!("{}\n", "y".repeat(10_000));
        let hint = closest_span_hint(&long_line, &"y".repeat(9_000));
        assert!(hint.contains("Closest match (lines 1-1,") && hint.contains("(truncated)"));
        assert!(hint.len() <= MAX_BYTES + 200, "{}", hint.len());
    }

    #[test]
    fn equally_close_windows_pick_the_first() {
        let content = "alpha\nlet value = 1;\nbeta\nlet value = 1;\n";
        let hint = closest_span_hint(content, "let value = 2;");
        assert!(hint.contains("Closest match (lines 2-2,"), "{hint}");
        assert!(!hint.contains("4|"));
    }

    #[tokio::test]
    async fn patch_not_found_error_carries_the_closest_span() {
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
            assert!(
                message.contains("3|    println!(\"{total}\");"),
                "{message}"
            );
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), FILE);
    }

    #[tokio::test]
    async fn crlf_hint_retains_cr_and_reproduces_exact_match() {
        use crate::tools::file::PatchBackend;
        let crlf_file = FILE.replace('\n', "\r\n");
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("crlf.rs");
        std::fs::write(&path, &crlf_file).expect("write crlf file");
        let backend = super::super::LocalPatchBackend::new();
        let path_str = path.to_str().unwrap();

        let err = backend
            .patch_file(
                path_str,
                "let sum = add(1, 2);\n    println!(\"{sum}\");",
                "replaced",
                false,
            )
            .await
            .expect_err("no match");
        let message = err.to_string();
        assert!(
            message.contains("2|    let total = compute(1, 2);\r\n3|    println!(\"{total}\");\r"),
            "{message}"
        );

        let snippet_start = message.find("2|").expect("snippet start");
        let copied: String = message[snippet_start..]
            .split_terminator('\n')
            .map(|row| row.split_once('|').expect("line prefix").1)
            .collect::<Vec<_>>()
            .join("\n");
        let res = backend
            .patch_file(
                path_str,
                &copied,
                "    let total = compute(3, 4);\r\n    println!(\"{total}\");\r",
                false,
            )
            .await
            .expect("copied CRLF snippet must match exactly");
        assert!(res.contains("\"strategy\":\"exact\""), "{res}");
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("compute(3, 4);\r\n"));
    }
}
