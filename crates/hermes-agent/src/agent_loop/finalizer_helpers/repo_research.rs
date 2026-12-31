// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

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

// For a value-only reply, repeating the tool name or the path would itself be
// an error. Only count a whole field in a successful read. If the user supplied
// a numeric record identifier, it must appear on the same line.
fn read_contains_requested_value(user: &str, answer: &str, result: &str) -> bool {
    let mut ids = user
        .split_whitespace()
        .map(|s| s.trim_matches(|c: char| c.is_ascii_punctuation()))
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    let id = ids.next();
    if ids.next().is_some() {
        return false;
    }
    result.lines().any(|line| {
        let mut fields = line
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '|' | '='))
            .map(|field| field.trim_matches(['"', '\'']));
        fields.clone().any(|f| f == answer) && id.is_none_or(|key| fields.any(|f| f == key))
    })
}

fn is_read_version(token: &str) -> bool {
    static VERSION: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^[vV]?[0-9]+(?:\.[0-9]+)+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$")
            .expect("valid version pattern")
    });
    VERSION.is_match(token)
}

// A list can name an extensionless file. A following instruction such as
// "and reply with just the colour" starts a new clause.
fn is_read_list_entry(user: &str, token: regex::Match<'_>, previous: Option<usize>) -> bool {
    static START: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:read_file(?:\s+(?:on|from))?|read|consult)(?:\s+both)?(?:\s+(?:the\s+)?files?)?\s+$",
        )
        .expect("valid read list start")
    });
    static END: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)^(?:\s*$|[.,;?!]|\s+(?:and|for|(?:with|using)\s+(?:the\s+)?read_file)\b)",
        )
        .expect("valid read name boundary")
    });
    let joined = previous.is_some_and(|end| {
        let gap = user[end..token.start()].trim();
        gap == ","
            || gap
                .trim_start_matches(',')
                .trim_start()
                .eq_ignore_ascii_case("and")
    });
    (token.as_str().ends_with(['.', '?', '!']) || END.is_match(&user[token.end()..]))
        && (joined || START.is_match(&user[..token.start()]))
}

// A task anchor can omit a bare file name, fold case or drop a leading dot.
// Check the paths themselves, preserving spaces inside quotes.
fn requested_read_paths(user: &str, root: &Path, reads: &HashMap<PathBuf, bool>) -> Vec<String> {
    static TOKENS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"`[^`\n]+`|"[^"\n]+"|'[^'\n]+'|[^\s,;]+"#)
            .expect("valid read path tokens")
    });
    static REFERENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:read|consult)\s+(?:it|them|both|this|that|these|those|each|all)[.?!]?$",
        )
        .expect("valid reference to a previous read")
    });
    let mut paths = Vec::new();
    let mut words = Vec::new();
    let mut previous = None;
    for token in TOKENS.find_iter(user) {
        let raw = token.as_str().trim_matches(['(', '[', '*', '?', '!']);
        let Some(name) = normalize_evidence_path_token(raw) else {
            continue;
        };
        if is_read_list_entry(user, token, previous)
            || name.contains(['/', '\\'])
            || (name.contains('.') && name.parse::<f64>().is_err() && !is_read_version(&name))
        {
            // Keep the list position so "read it and SELECTION" still requires SELECTION.
            let prior = previous.replace(token.end());
            if !prior.is_some_and(|end| REFERENCE.is_match(&user[end..token.end()])) {
                paths.push(name);
            }
        } else if reads.contains_key(&root.join(&name)) {
            words.push(name);
        }
    }
    if paths.is_empty() {
        words
    } else {
        paths
    }
}

fn names_read_file(text: &str, path: &str) -> bool {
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

fn completed_read<'a>(
    msg: &'a Message,
    user: &str,
    value: Option<&str>,
) -> Option<(&'a str, bool)> {
    if msg.role != MessageRole::Tool || msg.name.as_deref() != Some("read_file") {
        return None;
    }
    let id = msg.tool_call_id.as_deref().filter(|s| !s.is_empty())?;
    let reply: Value = serde_json::from_str(msg.content.as_deref()?).ok()?;
    let text = reply["result"]
        .as_str()
        .filter(|text| reply.get("error").is_none() && !budget::is_shortened(text))?;
    Some((
        id,
        value.is_some_and(|answer| read_contains_requested_value(user, answer, text)),
    ))
}

