fn explicit_task_anchors(messages: &[Message]) -> Vec<String> {
    let Some(user) = latest_user_content(messages) else {
        return Vec::new();
    };
    let mut anchors = Vec::new();
    for raw in user.split_whitespace() {
        let token = raw
            .trim()
            .trim_matches(|ch: char| {
                matches!(
                    ch,
                    '`' | '"' | '\'' | ',' | ';' | ':' | '.' | '(' | ')' | '[' | ']' | '{' | '}'
                )
            })
            .trim_start_matches('#');
        if token.len() < 4 {
            continue;
        }
        let token_lc = token.to_ascii_lowercase();
        let explicit = token.contains('@')
            || token.starts_with('/')
            || token.starts_with("http://")
            || token.starts_with("https://")
            || token.contains(".rs")
            || token.contains(".py")
            || token.contains('_')
            || token.contains('-')
            || token.contains('/')
            || token_lc.contains("gmail")
            || token_lc.contains("google")
            || token_lc.contains("solana")
            || token_lc.contains("telegram")
            || token_lc.contains("contextlattice")
            || token_lc.contains("algotrader")
            || token_lc.contains("hermes");
        if explicit {
            anchors.push(token_lc);
        }
    }
    anchors.sort();
    anchors.dedup();
    anchors.truncate(12);
    anchors
}

// Record completed work when it runs. A rewrite or compaction can remove or repeat messages.
enum CompletedFile {
    Read(String),
    Patch(String),
}

fn completed_files(calls: &[ToolCall], result: &Message) -> Option<Vec<CompletedFile>> {
    if result.role != MessageRole::Tool {
        return None;
    }
    let name = result.name.as_deref()?;
    if !matches!(name, "read_file" | "patch") {
        return None;
    }
    let id = result.tool_call_id.as_ref()?;
    let call = calls
        .iter()
        .find(|call| &call.id == id && call.function.name == name)?;
    let mut text = result.content.as_deref()?;
    if name == "patch" {
        // Both patch formats can append a stale-read warning after the JSON.
        text = text.split("\n\nWarning: ").next()?;
    }
    let body: Value = serde_json::from_str(text).ok()?;
    if body.get("error").is_some() {
        return None;
    }
    let args: Value = serde_json::from_str(&call.function.arguments).ok()?;
    let path = args["path"].as_str().filter(|s| !s.trim().is_empty());
    if name == "read_file" && body["result"].is_string() {
        return Some(vec![CompletedFile::Read(path?.to_owned())]);
    }
    if name != "patch" || body["status"] != "ok" {
        return None;
    }
    if body.get("files_modified").is_none() {
        let edited = body["replacements"].as_u64().is_some_and(|n| n > 0)
            || body["addressing"] == "hashline";
        let file = path?;
        return edited.then(|| vec![CompletedFile::Patch(file.to_owned())]);
    }
    args["patch"].as_str().filter(|s| !s.trim().is_empty())?;

    // V4A returns the actual absolute paths, including both ends of a move.
    let mut files = Vec::new();
    let base = std::env::var_os("TERMINAL_CWD")
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_dir().ok());
    for key in ["files_modified", "files_created", "files_deleted"] {
        for item in body[key].as_array()? {
            let name = item.as_str()?;
            let parts = if key == "files_modified" { 2 } else { 1 };
            for file in name.splitn(parts, " -> ") {
                if file.trim().is_empty() {
                    return None;
                }
                files.push(CompletedFile::Patch(file.to_owned()));
                if let Some(relative) = base
                    .as_ref()
                    .and_then(|base| std::path::Path::new(file).strip_prefix(base).ok())
                    .and_then(|path| path.to_str())
                    .filter(|s| !s.is_empty())
                {
                    files.push(CompletedFile::Patch(relative.to_owned()));
                }
            }
        }
    }
    Some(files)
}

fn file_mentions<'a>(
    text: &'a str,
    path: &'a str,
) -> impl Iterator<Item = std::ops::Range<usize>> + 'a {
    text.match_indices(path).filter_map(move |(at, file)| {
        // Keep leading dots and internal spaces. An underscore can be part of a file name.
        let before = text[..at].trim_end_matches(['`', '\'', '"', '(', '[', '*']);
        let end = at + file.len();
        let after = text[end..]
            .trim_start_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
        (before.chars().next_back().is_none_or(char::is_whitespace)
            && after.chars().next().is_none_or(char::is_whitespace))
        .then_some(at..end)
    })
}

fn all_named_files_completed<'a>(user: &str, paths: impl Iterator<Item = &'a str>) -> bool {
    // Mask exact mentions at their original byte offsets. A word in a quoted path
    // cannot account for a second file with that name elsewhere in the request.
    let mut remaining = user.to_owned();
    let mut matched = false;
    for path in paths {
        for span in file_mentions(user, path) {
            remaining.replace_range(span, &" ".repeat(path.len()));
            matched = true;
        }
    }
    matched
        && remaining.split_whitespace().all(|raw| {
            let word = raw
                .trim_start_matches(['`', '\'', '"', '(', '[', '*'])
                .trim_end_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
            !word.contains(['/', '\\'])
                && (std::path::Path::new(word).extension().is_none() || word.parse::<f64>().is_ok())
        })
}

