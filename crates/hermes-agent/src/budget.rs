// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Budget enforcement for tool results.
//!
//! Ensures that tool output doesn't overwhelm the context window by
//! truncating individual results and enforcing aggregate size limits.

use std::collections::HashMap;

use hermes_core::{BudgetConfig, ToolCall, ToolResult};
use hermes_skills::MAX_SKILL_CONTENT_CHARS;

const TRUNCATION_MARKER: &str = "\n\n[... truncated ";
const SHORT_MARKER: &str = "[cut]";
const NOTICE_END: &str = " characters ...]\n\n";

pub(crate) fn is_shortened(body: &str) -> bool {
    // Only a share too small for a full notice can contain a compact cut.
    const LONGEST_NOTICE: usize =
        TRUNCATION_MARKER.len() + usize::MAX.ilog10() as usize + 1 + NOTICE_END.len();
    body.contains(TRUNCATION_MARKER)
        || (body.len() < LONGEST_NOTICE && body.starts_with(SHORT_MARKER))
        || matches!(body, "" | "." | ".." | "..." | "....")
}

/// Keep the longest complete UTF-8 prefix that fits the byte budget.
pub(crate) fn truncate_utf8(text: &mut String, max_bytes: usize) {
    #[expect(clippy::disallowed_methods, reason = "the cut is a character boundary")]
    text.truncate(text.floor_char_boundary(max_bytes));
}

/// Truncate a single result string to a UTF-8 boundary within `max_chars` bytes.
///
/// If the content exceeds `max_chars`, it is truncated and a sentinel
/// message is appended indicating how many characters were removed.
pub fn truncate_result(content: &str, max_chars: usize) -> String {
    if content.len() <= max_chars {
        return content.to_string();
    }
    // Limits are in bytes; cut on a character boundary, as a cut inside a
    // multi-byte character panics.
    let cut = content.floor_char_boundary(max_chars);
    let truncated = &content[..cut];
    let removed = content[cut..].chars().count();
    format!("{truncated}{TRUNCATION_MARKER}{removed} characters ...]")
}

/// Elide the middle of `content` so the returned UTF-8 string never exceeds `max_bytes`.
///
/// Preserves both the start (context/headers) and end (failure summaries, exit codes,
/// final stack frames) of tool output. For tight limits keep a short marker and
/// as much of the final line as fits, down to dots for a sub-5-byte share.
#[must_use]
pub fn elide_middle(content: &str, max_bytes: usize) -> String {
    if content.len() <= max_bytes {
        return content.to_string();
    }
    if max_bytes < SHORT_MARKER.len() {
        return ".".repeat(max_bytes);
    }
    let total_chars = content.chars().count();
    let max_marker = format!("{TRUNCATION_MARKER}{total_chars}{NOTICE_END}");
    if max_bytes <= max_marker.len() {
        let tail = content.len() - (max_bytes - SHORT_MARKER.len());
        return format!(
            "{SHORT_MARKER}{}",
            &content[content.ceil_char_boundary(tail)..]
        );
    }
    let avail = max_bytes - max_marker.len();
    // Divide before multiplying so even a large 32-bit buffer keeps the same 60/40 split.
    let head_budget = avail / 5 * 3 + avail % 5 * 3 / 5;
    let tail_budget = avail - head_budget;
    let head_end = content.floor_char_boundary(head_budget);
    let tail_raw = content.len().saturating_sub(tail_budget).max(head_end);
    let tail_start = content.ceil_char_boundary(tail_raw);
    let removed = content[head_end..tail_start].chars().count();
    let head = &content[..head_end];
    let tail = &content[tail_start..];
    format!("{head}{TRUNCATION_MARKER}{removed}{NOTICE_END}{tail}")
}

/// Enforce budget on a batch of tool results.
///
/// - Each result is individually truncated to `budget.max_result_size_chars`.
/// - If the aggregate size exceeds `budget.max_aggregate_chars`, non-exempt
///   results are fitted by water-filling share allocation with UTF-8-safe
///   middle elision so short siblings stay intact and oversized siblings keep
///   both start and tail summaries within budget.
///
/// Each result is then handed to the file tools as the model of session
/// `session_id` will see it, so a file read counts only if it survived these
/// cuts whole.
pub fn enforce_budget(results: &mut [ToolResult], budget: &BudgetConfig, session_id: Option<&str>) {
    enforce_budget_for_calls(results, &[], budget, session_id);
}

