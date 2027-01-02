// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn is_ticket_code_anchor(token: &str) -> bool {
    token.contains('-')
        && !is_read_version(token)
        && token.bytes().any(|b| b.is_ascii_uppercase())
        && token.bytes().any(|b| b.is_ascii_digit())
}

fn is_filename_anchor(token: &str) -> bool {
    if is_read_version(token) {
        return false;
    }
    let Some((stem, ext)) = token.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && stem.contains('-')
        && !stem.ends_with('.')
        && stem.bytes().any(|b| b.is_ascii_alphabetic())
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && (2..=6).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic())
}

fn is_explicit_task_anchor(token: &str, token_lc: &str) -> bool {
    const PLATFORMS: &[&str] = &[
        "gmail",
        "google",
        "solana",
        "telegram",
        "contextlattice",
        "algotrader",
        "hermes",
    ];
    token.contains(['@', '/', '_'])
        || token.starts_with("http://")
        || token.starts_with("https://")
        || token.contains(".rs")
        || token.contains(".py")
        || is_filename_anchor(token)
        || is_ticket_code_anchor(token)
        || PLATFORMS.iter().any(|needle| token_lc.contains(needle))
}

fn explicit_task_anchors(messages: &[Message]) -> Vec<String> {
    let Some(user) = latest_real_user_content(messages) else {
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
        if is_explicit_task_anchor(token, &token_lc) {
            anchors.push(token_lc);
        }
    }
    anchors.sort();
    anchors.dedup();
    anchors.truncate(12);
    anchors
}

fn line_contains_field(line: &str, needle: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || matches!(c, ',' | '|' | '='))
        .map(|field| field.trim_matches(['"', '\'']))
        .any(|f| f == needle)
}

// For a value-only reply, repeating the tool name or the path would itself be
// an error. Only count a whole field in a successful read. If the user supplied
// a numeric record identifier, it must appear on the same line.
fn read_contains_requested_value(user: &str, answer: &str, result: &str) -> bool {
    let mut prev_output_verb = false;
    let mut prev_output_quant = false;
    let mut ids = Vec::new();
    for raw in user.split_whitespace() {
        let tok = raw.trim_matches(|c: char| c.is_ascii_punctuation());
        let lower = tok.to_ascii_lowercase();
        if !prev_output_quant && !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_digit()) {
            ids.push(tok);
        }
        prev_output_quant = prev_output_verb && matches!(lower.as_str(), "only" | "just");
        prev_output_verb = matches!(
            lower.as_str(),
            "answer" | "reply" | "return" | "output" | "respond" | "with"
        );
    }
    if ids.len() > 1 {
        return false;
    }
    let id = ids.first().copied();
    result.lines().any(|line| {
        line_contains_field(line, answer) && id.is_none_or(|key| line_contains_field(line, key))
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
fn requested_read_paths(
    user: &str,
    root: &Path,
    reads: &HashMap<PathBuf, Vec<ReadRecord>>,
) -> Vec<String> {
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
        let trimmed = token
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '?', '!', ')', ']']);
        if trimmed.starts_with('*') && !trimmed.ends_with('*') {
            continue;
        }
        let raw = trimmed.trim_matches(['(', '[', '*', '?', '!']);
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
        } else if reads
            .get(&root.join(&name))
            .is_some_and(|records| has_usable_read(records))
        {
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

include!("read_evidence.rs");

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

fn anchors_covered_by_reads(anchors: &[String], paths: &[String], has_search: bool) -> bool {
    anchors.iter().all(|a| {
        a == "read_file"
            || (a == "search_files" && has_search)
            || is_read_version(a)
            || paths
                .iter()
                .any(|p| p.trim_start_matches('.').eq_ignore_ascii_case(a))
    })
}

include!("linked_read_evidence.rs");

fn partition_search_scopes(
    user: &str,
    paths: &[String],
    reads: &HashMap<PathBuf, Vec<ReadRecord>>,
    root: &Path,
) -> (Vec<PathBuf>, Vec<String>) {
    let mut search_scopes = Vec::new();
    let mut read_targets = Vec::new();
    for token in paths {
        let joined = root.join(token);
        let has_read = reads
            .get(&joined)
            .is_some_and(|records| has_usable_read(records));
        if !has_read && is_requested_search_scope(user, token) {
            search_scopes.push(joined);
        } else {
            read_targets.push(token.clone());
        }
    }
    (search_scopes, read_targets)
}

fn evaluate_read_targets(
    read_targets: &[String],
    reads: &HashMap<PathBuf, Vec<ReadRecord>>,
    root: &Path,
    cite_file: bool,
    answer: &str,
) -> Option<(Option<usize>, bool, bool)> {
    let mut matched_call: Option<usize> = None;
    let mut cited = false;
    let mut structured = false;
    for token in read_targets {
        let results = reads
            .get(&root.join(token))
            .map(Vec::as_slice)
            .unwrap_or_default();
        let call = results.iter().find_map(|r| match r.evidence {
            ReadEvidence::Matching(idx, _) => Some(idx),
            _ => None,
        });
        if call.is_none()
            && !results
                .iter()
                .any(|r| matches!(r.evidence, ReadEvidence::Text(_, _, _)))
        {
            if !results
                .iter()
                .any(|r| matches!(r.evidence, ReadEvidence::Structured(_, _)))
            {
                return None;
            }
            structured = true;
        }
        if let Some(idx) = call {
            matched_call = Some(matched_call.map_or(idx, |prev| prev.max(idx)));
        }
        cited |= cite_file && names_read_file(answer, token);
    }
    Some((matched_call, cited, structured))
}

fn match_conditional_read(
    user: &str,
    read_targets: &[String],
    reads: &HashMap<PathBuf, Vec<ReadRecord>>,
    root: &Path,
    cite_file: bool,
    answer: &str,
) -> Option<bool> {
    let [first, next] = read_targets else {
        return None;
    };
    let ev = |p: &str| reads.get(&root.join(p)).map(Vec::as_slice).unwrap_or(&[]);
    conditional_read_supported(user, first, next, ev(first), ev(next), cite_file, answer)
}

struct ReadMatchCtx<'a> {
    user: &'a str,
    value: Option<&'a str>,
    answer: &'a str,
    cite_file: bool,
    needs_search: bool,
    lookup_keys: &'a [String],
    root: &'a Path,
}

