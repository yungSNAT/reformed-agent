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
                    word.trim_matches([',', '.', '!'])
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
    Patch(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
    if !matches!(name, "read_file" | "patch") {
        return None;
    }
    let id = result.tool_call_id.as_ref()?;
    let call = calls
        .iter()
        .find(|call| &call.id == id && call.function.name == name)?;
    if trusted_ok && name == "read_file" {
        let args: Value = serde_json::from_str(&call.function.arguments).ok()?;
        let path = args["path"].as_str().filter(|s| !s.trim().is_empty())?;
        return Some(file_aliases(path, workspace_dir, CompletedFile::Read));
    }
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
    let hashline = body["addressing"] == "hashline";
    if name == "read_file"
        && (body["result"].is_string() || (hashline && body["content"].is_string()))
    {
        return Some(file_aliases(path?, workspace_dir, CompletedFile::Read));
    }
    if name != "patch" || body["status"] != "ok" {
        return None;
    }
    if body.get("files_modified").is_none() {
        let edited = body["replacements"].as_u64().is_some_and(|n| n > 0)
            || hashline
            || body["message"] == "Content appended";
        let file = path?;
        return edited.then(|| file_aliases(file, workspace_dir, CompletedFile::Patch));
    }
    args["patch"].as_str().filter(|s| !s.trim().is_empty())?;
    patched_paths(&body, workspace_dir)
}