// Only pair tool results with earlier calls from this turn.
fn current_reads(
    messages: &[Message],
    user: &str,
    value: Option<&str>,
    root: &Path,
) -> HashMap<PathBuf, bool> {
    let mut completed = HashMap::new();
    let mut reads = HashMap::new();
    for msg in messages
        .iter()
        .rev()
        .take_while(|m| m.role != MessageRole::User)
    {
        if let Some((id, matches_value)) = completed_read(msg, user, value) {
            completed.insert(id, matches_value);
        }
        if msg.role != MessageRole::Assistant {
            continue;
        }
        for call in msg.tool_calls.iter().flatten() {
            if call.function.name != "read_file" {
                continue;
            }
            let Some(matches_value) = completed.remove(call.id.as_str()) else {
                continue;
            };
            let Ok(args) = serde_json::from_str::<Value>(&call.function.arguments) else {
                continue;
            };
            let Some(path) = args["path"].as_str().filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            *reads.entry(root.join(path)).or_default() |= matches_value;
        }
    }
    reads
}

fn requested_read_value<'a>(user: &str, answer: &'a str) -> Option<&'a str> {
    static CONCISE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:answer|reply|return|output|respond)\s+(?:with\s+)?(?:only|just)\b",
        )
        .expect("valid concise reply pattern")
    });
    let value = answer.trim();
    (value.chars().any(char::is_alphanumeric) && CONCISE.is_match(user)).then_some(value)
}

// Match a read to its result in this turn. A reply can cite the requested
// file by name, or give just the value the user requested from it.
fn answer_matches_requested_read(messages: &[Message], answer: &str, anchors: &[String]) -> bool {
    let user = latest_user_content(messages).unwrap_or_default();
    let cite_file = anchors == ["read_file"];
    let value = requested_read_value(&user, answer);
    if !cite_file && value.is_none() {
        return false;
    }
    let root = std::env::var_os("TERMINAL_CWD")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let reads = current_reads(messages, &user, value, &root);
    let mut read_paths = HashSet::new();
    let mut supported = false;
    for token in requested_read_paths(&user, &root, &reads) {
        let Some(&matches_value) = reads.get(&root.join(&token)) else {
            return false;
        };
        supported |= matches_value || (cite_file && names_read_file(answer, &token));
        read_paths.insert(token.trim_start_matches('.').to_ascii_lowercase());
    }
    supported
        && anchors
            .iter()
            .all(|a| a == "read_file" || is_read_version(a) || read_paths.contains(a))
}

