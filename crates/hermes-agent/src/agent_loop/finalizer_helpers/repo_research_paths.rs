// Windows file names ignore case, so a workspace can be spelt in 2 ways.
fn strip_workspace<'a>(path: &'a Path, base: &Path) -> Option<&'a Path> {
    let mut rest = path.components();
    for part in base.components() {
        let found = rest.next()?;
        let same_name = found.as_os_str().eq_ignore_ascii_case(part.as_os_str());
        if found != part && !(cfg!(windows) && same_name) {
            return None;
        }
    }
    Some(rest.as_path())
}

// Resolve only a workspace prefix. Never match a basename in another directory.
fn file_aliases(
    file: &str,
    workspace_dir: Option<&Path>,
    action: fn(String) -> CompletedFile,
) -> Vec<CompletedFile> {
    let mut files = vec![action(file.into())];
    let path = Path::new(file);
    let base = workspace_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            std::env::var_os("TERMINAL_CWD")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| std::env::current_dir().ok());
    let relative = if path.is_absolute() {
        base.as_deref().and_then(|base| strip_workspace(path, base))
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
        #[cfg(windows)]
        files.push(action(name.replace('/', "\\")));
        if !file.starts_with("./")
            && !(name == ".." || name.starts_with("../") || name.starts_with("..\\"))
        {
            files.push(action(format!("./{name}")));
        }
        // The request can name the absolute path when the tool used the relative one.
        let full = base.map(|base| base.join(name));
        if let Some(full) = full.as_deref().and_then(Path::to_str) {
            #[cfg(windows)]
            files.extend([full.replace('/', "\\"), full.replace('\\', "/")].map(action));
            #[cfg(not(windows))]
            files.push(action(full.to_owned()));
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

// Length of a position such as `:42`, `:42:7` or `:42-50` at the start of `after`.
fn position_len(after: &str) -> usize {
    let part = |text: &str, marks: &[char]| {
        let digits = text.strip_prefix(marks)?;
        let rest = digits.trim_start_matches(|c: char| c.is_ascii_digit());
        (rest.len() < digits.len()).then(|| text.len() - rest.len())
    };
    part(after, &[':']).map_or(0, |line| {
        line + part(&after[line..], &[':', '-']).unwrap_or(0)
    })
}

fn file_mentions<'a>(text: &'a str, path: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
    text.match_indices(path).filter_map(move |(at, file)| {
        // Keep leading dots and internal spaces. An underscore can be part of a file name.
        let before = text[..at].trim_end_matches(['`', '\'', '"', '(', '[', '*']);
        let end = at + file.len();
        let end = end + position_len(&text[end..]);
        let after = text[end..]
            .trim_start_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
        (before.chars().next_back().is_none_or(char::is_whitespace)
            && after.chars().next().is_none_or(char::is_whitespace))
        .then_some(at..end)
    })
}

fn scope_prefix_for_action(prefix: &str) -> Cow<'_, str> {
    let mut open_stack = Vec::new();
    let mut balanced = Vec::new();
    for (idx, ch) in prefix.char_indices() {
        if ch == '(' {
            open_stack.push(idx);
        } else if ch == ')' {
            if let Some(start) = open_stack.pop() {
                if open_stack.is_empty() {
                    balanced.push(start..idx + ch.len_utf8());
                }
            }
        }
    }
    if let Some(start) = open_stack.last() {
        return Cow::Borrowed(&prefix[*start + 1..]);
    }
    if balanced.is_empty() {
        return Cow::Borrowed(prefix);
    }
    let mut out = String::with_capacity(prefix.len());
    let mut cursor = 0;
    for span in balanced {
        out.push_str(&prefix[cursor..span.start]);
        out.push(' ');
        cursor = span.end;
    }
    out.push_str(&prefix[cursor..]);
    Cow::Owned(out)
}

