//! Caps the delegated results one parent turn gets back, so a fan-out of
//! subagents cannot fill the parent's context window.
//!
//! The results of a turn's `delegate_task` calls share half the parent's
//! remaining headroom (its context length less its last prompt and its output
//! reserve, at 4 characters a token): each gets an equal share, never less
//! than [`MIN_RESULT_CHARS`] and never more than [`MAX_RESULT_CHARS`]. Room
//! that short results leave unused goes to their longer siblings, within that
//! ceiling; a floor share is not real headroom and is never lent. A result
//! still over its cap keeps its head and tail and gains a footer. Its full
//! text is archived with the session's pruned tool results, and the footer
//! names that file for `read_file`.

use std::path::Path;

use hermes_core::ToolResult;
use hermes_intelligence::get_model_context_length;
use serde_json::{Map, Value};

use super::SubAgentOrchestrator;
use crate::context::tool_result_prune::{self, PRUNED_SUBDIR};

/// Most characters one result keeps.
const MAX_RESULT_CHARS: usize = 24_000;
/// Fewest characters a result is cut to, however full the parent is.
const MIN_RESULT_CHARS: usize = 2_000;

/// The parent's context window as of its last request.
#[derive(Clone, Copy)]
struct ParentWindow {
    context_length: u64,
    /// Prompt tokens of the parent's last request; `None` before its first.
    prompt_tokens: Option<u64>,
    output_reserve: u64,
}

impl ParentWindow {
    /// Characters each of `n` results may take, or `None` when the parent's
    /// prompt size is unknown and only the ceiling applies.
    fn share(self, n: usize) -> Option<usize> {
        let used = self.prompt_tokens.filter(|tokens| *tokens > 0)?;
        let headroom = self
            .context_length
            .saturating_sub(used)
            .saturating_sub(self.output_reserve);
        let chars = (headroom / 2 / n as u64).saturating_mul(4);
        Some(
            usize::try_from(chars)
                .unwrap_or(usize::MAX)
                .max(MIN_RESULT_CHARS),
        )
    }
}

impl SubAgentOrchestrator {
    /// Cap the results of one parent turn's `delegate_task` calls in place;
    /// see the module docs. `parent_prompt_tokens` is the prompt size of the
    /// parent's last request.
    pub(crate) fn budget_results(
        &self,
        results: &mut [ToolResult],
        parent_prompt_tokens: Option<u64>,
    ) {
        let parent = &self.cfg.parent_config;
        let window = ParentWindow {
            context_length: get_model_context_length(&parent.model),
            prompt_tokens: parent_prompt_tokens,
            output_reserve: parent.max_tokens.map_or(0, u64::from),
        };
        let archive = tool_result_prune::file_tools_read_this_machine()
            .then(|| self.cfg.hermes_home.join(PRUNED_SUBDIR));
        let session = self.cfg.parent_session_id.as_deref().unwrap_or("");
        apply(
            results,
            window,
            archive.as_deref().map(|dir| (dir, session)),
        );
    }
}

