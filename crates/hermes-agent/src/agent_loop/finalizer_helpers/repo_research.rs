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

fn completed_file(calls: &[ToolCall], result: &Message) -> Option<CompletedFile> {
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
    let body: Value = serde_json::from_str(result.content.as_deref()?).ok()?;
    if body.get("error").is_some() {
        return None;
    }
    let args: Value = serde_json::from_str(&call.function.arguments).ok()?;
    let path = args["path"]
        .as_str()
        .filter(|path| !path.trim().is_empty())?;
    match name {
        "read_file" if body["result"].is_string() => Some(CompletedFile::Read(path.to_owned())),
        "patch" if body["status"] == "ok" => Some(CompletedFile::Patch(path.to_owned())),
        _ => None,
    }
}

fn names_file(text: &str, path: &str) -> bool {
    text.match_indices(path).any(|(at, _)| {
        // Keep leading dots and internal spaces, even inside quotes or
        // asterisk emphasis. An underscore can begin or end a file name.
        let before = text[..at].trim_end_matches(['`', '\'', '"', '(', '[', '*']);
        let after = text[at + path.len()..]
            .trim_start_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
        before.chars().next_back().is_none_or(char::is_whitespace)
            && after.chars().next().is_none_or(char::is_whitespace)
    })
}

fn completed_requested_edit(messages: &[Message], files: &[CompletedFile]) -> bool {
    let Some(user) = latest_user_content(messages) else {
        return false;
    };
    files
        .iter()
        .any(|file| matches!(file, CompletedFile::Patch(path) if names_file(&user, path)))
        && !detect_research_evidence_intent(messages)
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
    if files.iter().any(|file| match file {
        CompletedFile::Read(path) => {
            names_file(&user, path)
                && ((anchors.as_slice() == ["read_file"] && names_file(assistant_text, path))
                    || (anchors.contains(&path.to_ascii_lowercase())
                        && !detect_execution_required_intent(task)))
        }
        CompletedFile::Patch(path) => names_file(&user, path),
    }) {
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
