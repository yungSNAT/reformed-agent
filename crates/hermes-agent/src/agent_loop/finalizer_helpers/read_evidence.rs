// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

enum ReadEvidence {
    Invalid,
    Missing(usize),
    Structured(usize, String),
    Text(usize, usize, String),
    Matching(usize, String),
}

struct ReadRecord {
    raw_path: String,
    evidence: ReadEvidence,
}

struct SearchRecord {
    result_idx: usize,
    path: Option<PathBuf>,
    pattern: String,
    text: String,
}

fn is_tool_error_json(obj: &serde_json::Map<String, Value>) -> bool {
    if obj.get("success") == Some(&Value::Bool(false)) {
        return true;
    }
    obj.get("status").and_then(Value::as_str).is_some_and(|s| {
        matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "error" | "failed" | "failure" | "denied" | "blocked"
        )
    })
}

fn missing_read_evidence(
    obj: &serde_json::Map<String, Value>,
    path: &str,
    root: &Path,
    result: usize,
) -> ReadEvidence {
    let missing_file = obj.len() == 1
        && obj
            .get("error")
            .and_then(Value::as_str)
            .and_then(|s| {
                s.strip_prefix("Tool execution failed: I/O error: Failed to read file '")
                    .or_else(|| s.strip_prefix("Tool execution failed: Failed to read file '"))
            })
            .and_then(|s| s.rsplit_once("': "))
            .is_some_and(|(reported, reason)| {
                !reported.is_empty()
                    && (reason.ends_with(" (os error 2)") || reason.ends_with(" (os error 3)"))
                    && root.join(reported) == root.join(path)
            });
    if missing_file {
        ReadEvidence::Missing(result)
    } else {
        ReadEvidence::Invalid
    }
}

fn is_json_container_text(text: &str) -> bool {
    text.trim_start().starts_with(['{', '['])
        && serde_json::from_str::<Value>(text).is_ok_and(|v| v.is_object() || v.is_array())
}

fn read_evidence(
    body: &str,
    path: &str,
    root: &Path,
    user: &str,
    value: Option<&str>,
    call: usize,
    result: usize,
) -> ReadEvidence {
    let Ok(reply) = serde_json::from_str::<Value>(body) else {
        return ReadEvidence::Invalid;
    };
    let Some(obj) = reply.as_object() else {
        return if reply.is_array() {
            ReadEvidence::Structured(result, body.to_string())
        } else {
            ReadEvidence::Invalid
        };
    };
    if obj.get("error").is_some_and(|v| !v.is_null()) {
        return missing_read_evidence(obj, path, root, result);
    }
    if is_tool_error_json(obj) {
        return ReadEvidence::Invalid;
    }
    let Some(text) = (obj.len() == 1)
        .then(|| obj.get("result").and_then(Value::as_str))
        .flatten()
    else {
        return ReadEvidence::Structured(result, body.to_string());
    };
    if budget::is_shortened(text) {
        return ReadEvidence::Invalid;
    }
    if is_json_container_text(text) {
        return ReadEvidence::Structured(result, text.to_string());
    }
    if value.is_some_and(|answer| read_contains_requested_value(user, answer, text)) {
        ReadEvidence::Matching(call, text.to_string())
    } else {
        ReadEvidence::Text(call, result, text.to_string())
    }
}

fn is_turn_user_boundary(msg: &Message) -> bool {
    msg.role == MessageRole::User
        && !msg
            .content
            .as_deref()
            .is_some_and(is_synthetic_finalizer_retry_prompt)
}

// Pair current-turn tool calls with later tool results matching tool name and call id.
fn paired_turn_tool_calls<'a>(
    messages: &'a [Message],
    tool_name: &str,
) -> Vec<(usize, usize, Value, &'a str)> {
    let mut completed = HashMap::new();
    let mut paired = Vec::new();
    for (idx, msg) in messages
        .iter()
        .enumerate()
        .rev()
        .take_while(|(_, m)| !is_turn_user_boundary(m))
    {
        if msg.role == MessageRole::Tool && msg.name.as_deref() == Some(tool_name) {
            if let (Some(id), Some(body)) = (
                msg.tool_call_id.as_deref().filter(|s| !s.is_empty()),
                msg.content.as_deref(),
            ) {
                completed.insert(id, (idx, body));
            }
            continue;
        }
        if msg.role != MessageRole::Assistant {
            continue;
        }
        for call in msg.tool_calls.iter().flatten() {
            if call.function.name != tool_name {
                continue;
            }
            let Some((result_idx, body)) = completed.remove(call.id.as_str()) else {
                continue;
            };
            if let Ok(args) = serde_json::from_str::<Value>(&call.function.arguments) {
                paired.push((idx, result_idx, args, body));
            }
        }
    }
    paired
}