// Resolve only a workspace prefix. Never match a basename in another directory.
fn file_aliases(
    file: &str,
    workspace_dir: Option<&Path>,
    action: fn(String) -> CompletedFile,
) -> Vec<CompletedFile> {
    let mut files = vec![action(file.into())];
    let path = Path::new(file);
    let relative = if path.is_absolute() {
        workspace_dir
            .map(Path::to_path_buf)
            .or_else(|| {
                std::env::var_os("TERMINAL_CWD")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| std::env::current_dir().ok())
            .and_then(|base| path.strip_prefix(base).ok())
    } else {
        Some(path.strip_prefix(".").unwrap_or(path))
    };
    if let Some(name) = relative.and_then(|s| s.to_str()).filter(|s| !s.is_empty()) {
        #[cfg(windows)]
        let normal = name.replace('\\', "/");
        #[cfg(windows)]
        let name = normal.as_str();
        if name != file {
            files.push(action(name.to_owned()));
        }
        if !file.starts_with("./") {
            files.push(action(format!("./{name}")));
        }
    }
    files
}

fn patched_paths(body: &Value, workspace_dir: Option<&Path>) -> Option<Vec<CompletedFile>> {
    // Never split a display name. A literal file name can contain " -> ".
    let keys: &[&str] = if body.get("files_written").is_some() {
        &["files_written"]
    } else {
        &["files_modified", "files_created", "files_deleted"]
    };
    let mut files = Vec::new();
    for &key in keys {
        for item in body[key].as_array()? {
            let file = item.as_str().filter(|file| !file.trim().is_empty())?;
            files.extend(file_aliases(file, workspace_dir, CompletedFile::Patch));
        }
    }
    Some(files)
}

fn file_mentions<'a>(text: &'a str, path: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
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

fn requested_edit(prefix: &str) -> Option<RequestedAction> {
    // Use the first action within the latest clause. In “fix the bug where
    // read fails”, the word “read” describes the failure.
    let mut action = None;
    for word in prefix.split_whitespace().rev() {
        let lower = word.to_ascii_lowercase();
        let trimmed = lower.trim_matches(['`', ',', ':', '(', ')', '"', '\'']);
        action = match trimmed {
            "read" | "reading" | "read_file" | "open" | "opening" | "inspect" | "inspecting"
            | "summarise" | "summarize" => Some(RequestedAction::Read),
            "edit" | "patch" | "update" | "fix" | "change" | "write" | "append" | "replace"
            | "create" | "delete" | "rename" | "move" => Some(RequestedAction::Edit),
            _ => action,
        };
        if action.is_some() {
            if matches!(trimmed, "e.g." | "i.e.") {
                // Words after "e.g."/"i.e." illustrate the clause rather than
                // setting the action for a following path.
                action = None;
                continue;
            }
            if word.ends_with([',', ';', '.'])
                || word.starts_with('(')
                || matches!(
                    trimmed,
                    "and" | "then" | "but" | "after" | "before" | "using" | "while" | "whilst"
                )
            {
                break;
            }
        }
    }
    action
}

fn requests_verification(user: &str) -> bool {
    user.split_whitespace().any(|word| {
        matches!(
            word.trim_matches(['`', ',', ':', ';', '.', '!', '?'])
                .to_ascii_lowercase()
                .as_str(),
            "run"
                | "test"
                | "tests"
                | "tested"
                | "verify"
                | "verified"
                | "check"
                | "checks"
                | "checked"
                | "validate"
                | "validated"
                | "lint"
                | "build"
                | "clippy"
        )
    })
}

fn has_unfinished_path(text: &str) -> bool {
    let mut location = false;
    for raw in text.split_whitespace() {
        let word = raw
            .trim_start_matches(['`', '\'', '"', '(', '[', '*'])
            .trim_end_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
        let lower = word.to_ascii_lowercase();
        let is_version = lower.strip_prefix('v').is_some_and(|rest| {
            rest.contains('.') && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
        });
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || is_version
            || matches!(
                lower.as_str(),
                "e.g"
                    | "i.e"
                    | "and/or"
                    | "yes/no"
                    | "read/write"
                    | "ci/cd"
                    | "node.js"
                    | "next.js"
                    | "vue.js"
                    | "react.js"
                    | "example.com"
                    | "docs.rs"
            )
        {
            continue;
        }
        if (!location && word.contains(['/', '\\']))
            || word.starts_with('.')
            || (Path::new(word).extension().is_some() && word.parse::<f64>().is_err())
            || matches!(
                word.to_ascii_lowercase().as_str(),
                "readme" | "makefile" | "dockerfile" | "licence" | "license" | "justfile"
            )
        {
            return true;
        }
        location = matches!(
            word.to_ascii_lowercase().as_str(),
            "in" | "under" | "inside" | "within"
        );
    }
    false
}

fn requests_edit_of_same_file(after: &str) -> bool {
    let mut words = after
        .split_whitespace()
        .map(|s| {
            s.trim_matches(['`', '\'', '"', ',', ';', ':', '.', '?', '!'])
                .to_ascii_lowercase()
        })
        .skip_while(|s| matches!(s.as_str(), "" | "and" | "then"));
    words
        .next()
        .is_some_and(|word| requested_edit(&word) == Some(RequestedAction::Edit))
        && matches!(words.next().as_deref(), Some("it" | "this" | "that"))
}

fn all_named_files_completed<'a>(
    user: &str,
    files: impl Iterator<Item = &'a CompletedFile> + Clone,
    require_edit: bool,
) -> bool {
    // Mask exact mentions at their original byte offsets. A word in a quoted path
    // cannot account for a second file with that name elsewhere in the request.
    let mut remaining = user.to_owned();
    let mut matched = false;
    let mut edited = false;
    for file in files.clone() {
        let (path, patch) = match file {
            CompletedFile::Read(path) => (path, false),
            CompletedFile::Patch(path) => (path, true),
        };
        for span in file_mentions(user, path) {
            let expected = if patch {
                RequestedAction::Edit
            } else {
                RequestedAction::Read
            };
            if requested_edit(&user[..span.start]).is_some_and(|action| action != expected) {
                continue;
            }
            if !patch && requests_edit_of_same_file(&user[span.end..]) {
                if !files
                    .clone()
                    .any(|f| matches!(f, CompletedFile::Patch(p) if p == path))
                {
                    return false;
                }
                edited = true;
            }
            remaining.replace_range(span, &" ".repeat(path.len()));
            matched = true;
            edited |= patch;
        }
    }
    matched && (!require_edit || edited) && !has_unfinished_path(&remaining)
}

fn objective_files_complete(goal: &str, files: &[CompletedFile]) -> bool {
    !requests_verification(goal)
        && (!has_unfinished_path(goal) || all_named_files_completed(goal, files.iter(), false))
}

fn completed_requested_edit(messages: &[Message], files: &[CompletedFile]) -> bool {
    let Some(user) = latest_user_content(messages) else {
        return false;
    };
    !requests_verification(&user)
        && !detect_research_evidence_intent(messages)
        && extract_session_objective(messages)
            .is_none_or(|goal| objective_files_complete(&goal, files))
        && all_named_files_completed(&user, files.iter(), true)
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
            let direct = anchors.contains(&path.trim_start_matches('.').to_ascii_lowercase())
                && (!needs_action || explicit_read);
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