/// Whether a tool result is a skill's own instructions small enough to keep
/// whole: a named `skill_view` call without a non-empty `file_path` (read as the
/// tool reads it) whose result is at most [`MAX_SKILL_CONTENT_CHARS`] bytes.
/// A `file_path` read, unreadable arguments or a larger result get the
/// normal cuts and pruning. The budget cuts and pruning both apply this rule.
pub(crate) fn keeps_skill_view_whole(name: &str, arguments: &str, content: &str) -> bool {
    name == "skill_view"
        && content.len() <= MAX_SKILL_CONTENT_CHARS
        && serde_json::from_str::<serde_json::Value>(arguments).is_ok_and(|args| {
            args.get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| !name.trim().is_empty())
                && args
                    .get("file_path")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|path| path.trim().is_empty())
        })
}

/// Enforce budget on a batch of tool results while keeping a skill's own
/// instructions whole (see [`keeps_skill_view_whole`]), matching `hermes -s`
/// preloads, so a skill neither truncates itself nor crowds out small sibling
/// results.
pub fn enforce_budget_for_calls(
    results: &mut [ToolResult],
    tool_calls: &[ToolCall],
    budget: &BudgetConfig,
    session_id: Option<&str>,
) {
    let calls: HashMap<&str, &ToolCall> = tool_calls
        .iter()
        .filter(|call| !call.id.is_empty())
        .map(|call| (call.id.as_str(), call))
        .collect();
    // Decided once before any cut, so a result cut in step 1 cannot become
    // exempt in step 2.
    let exempt: Vec<bool> = results
        .iter()
        .map(|result| {
            !result.is_error
                && calls.get(result.tool_call_id.as_str()).is_some_and(|call| {
                    keeps_skill_view_whole(
                        &call.function.name,
                        &call.function.arguments,
                        &result.content,
                    )
                })
        })
        .collect();
    cut_to_budget(results, budget, &exempt);
    for result in results.iter() {
        hermes_core::file_edit::settle_view(session_id, &result.tool_call_id, &result.content);
    }
}

fn cut_to_budget(results: &mut [ToolResult], budget: &BudgetConfig, exempt: &[bool]) {
    let per_result = budget.max_result_size_chars;
    let mut active: Vec<_> = results
        .iter_mut()
        .zip(exempt)
        .filter(|(_, skip)| !**skip)
        .map(|(result, _)| {
            let shown = &mut result.content;
            // Keep the original until we know whether the round needs a tighter cut.
            let original = (shown.len() > per_result).then(|| {
                let capped = truncate_result(shown, per_result);
                std::mem::replace(shown, capped)
            });
            (shown, original)
        })
        .collect();
    let mut remaining = budget.max_aggregate_chars;
    if active.iter().map(|(shown, _)| shown.len()).sum::<usize>() <= remaining {
        return;
    }

    // Short results donate unused bytes. Break ties in the original call order.
    active.sort_by_key(|(shown, _)| shown.len());
    let count = active.len();
    for (pos, (shown, original)) in active.into_iter().enumerate() {
        let limit = remaining.div_ceil(count - pos).min(per_result);
        let source = original.as_deref().unwrap_or(shown);
        if source.len() > limit {
            *shown = elide_middle(source, limit);
        }
        remaining -= shown.len();
    }
}