fn current_reads(
    messages: &[Message],
    user: &str,
    value: Option<&str>,
    root: &Path,
) -> HashMap<PathBuf, Vec<ReadRecord>> {
    let mut reads: HashMap<_, Vec<_>> = HashMap::new();
    for (call_idx, result_idx, args, body) in paired_turn_tool_calls(messages, "read_file") {
        let Some(path) = args["path"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        reads.entry(root.join(path)).or_default().push(ReadRecord {
            raw_path: path.to_string(),
            evidence: read_evidence(body, path, root, user, value, call_idx, result_idx),
        });
    }
    reads
}

fn has_usable_read(records: &[ReadRecord]) -> bool {
    records
        .iter()
        .any(|r| !matches!(r.evidence, ReadEvidence::Invalid))
}

fn collect_search_entries(obj: &serde_json::Map<String, Value>) -> Option<String> {
    if let Some(matches) = obj.get("matches").and_then(Value::as_array) {
        let lines: Vec<String> = matches
            .iter()
            .filter_map(|hit| {
                let parts: Vec<&str> = ["file", "content"]
                    .into_iter()
                    .filter_map(|k| hit.get(k).and_then(Value::as_str))
                    .collect();
                (!parts.is_empty()).then(|| parts.join(": "))
            })
            .collect();
        return Some(lines.join("\n"));
    }
    let files = obj.get("files").and_then(Value::as_array)?;
    let mut lines = Vec::new();
    for entry in files {
        if let Some(path) = entry
            .as_str()
            .or_else(|| entry.get("path").and_then(Value::as_str))
        {
            lines.push(path);
        }
    }
    Some(lines.join("\n"))
}

fn search_result_text(body: &str) -> Option<String> {
    let reply = serde_json::from_str::<Value>(body).ok()?;
    let obj = reply.as_object()?;
    if obj.get("error").is_some_and(|v| !v.is_null())
        || obj.get("truncated").and_then(Value::as_bool) == Some(true)
        || is_tool_error_json(obj)
    {
        return None;
    }
    if let Some(entries) = collect_search_entries(obj) {
        return Some(entries);
    }
    obj.get("result")
        .and_then(Value::as_str)
        .filter(|text| !budget::is_shortened(text))
        .map(str::to_string)
}

fn current_searches(messages: &[Message], root: &Path) -> Vec<SearchRecord> {
    let has_search_result = messages
        .iter()
        .rev()
        .take_while(|m| !is_turn_user_boundary(m))
        .any(|m| m.role == MessageRole::Tool && m.name.as_deref() == Some("search_files"));
    if !has_search_result {
        return Vec::new();
    }
    let mut searches = Vec::new();
    for (_, result_idx, args, body) in paired_turn_tool_calls(messages, "search_files") {
        let Some(pattern) = args["pattern"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(text) = search_result_text(body) else {
            continue;
        };
        let path = args["path"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|p| root.join(p));
        searches.push(SearchRecord {
            result_idx,
            path,
            pattern: pattern.to_string(),
            text,
        });
    }
    searches
}

fn branch_reads_satisfy(
    records: &[ReadRecord],
    token: &str,
    cite_file: bool,
    answer: &str,
    after_idx: Option<usize>,
) -> bool {
    let all_ordered_text = records.iter().all(|r| {
        matches!(
            r.evidence,
            ReadEvidence::Matching(start, _) | ReadEvidence::Text(start, _, _)
                if after_idx.is_none_or(|m| start > m)
        )
    });
    if !all_ordered_text {
        return false;
    }
    records
        .iter()
        .any(|r| matches!(r.evidence, ReadEvidence::Matching(_, _)))
        || (cite_file && names_read_file(answer, token))
}

// No condition means both files are required. An unfamiliar condition must
// not let a matching value in the wrong branch satisfy a request.
fn conditional_read_supported(
    user: &str,
    first: &str,
    next: &str,
    primary: &[ReadRecord],
    backup: &[ReadRecord],
    cite_file: bool,
    answer: &str,
) -> Option<bool> {
    let (_, tail) = user.split_once(first)?;
    let (gap, _) = tail.split_once(next)?;
    if !gap.split_whitespace().any(|word| {
        word.trim_matches(|c: char| c.is_ascii_punctuation())
            .eq_ignore_ascii_case("if")
    }) {
        return None;
    }
    static MISSING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)^['"`]?(?:\s+first)?[.,;:]?\s+(?:only\s+)?if\s+(?:it\s+is\s+)?(?:missing|not\s+found|absent)[,:]?\s+(?:then\s+)?(?:please\s+)?(?:(?:use\s+)?read_file(?:\s+(?:on|from))?|read|consult)\s+['"`]?$"#,
        )
        .expect("valid missing-file condition")
    });
    if primary.is_empty() || first == next || !MISSING.is_match(gap) {
        return Some(false);
    }
    if backup.is_empty() {
        return Some(branch_reads_satisfy(
            primary, first, cite_file, answer, None,
        ));
    }
    let mut last_missing = 0;
    for read in primary {
        let ReadEvidence::Missing(end) = read.evidence else {
            return Some(false);
        };
        last_missing = last_missing.max(end);
    }
    Some(branch_reads_satisfy(
        backup,
        next,
        cite_file,
        answer,
        Some(last_missing),
    ))
}