fn completed_requested_edit(messages: &[Message], files: &[CompletedFile]) -> bool {
    let Some(user) = latest_user_content(messages) else {
        return false;
    };
    all_named_files_completed(
        &user,
        files.iter().filter_map(|file| match file {
            CompletedFile::Patch(path) => Some(path.as_str()),
            CompletedFile::Read(_) => None,
        }),
    ) && !detect_research_evidence_intent(messages)
}

fn finalizer_task_focus_requires_retry(
    task: &[Message],
    files: &[CompletedFile],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_TASK_FOCUS_MAX_RETRIES {
        return false;
    }
    if assistant_text.trim().is_empty() {
        return false;
    }
    let anchors = explicit_task_anchors(task);
    if anchors.is_empty() {
        return false;
    }
    let user = latest_user_content(task).unwrap_or_default();
    // The action itself ties a reply to the requested file. A concise answer need not
    // repeat the path. Reading a file alone is insufficient evidence of an edit.
    let completed = files.iter().filter_map(|file| match file {
        CompletedFile::Read(path) => {
            let named = anchors.as_slice() == ["read_file"]
                && file_mentions(assistant_text, path).next().is_some();
            let read_only = anchors.contains(&path.to_ascii_lowercase())
                && !detect_execution_required_intent(task);
            (named || read_only).then_some(path.as_str())
        }
        CompletedFile::Patch(path) => Some(path.as_str()),
    });
    if all_named_files_completed(&user, completed) {
        return false;
    }
    let lower = assistant_text.to_ascii_lowercase();
    if lower.contains("blocked")
        || lower.contains("unproven")
        || lower.contains("cannot verify")
        || lower.contains("not authenticated")
    {
        return false;
    }
    anchors
        .iter()
        .take(8)
        .all(|anchor| !lower.contains(anchor.as_str()))
}

fn repo_research_retry_prompt() -> &'static str {
    "[SYSTEM] Repo research planning contract failed. Before final synthesis, produce a grounded research map.\n\
     Requirements now:\n\
     - include `REPO_RESEARCH_PLAN: complete` when covered, or `REPO_RESEARCH_PLAN: blocked` with exact blockers\n\
     - for complete research, include at least three lines shaped like `workstream=<name> status=<complete|blocked|unproven> file=<existing path> cmd=<probe>`\n\
     - include at least two distinct `file=`/`path=` evidence markers and two distinct `cmd=`/`command=` probes\n\
     - include `confidence=<high|medium|low>`\n\
     - mark uncertain claims as `status=unproven` instead of presenting them as findings."
}

fn repo_research_workstream_evidence_lines(assistant_text: &str) -> usize {
    assistant_text
        .lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("workstream=")
                && lower.contains("status=")
                && (lower.contains("file=") || lower.contains("path="))
                && (lower.contains("cmd=") || lower.contains("command="))
        })
        .count()
}

fn repo_research_command_count(assistant_text: &str) -> usize {
    assistant_text
        .lines()
        .filter(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("cmd=") || lower.contains("command=")
        })
        .count()
}

fn finalizer_repo_research_plan_requires_retry(
    messages: &[Message],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_REPO_RESEARCH_PLAN_MAX_RETRIES
        || !detect_exploratory_repo_research_intent(messages)
    {
        return false;
    }
    if assistant_text.trim().is_empty() {
        return false;
    }

    let lower = assistant_text.to_ascii_lowercase();
    let blocked_or_unproven = lower.contains("repo_research_plan: blocked")
        || lower.contains("repo_research_plan=blocked")
        || lower.contains("repo_research_plan: unproven")
        || lower.contains("repo_research_plan=unproven");
    if blocked_or_unproven {
        return !(lower.contains("blocker")
            && (lower.contains("cmd=")
                || lower.contains("command=")
                || lower.contains("file=")
                || lower.contains("path=")));
    }

    let complete = lower.contains("repo_research_plan: complete")
        || lower.contains("repo_research_plan=complete");
    let has_confidence = lower.contains("confidence=high")
        || lower.contains("confidence=medium")
        || lower.contains("confidence=low")
        || lower.contains("confidence:");
    if !complete || !has_confidence {
        return true;
    }

    if repo_research_command_count(assistant_text) < REPO_RESEARCH_MIN_COMMANDS {
        return true;
    }
    if repo_research_workstream_evidence_lines(assistant_text) < REPO_RESEARCH_MIN_WORKSTREAMS {
        return true;
    }
    if extract_explicit_evidence_paths(assistant_text).len() < REPO_RESEARCH_MIN_UNIQUE_FILES {
        return true;
    }
    assistant_references_missing_evidence_paths(assistant_text)
}