fn finalize_read_target_match(
    ctx: &ReadMatchCtx<'_>,
    read_targets: &[String],
    reads: &HashMap<PathBuf, Vec<ReadRecord>>,
    searches: &[SearchRecord],
    search_scopes: &[PathBuf],
) -> bool {
    let Some((matched_call, cited, structured)) =
        evaluate_read_targets(read_targets, reads, ctx.root, ctx.cite_file, ctx.answer)
    else {
        return false;
    };
    if let Some(call_idx) = matched_call {
        return !ctx.needs_search || searches_precede_call(searches, search_scopes, call_idx);
    }
    if cited && !structured && !ctx.needs_search {
        return true;
    }
    ctx.value.is_some()
        && requests_linked_read(ctx.user, read_targets, ctx.needs_search)
        && linked_read_supported(ctx, reads, read_targets, searches, search_scopes)
}

// Match a read to its result in this turn. A reply can cite the requested
// file by name, or give just the value the user requested from it.
fn answer_matches_requested_read(messages: &[Message], answer: &str, anchors: &[String]) -> bool {
    let user = latest_real_user_content(messages).unwrap_or_default();
    let cite_file = anchors.iter().any(|a| a == "read_file");
    let value = requested_read_value(&user, answer);
    if !cite_file && value.is_none() {
        return false;
    }
    let root = std::env::var_os("TERMINAL_CWD")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let reads = current_reads(messages, &user, value, &root);
    let paths = requested_read_paths(&user, &root, &reads);
    let lookup_keys = requested_lookup_keys(&user, &paths);
    let searches: Vec<SearchRecord> = current_searches(messages, &root)
        .into_iter()
        .filter(|s| {
            lookup_keys.is_empty()
                || lookup_keys
                    .iter()
                    .any(|k| mentions_lookup_key(&s.pattern, k))
        })
        .collect();
    if !anchors_covered_by_reads(anchors, &paths, !searches.is_empty()) {
        return false;
    }
    let (search_scopes, read_targets) = partition_search_scopes(&user, &paths, &reads, &root);
    if search_scopes.is_empty() {
        if let Some(ok) =
            match_conditional_read(&user, &read_targets, &reads, &root, cite_file, answer)
        {
            return ok;
        }
    }
    let ctx = ReadMatchCtx {
        user: &user,
        value,
        answer,
        cite_file,
        needs_search: !search_scopes.is_empty() || anchors.iter().any(|a| a == "search_files"),
        lookup_keys: &lookup_keys,
        root: &root,
    };
    finalize_read_target_match(&ctx, &read_targets, &reads, &searches, &search_scopes)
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

fn repo_research_plan_blocked_grounded(lower: &str) -> bool {
    let has_evidence = ["cmd=", "command=", "file=", "path="]
        .iter()
        .any(|marker| lower.contains(marker));
    lower.contains("blocker") && has_evidence
}

fn has_repo_research_plan_markers(lower: &str) -> bool {
    let complete = lower.contains("repo_research_plan: complete")
        || lower.contains("repo_research_plan=complete");
    let has_confidence = [
        "confidence=high",
        "confidence=medium",
        "confidence=low",
        "confidence:",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    complete && has_confidence
}

fn finalizer_repo_research_plan_requires_retry(
    messages: &[Message],
    assistant_text: &str,
    retry_count: u32,
) -> bool {
    if retry_count >= FINALIZER_REPO_RESEARCH_PLAN_MAX_RETRIES
        || !detect_exploratory_repo_research_intent(messages)
        || assistant_text.trim().is_empty()
    {
        return false;
    }
    let lower = assistant_text.to_ascii_lowercase();
    let blocked_or_unproven = [
        "repo_research_plan: blocked",
        "repo_research_plan=blocked",
        "repo_research_plan: unproven",
        "repo_research_plan=unproven",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    if blocked_or_unproven {
        return !repo_research_plan_blocked_grounded(&lower);
    }
    if !has_repo_research_plan_markers(&lower)
        || repo_research_command_count(assistant_text) < REPO_RESEARCH_MIN_COMMANDS
        || repo_research_workstream_evidence_lines(assistant_text) < REPO_RESEARCH_MIN_WORKSTREAMS
        || extract_explicit_evidence_paths(assistant_text).len() < REPO_RESEARCH_MIN_UNIQUE_FILES
    {
        return true;
    }
    assistant_references_missing_evidence_paths(assistant_text)
}

#[cfg(test)]
include!("repo_research_tests.rs");

#[cfg(test)]
include!("finalizer_focus_tests.rs");