fn requested_edit(prefix: &str) -> Option<RequestedAction> {
    let scoped = scope_prefix_for_action(prefix);
    let mut action = None;
    let mut saw_comma = false;
    for word in scoped.split_whitespace().rev() {
        let lower = word.to_ascii_lowercase();
        let trimmed = lower.trim_matches(['`', ',', ':', '(', ')', '"', '\'']);
        if action.is_some()
            && (trimmed == "where" || (saw_comma && matches!(trimmed, "e.g." | "i.e.")))
        {
            // Relative "where read fails" and comma-closed "e.g. read failure,"
            // describe the problem instead of setting the path's action.
            action = None;
            saw_comma = false;
            continue;
        }
        if action.is_some() && word.ends_with([',', ';', '.']) {
            break;
        }
        action = match trimmed {
            "read" | "reading" | "read_file" | "open" | "opening" | "inspect" | "inspecting"
            | "summarise" | "summarize" => Some(RequestedAction::Read),
            "edit" | "patch" | "update" | "fix" | "change" | "write" | "append" | "replace"
            | "create" | "delete" | "rename" | "move" => Some(RequestedAction::Edit),
            _ => action,
        };
        if word.ends_with(',') {
            saw_comma = true;
        }
        if action.is_some()
            && (word.starts_with('(')
                || matches!(
                    trimmed,
                    "and" | "then" | "but" | "after" | "before" | "using" | "while" | "whilst"
                ))
        {
            break;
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

fn is_non_path_token(lower: &str) -> bool {
    let version_digits = lower.strip_prefix('v').unwrap_or(lower);
    let is_version = version_digits.contains('.')
        && version_digits
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.');
    lower.contains("://")
        || is_version
        || matches!(
            lower,
            "e.g"
                | "i.e"
                | "u.s"
                | "and/or"
                | "yes/no"
                | "read/write"
                | "input/output"
                | "true/false"
                | "ci/cd"
                | "node.js"
                | "next.js"
                | "vue.js"
                | "react.js"
                | "example.com"
                | "docs.rs"
        )
}

fn has_unfinished_path(text: &str) -> bool {
    first_path(text).is_some()
}

// Byte offset of the first word that looks like a file path.
fn first_path(text: &str) -> Option<usize> {
    let mut location = false;
    let mut next = 0;
    for raw in text.split_inclusive(char::is_whitespace) {
        let at = next;
        next += raw.len();
        let raw = raw.trim_end();
        if raw.is_empty() {
            continue;
        }
        let word = raw
            .trim_start_matches(['`', '\'', '"', '(', '[', '*'])
            .trim_end_matches(['`', '\'', '"', ')', ']', ',', ';', ':', '.', '?', '!', '*']);
        let lower = word.to_ascii_lowercase();
        if is_non_path_token(&lower) {
            location = false;
            continue;
        }
        let base = lower.rsplit(['/', '\\']).next().unwrap_or(lower.as_str());
        let special_file = matches!(
            base,
            "readme" | "makefile" | "dockerfile" | "licence" | "license" | "justfile"
        );
        let dir_location = location && !special_file && Path::new(word).extension().is_none();
        if (!dir_location && word.contains(['/', '\\']))
            || word.starts_with('.')
            || (Path::new(word).extension().is_some() && word.parse::<f64>().is_err())
            || special_file
        {
            return Some(at);
        }
        location = matches!(lower.as_str(), "in" | "under" | "inside" | "within");
    }
    None
}

fn bare_word(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_ascii_lowercase()
}

// `after` follows a path. `next_path` is the offset in it of the next named path.
fn requests_edit_of_same_file(after: &str, next_path: Option<usize>) -> bool {
    let mut words = after[..next_path.unwrap_or(after.len())]
        .split_whitespace()
        .skip_while(|word| matches!(bare_word(word).as_str(), "" | "and" | "then"));
    let verb = words.next().map(bare_word).unwrap_or_default();
    if requested_edit(&verb) != Some(RequestedAction::Edit) {
        return false;
    }
    let rest: Vec<&str> = words.collect();
    match rest.first().copied().map(bare_word).as_deref() {
        Some("it" | "this" | "that") => true,
        // "Update me", "change nothing" and "write a summary" leave this file alone.
        Some("me" | "us" | "no" | "nothing") => false,
        _ if matches!(verb.as_str(), "write" | "create") => false,
        // The verb applies to the next path unless another action comes between them.
        _ => next_path.is_none() || requested_edit(&rest.join(" ")).is_some(),
    }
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
            if !patch {
                let after = &user[span.end..];
                let next_path = files
                    .clone()
                    .filter_map(|f| {
                        let (CompletedFile::Read(p) | CompletedFile::Patch(p)) = f;
                        file_mentions(after, p).next()
                    })
                    .map(|next| next.start)
                    .chain(first_path(after))
                    .min();
                if requests_edit_of_same_file(after, next_path) {
                    if !files
                        .clone()
                        .any(|f| matches!(f, CompletedFile::Patch(p) if p == path))
                    {
                        return false;
                    }
                    edited = true;
                }
            }
            let blank = " ".repeat(span.len());
            remaining.replace_range(span, &blank);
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

fn record_completed_files(
    state: &mut RunLoopState,
    tool_calls: &[ToolCall],
    message: &Message,
    is_error: bool,
    workspace_dir: Option<&Path>,
) {
    if state.finalizers_apply && !is_error {
        if let Some(files) = completed_files_with_status(tool_calls, message, true, workspace_dir) {
            state.completed_files.extend(files);
        }
    }
}