/// Largest common cap under which `lengths` fit the batch's equal-share
/// allowance of `share` each, searched from `share` up to `ceiling`.
fn shared_cap(lengths: &[usize], share: usize, ceiling: usize) -> usize {
    let allowance = lengths.len() * share;
    let (mut lo, mut hi) = (share, ceiling);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if lengths.iter().map(|&len| len.min(mid)).sum::<usize>() <= allowance {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Cap every completed result in `results`. `archive` is the folder and
/// session id for full texts, when `read_file` could open them.
fn apply(results: &mut [ToolResult], parent: ParentWindow, archive: Option<(&Path, &str)>) {
    let rows: Vec<(usize, Map<String, Value>, String)> = results
        .iter()
        .enumerate()
        .filter_map(|(i, result)| {
            let Ok(Value::Object(map)) = serde_json::from_str(&result.content) else {
                return None;
            };
            let text = map
                .get("result")?
                .as_str()
                .filter(|text| !text.is_empty())?
                .to_string();
            Some((i, map, text))
        })
        .collect();
    if rows.is_empty() {
        return;
    }
    let lengths: Vec<usize> = rows
        .iter()
        .map(|(_, _, text)| text.chars().count())
        .collect();
    let mut cap = parent
        .share(rows.len())
        .map_or(MAX_RESULT_CHARS, |share| share.min(MAX_RESULT_CHARS));
    if rows.len() > 1 && cap > MIN_RESULT_CHARS && cap < MAX_RESULT_CHARS {
        let upper = lengths
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
            .min(MAX_RESULT_CHARS);
        if lengths.iter().any(|&len| len < cap) && cap < upper {
            cap = shared_cap(&lengths, cap, upper);
        }
    }
    for ((i, mut map, text), len) in rows.into_iter().zip(lengths) {
        if len <= cap {
            continue;
        }
        let saved = archive.and_then(|(dir, session)| {
            tool_result_prune::create_archive_dir(dir).ok()?;
            let id = map
                .get("sub_agent_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            tool_result_prune::write_archive(dir, session, "delegate_task", id, &text)
        });
        let trimmed = head_tail_with_footer(&text, len, cap, saved.as_deref());
        map.insert("result".into(), trimmed.into());
        map.insert("result_truncated".into(), true.into());
        if let Some(path) = saved {
            map.insert("result_full_path".into(), path.display().to_string().into());
        }
        results[i].content = Value::Object(map).to_string();
    }
}

/// About three quarters of `cap` from the start of `text` and a quarter from
/// its end, each snapped to a line break unless that drops over half of it,
/// then a footer naming `saved` and the `read_file` offset of the omitted
/// middle. `len` is the character count of `text`, which exceeds `cap`.
fn head_tail_with_footer(text: &str, len: usize, cap: usize, saved: Option<&Path>) -> String {
    let head_budget = cap * 3 / 4;
    let tail_budget = cap - head_budget;
    let byte_at = |chars: usize| {
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(at, _)| at)
    };
    let mut head = &text[..byte_at(head_budget)];
    let mut tail = &text[byte_at(len - tail_budget)..];
    if let Some(nl) = head
        .rfind('\n')
        .filter(|&nl| head[..nl].chars().count() * 2 > head_budget)
    {
        head = &head[..nl];
    }
    if let Some(nl) = tail
        .find('\n')
        .filter(|&nl| tail[..nl].chars().count() * 2 < tail_budget)
    {
        tail = &tail[nl + 1..];
    }
    let rule = "─".repeat(8);
    let mut out = format!(
        "{head}\n\n[... middle omitted, see footer ...]\n\n{tail}\n{rule} [SUMMARY TRUNCATED] {rule}\n\
         Showing {} chars (head) + {} chars (tail) of {len} total, trimmed to protect the parent's context window.\n",
        head.chars().count(),
        tail.chars().count(),
    );
    match saved {
        Some(path) => {
            let path = path.display();
            // read_file counts lines from 1; +2 is the line after the head's last.
            let offset = head.matches('\n').count() + 2;
            out.push_str(&format!(
                "Full subagent output saved to: {path}\n\
                 To read the omitted middle: read_file path=\"{path}\" offset={offset} limit=200 \
                 (the file is the complete result; raise or lower offset to page through it).\n"
            ));
        }
        None => out.push_str(
            "Full output could not be stored to disk; the head and tail above are all that was kept.\n",
        ),
    }
    out.push_str(&"─".repeat(37));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn window(
        context_length: u64,
        prompt_tokens: Option<u64>,
        output_reserve: u64,
    ) -> ParentWindow {
        ParentWindow {
            context_length,
            prompt_tokens,
            output_reserve,
        }
    }

    fn completed(id: &str, text: &str) -> ToolResult {
        let body = json!({"sub_agent_id": id, "status": "completed", "result": text});
        ToolResult::ok(id, body.to_string())
    }

    fn batch(lengths: &[usize]) -> Vec<ToolResult> {
        lengths
            .iter()
            .enumerate()
            .map(|(i, &n)| completed(&format!("sub-{i}"), &"x".repeat(n)))
            .collect()
    }

    fn body(result: &ToolResult) -> Value {
        serde_json::from_str(&result.content).unwrap()
    }

    fn truncated(results: &[ToolResult]) -> Vec<usize> {
        (0..results.len())
            .filter(|&i| body(&results[i])["result_truncated"] == json!(true))
            .collect()
    }

    /// Characters of the head and tail a trimmed result kept.
    fn kept_chars(result: &ToolResult) -> usize {
        let text = body(result)["result"].as_str().unwrap().to_string();
        let shown = text.split(" [SUMMARY TRUNCATED]").next().unwrap();
        shown.chars().filter(|&c| c == 'x').count()
    }

    #[test]
    fn results_that_fit_pass_through_unchanged() {
        let mut results = batch(&[1_000, 1_000, 5_000, 8_000]);
        results.push(ToolResult::ok(
            "failed",
            json!({"status": "failed", "error": "boom"}).to_string(),
        ));
        results.push(ToolResult::err("bad", "Invalid JSON params"));
        results.push(completed("empty", ""));
        let before = results.clone();
        // 8,000 tokens of headroom: a 4,000-character share each, 16,000 in all.
        apply(&mut results, window(32_000, Some(20_000), 4_000), None);
        assert_eq!(results, before);
        let mut none: Vec<ToolResult> = Vec::new();
        apply(&mut none, window(32_000, Some(20_000), 4_000), None);
        assert!(none.is_empty());
    }

    #[test]
    fn a_large_sibling_borrows_the_headroom_short_ones_leave() {
        // Two results: an 8,000-character share each. The short one leaves
        // 7,000 unused, so the long one keeps 15,000 rather than 8,000.
        let mut results = batch(&[1_000, 20_000]);
        apply(&mut results, window(32_000, Some(20_000), 4_000), None);
        assert_eq!(truncated(&results), [1]);
        assert_eq!(kept_chars(&results[1]), 15_000);

        // One pass would still trim the 8,000 reply once the 5,000 one fills up.
        let mut results = batch(&[1_000, 8_000, 8_000, 8_000]);
        apply(&mut results, window(32_000, Some(20_000), 4_000), None);
        assert_eq!(truncated(&results), [1, 2, 3]);
        assert!(kept_chars(&results[1]) > 4_000);

        // Borrowing never lifts a result past the ceiling: a 16,000 share
        // could grow to 31,900 here.
        let mut results = batch(&[100, 60_000]);
        apply(&mut results, window(32_000, Some(12_000), 4_000), None);
        assert_eq!(kept_chars(&results[1]), MAX_RESULT_CHARS);
        assert_eq!(shared_cap(&[100, 60_000], 3_000, 10_000), 5_900);
    }

    #[test]
    fn an_over_cap_result_is_archived_whole_and_its_footer_names_the_file() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(PRUNED_SUBDIR);
        let rows: String = (0..3_000)
            .map(|i| format!("row {i:04} of the report\n"))
            .collect();
        let full = format!("HEAD_MARKER\n{rows}TAIL_MARKER");
        let mut results = vec![completed("sub-big", &full)];
        // Prompt size unknown: only the ceiling applies.
        apply(
            &mut results,
            window(200_000, None, 8_000),
            Some((&dir, "sess-1")),
        );

        let out = body(&results[0]);
        let text = out["result"].as_str().unwrap();
        let path = out["result_full_path"].as_str().unwrap();
        assert_eq!(out["result_truncated"], json!(true));
        assert!(text.starts_with("HEAD_MARKER\n") && text.contains("TAIL_MARKER"));
        assert!(text.contains(&format!("read_file path=\"{path}\" offset=")));
        assert_eq!(std::fs::read_to_string(path).unwrap(), full);
        assert!(Path::new(path).starts_with(&dir));
        // Both windows end on a line break, and the offset follows the head.
        let head = text.split("\n\n[... middle omitted").next().unwrap();
        assert!(head.ends_with("of the report"));
        let offset = head.matches('\n').count() + 2;
        assert!(text.contains(&format!("offset={offset} limit=200")));
        let shown: usize = text.lines().filter(|l| l.starts_with("row ")).count();
        assert!(shown > 0 && shown < 3_000);

        // An archive folder that cannot be used leaves the head and tail only.
        let mut results = vec![completed("sub-big", &full)];
        let elsewhere = home.path().join("elsewhere");
        apply(
            &mut results,
            window(200_000, None, 8_000),
            Some((&elsewhere, "sess-1")),
        );
        let out = body(&results[0]);
        assert!(out.get("result_full_path").is_none());
        assert!(out["result"]
            .as_str()
            .unwrap()
            .contains("could not be stored to disk"));
        let mut results = vec![completed("sub-big", &full)];
        apply(&mut results, window(200_000, None, 8_000), None);
        assert!(body(&results[0]).get("result_full_path").is_none());
    }

    #[test]
    fn no_headroom_cuts_each_result_to_the_floor_without_lending() {
        // A full parent leaves only the floor, which a sibling may not borrow.
        for prompt in [30_000, 40_000] {
            let mut results = batch(&[1, 3_000]);
            apply(&mut results, window(32_000, Some(prompt), 4_000), None);
            assert_eq!(truncated(&results), [1]);
            assert_eq!(kept_chars(&results[1]), MIN_RESULT_CHARS);
        }
        assert_eq!(
            window(32_000, Some(40_000), 4_000).share(3),
            Some(MIN_RESULT_CHARS)
        );
        assert_eq!(window(32_000, Some(0), 4_000).share(1), None);
        assert_eq!(window(u64::MAX, Some(1), 0).share(1), Some(usize::MAX));
    }
}
