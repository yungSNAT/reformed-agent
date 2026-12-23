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

fn names_file(text: &str, path: &str) -> bool {
    file_mentions(text, path).next().is_some()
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
    let mut location = false;
    for raw in text.split_whitespace() {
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
            return true;
        }
        location = matches!(lower.as_str(), "in" | "under" | "inside" | "within");
    }
    false
}

// Whether recorded work accounts for every file that the request and the session
// objective name. An edit counts as it stands, but a read counts only when the answer
// names that file. Without an edit of a requested file, only the wording checks apply.
fn recorded_work_covers(task: &[Message], files: &[CompletedFile], answer: &str) -> bool {
    let user = latest_user_content(task).unwrap_or_default();
    let goal = extract_session_objective(task).unwrap_or_default();
    let covers = |text: &str| {
        // Mask exact mentions at their original byte offsets. A word in a quoted path
        // cannot account for a second file with that name elsewhere in the text.
        let mut remaining = text.to_owned();
        for file in files {
            let path = match file {
                CompletedFile::Patch(path) => path,
                CompletedFile::Read(path) if names_file(answer, path) => path,
                CompletedFile::Read(_) => continue,
            };
            for span in file_mentions(text, path) {
                let blank = " ".repeat(span.len());
                remaining.replace_range(span, &blank);
            }
        }
        !requests_verification(text) && !has_unfinished_path(&remaining)
    };
    let edited = files
        .iter()
        .any(|file| matches!(file, CompletedFile::Patch(path) if names_file(&user, path)));
    edited && covers(&user) && covers(&goal)
}

// The empty answer leaves out reads, as naming a file does not show that it was edited.
fn completed_requested_edit(task: &[Message], files: &[CompletedFile]) -> bool {
    !detect_research_evidence_intent(task) && recorded_work_covers(task, files, "")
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