/// Check whether the aggregate size of tool results is within budget.
///
/// Returns `true` if the total character count of all results does not
/// exceed `max_aggregate`.
pub fn check_aggregate_budget(results: &[ToolResult], max_aggregate: usize) -> bool {
    let total: usize = results.iter().map(|r| r.content.len()).sum();
    total <= max_aggregate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforce_budget_hands_the_file_tools_each_result_as_cut() {
        static SEEN: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
        fn record(session_id: Option<&str>, call_id: &str, shown: &str) {
            // Other tests in this binary settle too; keep only this test's session.
            if session_id == Some("budget-session") {
                SEEN.lock()
                    .unwrap()
                    .push((call_id.to_string(), shown.to_string()));
            }
        }
        hermes_core::file_edit::set_view_settler(record);
        let budget = BudgetConfig {
            max_result_size_chars: 10,
            ..BudgetConfig::default()
        };
        let mut results = vec![
            ToolResult::ok("budget-call-a", "short"),
            ToolResult::ok("budget-call-b", "a".repeat(50)),
        ];
        enforce_budget(&mut results, &budget, Some("budget-session"));
        let seen: Vec<(String, String)> = SEEN
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id.starts_with("budget-call-"))
            .cloned()
            .collect();
        assert_eq!(
            seen,
            vec![
                ("budget-call-a".to_string(), "short".to_string()),
                ("budget-call-b".to_string(), results[1].content.clone()),
            ]
        );
        assert!(results[1].content.contains("truncated"));
    }

    #[test]
    fn test_truncate_result_under_limit() {
        let content = "hello world";
        let truncated = truncate_result(content, 100);
        assert_eq!(truncated, "hello world");
    }

    #[test]
    fn test_truncate_result_over_limit() {
        let content = "a".repeat(200);
        let truncated = truncate_result(&content, 100);
        assert_eq!(
            truncated,
            format!("{}\n\n[... truncated 100 characters ...]", "a".repeat(100))
        );
    }

    #[test]
    fn truncation_keeps_the_longest_valid_prefix_at_every_byte_limit() {
        let input = "aé日🌏";
        for limit in (0..=input.len()).chain([usize::MAX]) {
            let mut text = input.to_owned();
            truncate_utf8(&mut text, limit);
            assert!(input.starts_with(&text));
            assert!(text.len() <= limit);
            if let Some(next) = input[text.len()..].chars().next() {
                assert!(text.len() + next.len_utf8() > limit);
            }
        }
    }

    #[test]
    fn truncate_result_cuts_multi_byte_text_on_a_character_boundary() {
        // 'é' is 2 bytes, so a 5-byte limit falls inside the third one.
        let content = "é".repeat(10);
        let truncated = truncate_result(&content, 5);
        assert!(truncated.starts_with("éé\n"), "{truncated}");
        assert!(truncated.contains("[... truncated 8 characters ...]"));
    }

    #[test]
    fn enforce_budget_handles_multi_byte_results() {
        let mut results = vec![ToolResult {
            tool_call_id: "1".into(),
            content: "日本語".repeat(500),
            is_error: false,
        }];
        let budget = BudgetConfig {
            max_result_size_chars: 1_001,
            max_aggregate_chars: 401,
        };
        enforce_budget(&mut results, &budget, None);
        assert!(results[0].content.starts_with('日'));
        assert!(results[0].content.contains("truncated"));
    }

    #[test]
    fn test_enforce_budget_per_result() {
        let mut results = vec![
            ToolResult::ok("1", "x".repeat(500)),
            ToolResult::ok("2", "y".repeat(200)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 300,
            max_aggregate_chars: 1_000_000,
        };
        enforce_budget(&mut results, &budget, None);
        assert!(results[0].content.len() <= 350);
        assert_eq!(results[1].content.len(), 200);
    }

    #[test]
    fn test_check_aggregate_budget_pass() {
        let results = vec![ToolResult::ok("1", "hello"), ToolResult::ok("2", "world")];
        assert!(check_aggregate_budget(&results, 100));
    }

    #[test]
    fn test_check_aggregate_budget_fail() {
        let results = vec![ToolResult::ok("1", "x".repeat(500))];
        assert!(!check_aggregate_budget(&results, 100));
    }

    fn make_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            function: hermes_core::FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
            extra_content: None,
        }
    }

    #[test]
    fn skill_view_loads_whole_without_spilling_small_siblings() {
        let skill = "s".repeat(25_000);
        let calls = vec![
            make_call("sk", "skill_view", r#"{"name":"big"}"#),
            make_call("ok", "terminal", r#"{"command":"echo ok"}"#),
            make_call("b1", "terminal", r#"{"command":"cat a"}"#),
            make_call("b2", "terminal", r#"{"command":"cat b"}"#),
        ];
        let mut results = vec![
            ToolResult::ok("sk", skill.clone()),
            ToolResult::ok("ok", "done"),
            ToolResult::ok("b1", "x".repeat(600)),
            ToolResult::ok("b2", "y".repeat(600)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 1_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert_eq!(results[0].content, skill);
        assert_eq!(results[1].content, "done");
        assert!(results[2].content.contains("truncated"));
        assert!(results[3].content.contains("truncated"));
    }

    #[test]
    fn skill_view_alone_over_aggregate_leaves_small_sibling_untouched() {
        let skill = "s".repeat(25_000);
        let calls = vec![
            make_call("sk", "skill_view", r#"{"name":"big"}"#),
            make_call("ok", "terminal", r#"{"command":"echo ok"}"#),
        ];
        let mut results = vec![
            ToolResult::ok("sk", skill.clone()),
            ToolResult::ok("ok", "a".repeat(500)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 1_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert_eq!(results[0].content, skill);
        assert_eq!(results[1].content, "a".repeat(500));
    }

    #[test]
    fn skill_view_error_and_empty_call_id_are_not_exempt() {
        let calls = vec![
            make_call("sk_err", "skill_view", r#"{"name":"missing"}"#),
            make_call("", "skill_view", r#"{"name":"empty-id"}"#),
        ];
        let mut results = vec![
            ToolResult::err("sk_err", "e".repeat(2_000)),
            ToolResult::ok("", "x".repeat(2_000)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 10_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert!(results[0].content.contains("truncated"));
        assert!(results[1].content.contains("truncated"));
    }

    #[test]
    fn skill_view_file_reads_and_unreadable_arguments_get_the_normal_cuts() {
        let calls = vec![
            make_call("file", "skill_view", r#"{"name":"s","file_path":"ref.md"}"#),
            make_call("bad", "skill_view", "not json"),
            make_call("blank", "skill_view", r#"{"name":"s","file_path":"  "}"#),
            make_call("num", "skill_view", r#"{"name":"s","file_path":5}"#),
        ];
        let mut results: Vec<ToolResult> = ["file", "bad", "blank", "num"]
            .iter()
            .map(|id| ToolResult::ok(*id, "r".repeat(2_000)))
            .collect();
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 1_500,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        // The tool reads a blank or non-string `file_path` as absent.
        assert_eq!(results[2].content, "r".repeat(2_000));
        assert_eq!(results[3].content, "r".repeat(2_000));
        // The other 2 take the per-result cut, then share the aggregate.
        for cut in &results[..2] {
            assert!(cut.content.contains("truncated"), "{}", cut.content);
            assert!(cut.content.len() < 1_000, "{}", cut.content.len());
        }
    }

    #[test]
    fn skill_view_is_kept_whole_only_up_to_the_ceiling() {
        let calls = vec![
            make_call("at", "skill_view", r#"{"name":"at"}"#),
            make_call("over", "skill_view", r#"{"name":"over"}"#),
        ];
        let at = "a".repeat(MAX_SKILL_CONTENT_CHARS);
        let mut results = vec![
            ToolResult::ok("at", at.clone()),
            ToolResult::ok("over", "o".repeat(MAX_SKILL_CONTENT_CHARS + 1)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 10_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert_eq!(results[0].content, at);
        assert_eq!(
            results[1].content,
            truncate_result(&"o".repeat(MAX_SKILL_CONTENT_CHARS + 1), 1_000)
        );
    }

    #[test]
    fn keeps_skill_view_whole_needs_the_tool_name() {
        assert!(keeps_skill_view_whole("skill_view", r#"{"name":"s"}"#, "x"));
        assert!(!keeps_skill_view_whole("read_file", r#"{"name":"s"}"#, "x"));
    }

    #[test]
    fn skill_view_requires_a_nonblank_skill_name() {
        for args in ["null", "[]", "{}", r#"{"name":2}"#, r#"{"name":"  "}"#] {
            assert!(
                !keeps_skill_view_whole("skill_view", args, "text"),
                "{args}"
            );
        }
    }

    #[test]
    fn a_literal_ellipsis_does_not_mark_a_complete_skill_as_shortened() {
        use crate::agent_loop::is_complete_skill_view;

        let complete =
            |body: &str| is_complete_skill_view("s", "skill_view", r#"{"name":"s"}"#, body);
        assert!(complete("[...] keep the whole section"));
        let longest = format!("{TRUNCATION_MARKER}{}{NOTICE_END}", usize::MAX).len();
        for bytes in [longest, 9_000] {
            for marker in ["[...]", "[cut]"] {
                let original = format!("{marker}{}", "x".repeat(bytes - marker.len()));
                assert!(complete(&original));
            }
        }
        let compact = format!("[cut]{}", "x".repeat(longest - 6));
        assert!(!complete(&compact));
    }

    #[test]
    fn short_shares_do_not_make_an_oversized_skill_look_complete() {
        use crate::agent_loop::is_complete_skill_view;

        let args = r#"{"name":"big"}"#;
        let calls = [make_call("big", "skill_view", args)];
        let source = format!("{}END", "日".repeat(MAX_SKILL_CONTENT_CHARS / 3 + 1));
        for cap in [0, 1, 2, 3, 4, 5, 6, 8, 10, 11, 35, 50, 100] {
            let mut result = [ToolResult::ok("big", &source)];
            let limits = BudgetConfig {
                max_result_size_chars: 100,
                max_aggregate_chars: cap,
            };
            enforce_budget_for_calls(&mut result, &calls, &limits, None);
            let shown = &result[0].content;
            assert!(shown.len() <= cap, "{cap}: {shown}");
            assert!(
                !is_complete_skill_view("big", "skill_view", args, shown),
                "{cap}: {shown}"
            );
            if cap >= 8 {
                assert!(shown.ends_with("END"), "{cap}: {shown}");
            }
        }
        assert!(is_complete_skill_view(
            "big",
            "skill_view",
            args,
            "Run the tests."
        ));
    }

    #[test]
    fn elide_middle_preserves_head_tail_utf8_and_strict_byte_cap() {
        assert_eq!(elide_middle("short", 100), "short");

        let content = format!("HEAD_MARKER {} TAIL_ERROR_EXIT_1", "é日本".repeat(200));
        let cut = elide_middle(&content, 160);
        assert!(cut.len() <= 160, "cut len {} exceeded 160", cut.len());
        assert!(cut.starts_with("HEAD_MARKER"), "{cut}");
        assert!(cut.contains("[... truncated "), "{cut}");
        assert!(cut.ends_with("TAIL_ERROR_EXIT_1"), "{cut}");

        // Tiny budgets smaller than the marker itself stay within max_bytes and UTF-8 safe.
        assert_eq!(elide_middle("ééééé", 0), "");
        assert_eq!(elide_middle("ééééé", 4), "....");
        assert_eq!(elide_middle("ééééé", 5), "[cut]");
        assert_eq!(elide_middle("ééééé", 6), "[cut]");
        assert_eq!(elide_middle("ééééé", 7), "[cut]é");
        assert_eq!(elide_middle("ééééé", 10), "ééééé");

        // Even an exact notice-sized share must leave room for the failure tail.
        let exact_src = format!("{}{}{}", "H".repeat(40), "M".repeat(120), "T".repeat(40));
        let marker_len = format!(
            "{TRUNCATION_MARKER}{} characters ...]\n\n",
            exact_src.chars().count()
        )
        .len();
        for cap in [marker_len - 1, marker_len] {
            let cut = elide_middle(&exact_src, cap);
            assert_eq!(
                cut,
                format!("{SHORT_MARKER}{}", "T".repeat(cap - SHORT_MARKER.len()))
            );
            assert!(is_shortened(&cut));
        }
        let wide = format!("{} exit 42", "日".repeat(192));
        let cut = elide_middle(&wide, marker_len);
        assert!(cut.starts_with(SHORT_MARKER) && cut.ends_with(" exit 42"));
        assert!(cut.len() <= marker_len);

        for (available, prefix) in [(1, 0), (2, 1), (3, 1), (4, 2), (5, 3), (53, 31)] {
            let split = elide_middle(&exact_src, marker_len + available);
            let (head, tail) = split.split_once(TRUNCATION_MARKER).expect("marker present");
            let (_, tail_body) = tail.split_once("...]\n\n").expect("marker suffix");
            assert_eq!(head, "H".repeat(prefix));
            assert_eq!(tail_body, "T".repeat(available - prefix));
        }
    }

    #[test]
    fn combined_caps_keep_the_real_tail_and_count_only_one_omission() {
        let log = format!("BEGIN {} END failure 42", "日".repeat(300));
        let mut results = vec![
            ToolResult::ok("short", "ok"),
            ToolResult::ok("long", log.clone()),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 240,
            max_aggregate_chars: 120,
        };
        enforce_budget(&mut results, &budget, None);
        assert_eq!(results[0].content, "ok");
        let shown = &results[1].content;
        assert!(shown.len() <= 118);
        assert!(shown.starts_with("BEGIN "), "{shown}");
        assert!(shown.ends_with(" END failure 42"), "{shown}");
        let (head, rest) = shown.split_once(TRUNCATION_MARKER).unwrap();
        let (count, tail) = rest.split_once(" characters ...]\n\n").unwrap();
        let missing = log.chars().count() - head.chars().count() - tail.chars().count();
        assert_eq!(count, missing.to_string());
        assert_eq!(shown.matches(TRUNCATION_MARKER).count(), 1);
    }

    #[test]
    fn an_exact_fit_keeps_its_buffer_when_a_sibling_needs_both_cuts() {
        let mut results = [ToolResult::ok("a", "日月"), ToolResult::ok("b", "failed!")];
        let before = results[0].content.as_ptr();
        let budget = BudgetConfig {
            max_result_size_chars: 6,
            max_aggregate_chars: 12,
        };
        enforce_budget(&mut results, &budget, None);
        assert_eq!(results[0].content, "日月");
        assert_eq!(results[0].content.as_ptr(), before);
        assert_eq!(results[1].content, "[cut]!");
    }

    #[test]
    fn spare_bytes_from_the_first_cut_do_not_cost_a_sibling_its_tail() {
        let log = format!("{} exit 42", "x".repeat(4_992));
        let mut results = [ToolResult::ok("a", &log), ToolResult::ok("b", &log)];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 2_060,
        };
        enforce_budget(&mut results, &budget, None);
        for result in results {
            assert_eq!(result.content, elide_middle(&log, 1_000));
            assert!(result.content.ends_with(" exit 42"));
        }
    }

    #[test]
    fn a_roomy_aggregate_share_cannot_restore_bytes_past_the_individual_limit() {
        let source = format!("{}ERROR", "x".repeat(96));
        let budget = BudgetConfig {
            max_result_size_chars: 100,
            max_aggregate_chars: 119,
        };
        let mut result = [ToolResult::ok("call", &source)];
        enforce_budget(&mut result, &budget, None);
        assert_eq!(result[0].content, elide_middle(&source, 100));
        assert!(result[0].content.ends_with("ERROR"));
    }

    #[test]
    fn parallel_round_fits_strict_aggregate_budget_and_keeps_tails_and_short_siblings() {
        let mut results: Vec<ToolResult> = (0..20)
            .map(|i| {
                let text = if i < 2 {
                    format!("short-{i}")
                } else {
                    format!(
                        "START_{i:02} {} FAILED_SUMMARY_{i:02}",
                        "log line payload ".repeat(80)
                    )
                };
                ToolResult::ok(format!("call_{i}"), text)
            })
            .collect();
        let budget = BudgetConfig {
            max_result_size_chars: 10_000,
            max_aggregate_chars: 2_400,
        };
        enforce_budget(&mut results, &budget, None);

        let total_bytes: usize = results.iter().map(|r| r.content.len()).sum();
        assert!(
            check_aggregate_budget(&results, budget.max_aggregate_chars),
            "aggregate {total_bytes} exceeded {}",
            budget.max_aggregate_chars
        );
        // Short siblings stay completely intact.
        assert_eq!(results[0].content, "short-0");
        assert_eq!(results[1].content, "short-1");
        // Oversized siblings keep both head and tail summaries.
        for (i, res) in results.iter().enumerate().skip(2) {
            assert!(
                res.content.starts_with(&format!("START_{i:02}")),
                "{}",
                res.content
            );
            assert!(res.content.contains("[... truncated "), "{}", res.content);
            assert!(
                res.content.ends_with(&format!("FAILED_SUMMARY_{i:02}")),
                "{}",
                res.content
            );
        }
    }

    #[test]
    fn wide_parallel_round_with_ultra_tight_budget_never_overflows() {
        let mut results: Vec<ToolResult> = (0..50)
            .map(|i| ToolResult::ok(format!("c{i}"), "x".repeat(500)))
            .collect();
        let budget = BudgetConfig {
            max_result_size_chars: 500,
            max_aggregate_chars: 500,
        };
        enforce_budget(&mut results, &budget, None);
        let total: usize = results.iter().map(|r| r.content.len()).sum();
        assert!(total <= budget.max_aggregate_chars, "total={total}");
        assert!(results.iter().all(|r| r.content == "[cut]xxxxx"));

        // Remainder byte (+1 bonus) goes to earlier oversized sibling rather than subtracting.
        let mut pair = vec![
            ToolResult::ok("p0", "a".repeat(20)),
            ToolResult::ok("p1", "b".repeat(20)),
        ];
        let odd_budget = BudgetConfig {
            max_result_size_chars: 20,
            max_aggregate_chars: 11,
        };
        enforce_budget(&mut pair, &odd_budget, None);
        assert_eq!(pair[0].content, "[cut]a");
        assert_eq!(pair[1].content, "[cut]");
    }
}
