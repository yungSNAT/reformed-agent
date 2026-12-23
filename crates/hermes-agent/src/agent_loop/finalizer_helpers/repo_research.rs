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

// Use only delivered guidance. A tool can print the same marker, and the
// loop can add a synthetic user message when it requests a rewrite.
fn finalizer_task<'a>(turn: &'a TurnSteers, history: &[Message]) -> Cow<'a, [Message]> {
    let opening = turn.turn_user.as_slice();
    let objective = extract_session_objective(history);
    if turn.guidance.is_empty() && objective.is_none() {
        return Cow::Borrowed(opening);
    }
    let mut task = Vec::new();
    if let Some(goal) = objective {
        task.push(Message::system(format!("{SESSION_OBJECTIVE_PREFIX}{goal}")));
    }
    if turn.guidance.is_empty() {
        task.extend_from_slice(opening);
    } else {
        let mut request = latest_user_content(opening)
            .unwrap_or_default()
            .into_owned();
        for line in turn.guidance.iter().flat_map(|text| text.lines()) {
            // A redirected edit can supersede the old path. Do not erase a
            // request for separate verification when the edit target changes.
            if has_unfinished_path(line)
                && !requests_verification(&request)
                && !detect_research_evidence_intent(opening)
                && line.split_whitespace().any(|word| {
                    word.trim_matches([',', ';', ':', '.', '!', '?', '(', ')'])
                        .eq_ignore_ascii_case("instead")
                })
            {
                request.clear();
            }
            request.push('\n');
            request.push_str(line);
        }
        task.push(Message::user(request));
    }
    Cow::Owned(task)
}

// Record completed work when it runs. A rewrite or compaction can remove or repeat messages.
enum CompletedFile {
    Read(String),
    /// Changed by `patch` or `write_file`.
    Patch(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestedAction {
    Read,
    Edit,
}

#[cfg(test)]
fn completed_files(calls: &[ToolCall], result: &Message) -> Option<Vec<CompletedFile>> {
    completed_files_with_status(calls, result, false, None)
}

fn completed_files_with_status(
    calls: &[ToolCall],
    result: &Message,
    trusted_ok: bool,
    workspace_dir: Option<&Path>,
) -> Option<Vec<CompletedFile>> {
    if result.role != MessageRole::Tool {
        return None;
    }
    let name = result.name.as_deref()?;
    if !matches!(name, "read_file" | "patch" | "write_file") {
        return None;
    }
    let id = result.tool_call_id.as_ref()?;
    let call = calls
        .iter()
        .find(|call| &call.id == id && call.function.name == name)?;
    let args: Value = serde_json::from_str(&call.function.arguments).ok()?;
    let path = args["path"].as_str().filter(|s| !s.trim().is_empty());
    if trusted_ok && name == "read_file" {
        return Some(file_aliases(path?, workspace_dir, CompletedFile::Read));
    }
    let mut text = result.content.as_deref()?;
    if name == "write_file" {
        // This tool replies with a sentence, not JSON.
        let file = path.filter(|_| text.starts_with("Successfully wrote "))?;
        return Some(file_aliases(file, workspace_dir, CompletedFile::Patch));
    }
    if name == "patch" {
        // Both patch formats can append a stale-read warning after the JSON.
        text = text.split("\n\nWarning: ").next()?;
    }
    let body: Value = serde_json::from_str(text).ok()?;
    if body.get("error").is_some() {
        return None;
    }
    if name == "patch" {
        return patched_files(&args, path, &body, workspace_dir);
    }
    let hashline = body["addressing"] == "hashline" && body["content"].is_string();
    if !(hashline || body["result"].is_string()) {
        return None;
    }
    Some(file_aliases(path?, workspace_dir, CompletedFile::Read))
}

fn patched_files(
    args: &Value,
    path: Option<&str>,
    body: &Value,
    workspace_dir: Option<&Path>,
) -> Option<Vec<CompletedFile>> {
    if body["status"] != "ok" {
        return None;
    }
    if body.get("files_modified").is_none() {
        let edited = body["replacements"].as_u64().is_some_and(|n| n > 0)
            || body["addressing"] == "hashline"
            || body["message"] == "Content appended";
        let file = path?;
        return edited.then(|| file_aliases(file, workspace_dir, CompletedFile::Patch));
    }
    args["patch"].as_str().filter(|s| !s.trim().is_empty())?;
    patched_paths(body, workspace_dir)
}

fn states_a_blocker(lower: &str) -> bool {
    ["blocked", "unproven", "cannot verify", "not authenticated"]
        .iter()
        .any(|marker| lower.contains(marker))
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
    let objective = extract_session_objective(task);
    let needs_action = detect_execution_required_intent(task);
    let completed = files.iter().filter(|file| match file {
        CompletedFile::Read(path) => {
            let named = anchors.as_slice() == ["read_file"]
                && file_mentions(assistant_text, path).next().is_some();
            let explicit_read = file_mentions(&user, path)
                .any(|span| requested_edit(&user[..span.start]) == Some(RequestedAction::Read));
            // An anchor keeps a position such as `:42`, and so does the mention.
            let direct = file_mentions(&user, path).any(|span| {
                anchors.contains(&user[span].trim_start_matches('.').to_ascii_lowercase())
            }) && (!needs_action || explicit_read);
            (named || direct) && !(needs_action && objective.is_some())
        }
        CompletedFile::Patch(_) => true,
    });
    if !requests_verification(&user)
        && objective
            .as_deref()
            .is_none_or(|goal| objective_files_complete(goal, files))
        && all_named_files_completed(&user, completed, false)
    {
        return false;
    }
    let lower = assistant_text.to_ascii_lowercase();
    if states_a_blocker(&lower) {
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