fn finalizer_task_focus_requires_retry(
    messages: &[Message],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_TASK_FOCUS_MAX_RETRIES {
        return false;
    }
    if assistant_text.trim().is_empty() {
        return false;
    }
    let anchors = explicit_task_anchors(messages);
    if anchors.is_empty() {
        return false;
    }
    let lower = assistant_text.to_ascii_lowercase();
    if answer_matches_requested_read(messages, assistant_text, &anchors)
        || lower.contains("blocked")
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

#[cfg(test)]
mod requested_read_tests {
    use super::{finalizer_task_focus_requires_retry, Message, ToolCall};
    use hermes_core::FunctionCall;
    use serde_json::json;

    fn read(id: &str, path: &str, data: &str) -> [Message; 2] {
        let call = ToolCall {
            id: id.into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: json!({"path": path}).to_string(),
            },
            extra_content: None,
        };
        [
            Message::assistant_with_tool_calls(None, vec![call]),
            Message::tool_result_with_name(id, "read_file", json!({"result": data}).to_string()),
        ]
    }

    fn lookup(request: &str, path: &str, data: &str) -> Vec<Message> {
        let mut messages = vec![Message::user(request)];
        messages.extend(read("read1", path, data));
        messages
    }

    fn retry(messages: &[Message], reply: &str) -> bool {
        finalizer_task_focus_requires_retry(messages, reply, 0)
    }

    #[test]
    fn an_unrelated_read_cannot_supply_the_requested_value() {
        let prompt = "Use read_file on colour.txt. Return only the value.";
        let mut messages = lookup(prompt, "colour.txt", "west=BLUE");
        messages.extend(read("other", "value", "west=GREEN"));
        assert!(retry(&messages, "GREEN"));
        assert!(!retry(&messages, "BLUE"));
        let bare = lookup(
            "Use read_file on VERSION. Reply with just the version.",
            "VERSION",
            "1.2",
        );
        assert!(!retry(&bare, "1.2"));
        let prompt = "Use read_file to check VERSION. Reply with just the version.";
        assert!(!retry(&lookup(prompt, "VERSION", "1.2"), "1.2"));
    }

    #[test]
    fn a_version_in_the_question_is_not_a_second_file() {
        for version in ["v1.2", "1.2.3", "v1.2.3-rc.1", "v1.2.3-rc.1+build.5"] {
            let prompt =
                format!("Use read_file on ./stock.tsv for {version}. Return only the code.");
            let messages = lookup(&prompt, "stock.tsv", &format!("{version},AB-123"));
            assert!(!retry(&messages, "AB-123"), "{version}");
            assert!(retry(&messages, "AB"));
        }
        for file in ["./v1.2", "v1.2.3.tsv", "v1.2"] {
            let prompt = format!("Use read_file on stock.tsv and {file}. Return only the code.");
            let mut messages = lookup(&prompt, "stock.tsv", "AB-123");
            assert!(retry(&messages, "AB-123"), "{file}");
            messages.extend(read("second", file, "stock"));
            assert!(!retry(&messages, "AB-123"), "{file}");
        }
    }

    #[test]
    fn a_list_can_include_files_without_extensions() {
        for (list, first, second) in [
            ("colours.txt and SELECTION", "colours.txt", "SELECTION"),
            ("selection and colours.txt", "colours.txt", "selection"),
            ("colours.txt, 'my selection'", "colours.txt", "my selection"),
            ("colours and selection", "colours", "selection"),
        ] {
            let prompt = format!("Use read_file on {list}. Return only the selected colour.");
            let mut messages = lookup(&prompt, first, "west=BLUE");
            assert!(retry(&messages, "BLUE"), "{list}");
            messages.extend(read("second", second, "chosen=west"));
            assert!(!retry(&messages, "BLUE"), "{list}");
        }
        for instruction in ["return only", "reply with just", "respond with only"] {
            let prompt =
                format!("Use read_file on colours.txt and {instruction} the selected colour.");
            assert!(
                !retry(&lookup(&prompt, "colours.txt", "west=BLUE"), "BLUE"),
                "{instruction}"
            );
        }
        let prompt = "Read colours.txt and SELECTION with read_file. Return only the colour.";
        assert!(retry(&lookup(prompt, "colours.txt", "west=BLUE"), "BLUE"));
    }

    #[test]
    fn follow_up_reads_can_refer_to_files_already_named() {
        for instruction in [
            "Read it",
            "Consult it",
            "Read it again",
            "Read them",
            "Read both",
        ] {
            let prompt =
                format!("Use read_file on colours.txt. {instruction} and return only the colour.");
            let messages = lookup(&prompt, "colours.txt", "west=BLUE");
            assert!(!retry(&messages, "BLUE"), "{instruction}");
            assert!(retry(&messages, "RED"), "{instruction}");
        }
        let prompt = "Use read_file on colours.txt. Read it. Return only the colour.";
        assert!(!retry(&lookup(prompt, "colours.txt", "west=BLUE"), "BLUE"));
        for request in [
            "it and colours.txt",
            "colours.txt and it",
            "colours.txt. Read 'it'",
            "colours.txt. Read ./it",
            "colours.txt. Read the file it",
            "colours.txt. Read it and SELECTION",
            "colours.txt. Read SELECTION",
        ] {
            let prompt = format!("Use read_file on {request}. Return only the colour.");
            assert!(
                retry(&lookup(&prompt, "colours.txt", "west=BLUE"), "BLUE"),
                "{request}"
            );
        }
    }

    #[test]
    fn bare_filenames_still_require_a_completed_read() {
        for name in ["labels.ini", "`label list.ini`"] {
            let prompt = format!(
                "Use read_file on ./selection.txt and {name}. Return only the selected value."
            );
            let mut messages = lookup(&prompt, "./selection.txt", "west=BLUE");
            assert!(retry(&messages, "BLUE"));
            messages.extend(read("other", "Labels.ini", "chosen=west"));
            assert!(retry(&messages, "BLUE"));
            messages.extend(read("labels", name.trim_matches('`'), "chosen=west"));
            assert!(!retry(&messages, "BLUE"));
        }
        let mut messages = lookup("Use read_file on one.ini and two.txt.", "one.ini", "a");
        assert!(retry(&messages, "From one.ini."));
        messages.extend(read("two", "two.txt", "b"));
        assert!(!retry(&messages, "From one.ini."));
    }

    #[test]
    fn punctuation_is_part_of_a_complete_field() {
        let prompt = "Use read_file on ./stock.tsv. Return only the code for 71.";
        for value in ["AB-123", "42.75", "E_17"] {
            let data = format!("17,ABC-012\n71,{value}\n");
            let messages = lookup(prompt, "./stock.tsv", &data);
            assert!(!retry(&messages, value));
            assert!(retry(&messages, "ABC-012"));
            assert!(retry(&messages, &value[..2]));
            assert!(retry(&messages, &format!("{value}.")));
        }
        let cut = "71,AB-123\n\n[... truncated 95 characters ...]\n\n23";
        assert!(retry(&lookup(prompt, "./stock.tsv", cut), "AB-123"));
        assert!(retry(&lookup(prompt, "./stock.tsv", "71,---"), "---"));
    }

    #[test]
    fn a_short_answer_needs_every_requested_file() {
        let request = "Consult ./selection.txt and ./labels.ini with read_file. Return only the selected value.";
        let mut messages = lookup(request, "./labels.ini", "east=\"FOREST\"\nwest=\"BLUE\"");
        assert!(retry(&messages, "BLUE"));
        messages.extend(read("unrelated", "./other/selection.txt", "chosen=west"));
        assert!(retry(&messages, "BLUE"));
        messages.extend(read("selection", "./selection.txt", "chosen=west"));
        assert!(!retry(&messages, "BLUE"));
        assert!(retry(&messages, "BL"));
        assert!(retry(&messages, "MOSS"));
        let mut repeated = messages.clone();
        repeated.extend(read("second", "./labels.ini", "west=BLUE"));
        assert!(!retry(&repeated, "BLUE"));
        messages[2].content = Some(json!({"result": "west=BLUEBELL"}).to_string());
        assert!(retry(&messages, "BLUE"));
    }

    #[test]
    fn a_short_answer_can_be_grounded_in_the_requested_read() {
        let prompt =
            "Use read_file on ./stock.tsv. Which shelf holds item 71? Reply with just the code.";
        let data = "item\tshelf\n170\tRED\n71\tAMBER\n";
        let file = std::env::var_os("TERMINAL_CWD")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().expect("test directory"))
            .join("stock.tsv");
        for path in [
            "./stock.tsv",
            "stock.tsv",
            &file.to_string_lossy().replace('\\', "/"),
        ] {
            let messages = lookup(prompt, path, data);
            for answer in ["AMBER", " AMBER\n"] {
                assert!(!retry(&messages, answer), "{path}: {answer:?}");
            }
            for answer in [
                "RED",
                "AM",
                "BER",
                "amber",
                "AMBER RED",
                "RAIN",
                "It is AMBER.",
            ] {
                assert!(retry(&messages, answer), "{path}: {answer:?}");
            }
        }
        let messages = lookup(
            "Read /reports/key.txt and return only the value.",
            "/reports/key.txt",
            "0123",
        );
        assert!(!retry(&messages, "0123"));
        assert!(retry(&messages, "123"));
    }

    #[test]
    fn a_tool_result_cannot_stand_in_for_an_earlier_call() {
        let prompt = "Use read_file on ./records.csv. Return only the code for 23.";
        let mut messages = lookup(prompt, "./records.csv", "23,BIRCH");
        assert!(!retry(&messages, "BIRCH"));
        messages.swap(1, 2);
        assert!(retry(&messages, "BIRCH"));
        messages.swap(1, 2);
        messages[2].role = super::MessageRole::Assistant;
        assert!(retry(&messages, "BIRCH"));
        messages[2].role = super::MessageRole::Tool;
        messages[1].role = super::MessageRole::System;
        assert!(retry(&messages, "BIRCH"));
        for (id, path) in [("", "./records.csv"), ("ok", " ")] {
            let mut invalid = vec![Message::user(prompt)];
            invalid.extend(read(id, path, "23,BIRCH"));
            assert!(retry(&invalid, "BIRCH"));
        }
    }

    #[test]
    fn a_short_answer_still_needs_a_matching_current_read_and_request() {
        let prompt = "Read ./data/list.txt using read_file. Return only the colour for 27.";
        let data = "27,BLUE\n127,BLACK";
        let mut messages = lookup(prompt, "./data/list.txt", data);
        assert!(!retry(&messages, "BLUE"));
        assert!(retry(&messages, "BLACK"));
        for path in [
            "./other/list.txt",
            "list.txt",
            "./data/list.txt.bak",
            "./Data/list.txt",
        ] {
            assert!(retry(&lookup(prompt, path, data), "BLUE"), "{path}");
        }
        for other in [
            "Read ./data/list.txt using read_file and explain the colour for 27.",
            "Read ./data/list.txt using read_file. Compare with my_flag. Return only the colour.",
            "Read ./data/list.txt using read_file. Reply with just the colour for 9.",
            "Read ./data/list.txt using read_file. Return only the common colour of 27 and 127.",
            "Read ./data/list.txt using read_file. Return only the colour for 027.",
        ] {
            assert!(
                retry(&lookup(other, "./data/list.txt", data), "BLUE"),
                "{other}"
            );
        }
        messages.push(Message::user(prompt));
        assert!(retry(&messages, "BLUE"));
        messages.pop();
        messages[2].tool_call_id = Some("other".into());
        assert!(retry(&messages, "BLUE"));
        messages[2].tool_call_id = Some("read1".into());
        messages[2].content = Some(json!({"error": "partial read", "result": data}).to_string());
        assert!(retry(&messages, "BLUE"));
    }
}
