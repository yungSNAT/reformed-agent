// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn clause_before(user: &str, at: usize) -> &str {
    let prefix = &user[..at];
    let bytes = prefix.as_bytes();
    let mut start = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        let sentence_dot = b == b'.' && bytes.get(idx + 1).is_some_and(u8::is_ascii_whitespace);
        if sentence_dot || matches!(b, b'!' | b'?' | b';' | b'\n') {
            start = idx + 1;
        }
    }
    &prefix[start..]
}

fn clause_is_search_scope(clause: &str) -> bool {
    let mut last_is_search = false;
    let mut skip_pattern_value = false;
    for word in clause.split_whitespace() {
        let w = word
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .to_ascii_lowercase();
        if skip_pattern_value {
            if !matches!(w.as_str(), "is" | "of") {
                skip_pattern_value = false;
            }
            continue;
        }
        if w == "pattern" {
            skip_pattern_value = true;
        } else if matches!(
            w.as_str(),
            "search_files" | "search" | "searching" | "grep" | "grepping"
        ) {
            last_is_search = true;
        } else if matches!(
            w.as_str(),
            "read_file"
                | "read"
                | "reading"
                | "open"
                | "opening"
                | "inspect"
                | "inspecting"
                | "consult"
                | "consulting"
        ) {
            last_is_search = false;
        }
    }
    last_is_search
}

fn is_path_token_boundary(text: &str, at: usize, len: usize) -> bool {
    let bytes = text.as_bytes();
    let before_ok = at == 0
        || !(is_ascii_word_byte(bytes[at - 1])
            || matches!(bytes[at - 1], b'/' | b'\\' | b'-' | b'.'));
    let end = at + len;
    let after_ok = end == bytes.len()
        || !(is_ascii_word_byte(bytes[end])
            || matches!(bytes[end], b'/' | b'\\' | b'-')
            || (bytes[end] == b'.' && bytes.get(end + 1).is_some_and(|b| is_ascii_word_byte(*b))));
    before_ok && after_ok
}

fn is_requested_search_scope(user: &str, token: &str) -> bool {
    let mut saw_any = false;
    for (at, _) in user.match_indices(token) {
        if !is_path_token_boundary(user, at, token.len()) {
            continue;
        }
        saw_any = true;
        if !clause_is_search_scope(clause_before(user, at)) {
            return false;
        }
    }
    saw_any
}

fn mentions_lookup_key(text: &str, key: &str) -> bool {
    let text_lc = text.to_ascii_lowercase();
    let key_lc = key.to_ascii_lowercase();
    let bytes = text_lc.as_bytes();
    text_lc.match_indices(&key_lc).any(|(at, _)| {
        let before_ok = at == 0
            || !is_ascii_word_byte(bytes[at - 1])
            || (at >= 2 && &bytes[at - 2..at] == b"\\b");
        let end = at + key_lc.len();
        let after_ok = end == bytes.len() || !is_ascii_word_byte(bytes[end]);
        before_ok && after_ok
    })
}

fn is_digit_key_cue(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "for" | "record" | "id" | "case" | "entry" | "key" | "row" | "item" | "ticket"
    )
}

fn is_lookup_code_key(token: &str) -> bool {
    token.bytes().any(|b| b.is_ascii_uppercase()) && token.bytes().any(|b| b.is_ascii_digit())
}

fn trim_lookup_token(raw: &str) -> &str {
    raw.trim_matches(|c: char| {
        matches!(
            c,
            '`' | '"' | '\'' | ',' | ';' | ':' | '.' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    })
}

fn requested_lookup_keys(user: &str, paths: &[String]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut after_pattern = false;
    let mut prev_cue = false;
    for raw in user.split_whitespace() {
        let token = trim_lookup_token(raw);
        if token.eq_ignore_ascii_case("pattern") {
            after_pattern = true;
            prev_cue = false;
            continue;
        }
        if after_pattern && matches!(token.to_ascii_lowercase().as_str(), "is" | "of") {
            continue;
        }
        let take_pattern = std::mem::take(&mut after_pattern);
        let take_digit = std::mem::replace(&mut prev_cue, is_digit_key_cue(token));
        let is_path = paths
            .iter()
            .any(|p| p == token || p.trim_start_matches('.') == token);
        if token.is_empty() || is_path || is_read_version(token) || token.contains(['/', '\\']) {
            continue;
        }
        let is_digit_key = take_digit && token.bytes().all(|b| b.is_ascii_digit());
        if take_pattern || is_lookup_code_key(token) || is_digit_key {
            keys.push(token.to_string());
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

fn searches_precede_call(
    searches: &[SearchRecord],
    search_scopes: &[PathBuf],
    call_idx: usize,
) -> bool {
    if search_scopes.is_empty() {
        return searches.iter().any(|s| s.result_idx < call_idx);
    }
    search_scopes.iter().all(|scope| {
        searches
            .iter()
            .any(|s| s.path.as_ref() == Some(scope) && s.result_idx < call_idx)
    })
}

fn requests_linked_read(user: &str, read_targets: &[String], needs_search: bool) -> bool {
    if needs_search && read_targets.is_empty() {
        return true;
    }
    static INDIRECT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)\b(?:it\s+(?:points\s+to|names|lists|references)|points\s+to|named\s+in|listed\s+in|referenced\s+in)\b",
        )
        .expect("valid indirect read pattern")
    });
    INDIRECT.is_match(user)
}

fn mentions_delimited_path(text: &str, needle: &str) -> bool {
    text.match_indices(needle).any(|(at, _)| {
        let before = text[..at].trim_end_matches(['`', '\'', '"', '(', '[', '*']);
        let after = text[at + needle.len()..].trim_start_matches(['`', '\'', '"', '*', ')']);
        let before_ok = before
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace() || matches!(c, '=' | ',' | ':' | ';'));
        let after_ok =
            after.chars().next().is_none_or(|c| {
                c.is_whitespace() || matches!(c, ',' | ';' | '|' | '}' | ']' | ')')
            }) || after
                .trim_start_matches(['.', '?', '!', ':'])
                .chars()
                .next()
                .is_none_or(char::is_whitespace);
        before_ok && after_ok
    })
}

fn normalize_source_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.contains('\\') {
        std::borrow::Cow::Owned(text.replace("\\\\", "/").replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

fn source_mentions_path(
    norm_text: &str,
    source_dir: Option<&Path>,
    raw_path: &str,
    root: &Path,
) -> bool {
    let norm_raw = raw_path.replace('\\', "/");
    let stripped = norm_raw.strip_prefix("./").unwrap_or(&norm_raw);
    let joined = root.join(raw_path);
    let mut owned = vec![
        format!("./{stripped}"),
        joined.to_string_lossy().replace('\\', "/"),
    ];
    for base in [Some(root), source_dir].into_iter().flatten() {
        if let Ok(rel) = joined.strip_prefix(base) {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            if !rel_s.is_empty() {
                owned.push(format!("./{rel_s}"));
                owned.push(rel_s);
            }
        }
    }
    std::iter::once(norm_raw.as_str())
        .chain(std::iter::once(stripped))
        .chain(owned.iter().map(String::as_str))
        .filter(|c| !c.is_empty())
        .any(|c| mentions_delimited_path(norm_text, c))
}

fn json_scalar_matches_key(value: &Value, keys: &[String]) -> bool {
    match value {
        Value::String(s) => keys.iter().any(|k| mentions_lookup_key(s, k)),
        Value::Number(n) => {
            let s = n.to_string();
            keys.iter().any(|k| mentions_lookup_key(&s, k))
        }
        _ => false,
    }
}

fn json_scalar_mentions_path(
    value: &Value,
    source_dir: Option<&Path>,
    raw_path: &str,
    root: &Path,
) -> bool {
    value.as_str().is_some_and(|s| {
        let norm = normalize_source_text(s);
        source_mentions_path(&norm, source_dir, raw_path, root)
    })
}

fn json_value_mentions_path(
    value: &Value,
    source_dir: Option<&Path>,
    raw_path: &str,
    root: &Path,
) -> bool {
    match value {
        Value::String(s) => {
            let norm = normalize_source_text(s);
            source_mentions_path(&norm, source_dir, raw_path, root)
        }
        Value::Array(items) => items
            .iter()
            .any(|v| json_value_mentions_path(v, source_dir, raw_path, root)),
        Value::Object(map) => map
            .values()
            .any(|v| json_value_mentions_path(v, source_dir, raw_path, root)),
        _ => false,
    }
}

fn json_entry_mentions_path(
    value: &Value,
    keys: &[String],
    source_dir: Option<&Path>,
    raw_path: &str,
    root: &Path,
) -> bool {
    match value {
        Value::Object(map) => {
            if map
                .keys()
                .any(|k| keys.iter().any(|key| mentions_lookup_key(k, key)))
            {
                return map.iter().any(|(k, v)| {
                    keys.iter().any(|key| mentions_lookup_key(k, key))
                        && json_value_mentions_path(v, source_dir, raw_path, root)
                });
            }
            if map.values().any(|v| json_scalar_matches_key(v, keys))
                && map
                    .values()
                    .any(|v| json_scalar_mentions_path(v, source_dir, raw_path, root))
            {
                return true;
            }
            map.values()
                .any(|v| json_entry_mentions_path(v, keys, source_dir, raw_path, root))
        }
        Value::Array(items) => items
            .iter()
            .any(|item| json_entry_mentions_path(item, keys, source_dir, raw_path, root)),
        _ => false,
    }
}

fn source_mentions_path_for_keys(
    raw_text: &str,
    norm_text: &str,
    source_dir: Option<&Path>,
    raw_path: &str,
    root: &Path,
    lookup_keys: &[String],
    from_verified_search: bool,
) -> bool {
    if lookup_keys.is_empty() {
        return source_mentions_path(norm_text, source_dir, raw_path, root);
    }
    if let Some(value) = raw_text
        .trim_start()
        .starts_with(['{', '['])
        .then(|| serde_json::from_str::<Value>(raw_text).ok())
        .flatten()
    {
        return json_entry_mentions_path(&value, lookup_keys, source_dir, raw_path, root);
    }
    let line_bound = norm_text.lines().any(|line| {
        lookup_keys.iter().any(|k| mentions_lookup_key(line, k))
            && source_mentions_path(line, source_dir, raw_path, root)
    });
    if line_bound {
        return true;
    }
    from_verified_search
        && !norm_text
            .lines()
            .any(|line| lookup_keys.iter().any(|k| mentions_lookup_key(line, k)))
        && source_mentions_path(norm_text, source_dir, raw_path, root)
}

struct LinkedSource<'a> {
    result_idx: usize,
    dir: Option<PathBuf>,
    raw_text: &'a str,
    norm_text: std::borrow::Cow<'a, str>,
    from_verified_search: bool,
}

fn push_search_sources<'a>(
    sources: &mut Vec<LinkedSource<'a>>,
    searches: &'a [SearchRecord],
    search_scopes: &[PathBuf],
) {
    let make = |s: &'a SearchRecord| LinkedSource {
        result_idx: s.result_idx,
        dir: s.path.clone(),
        raw_text: &s.text,
        norm_text: normalize_source_text(&s.text),
        from_verified_search: true,
    };
    if search_scopes.is_empty() {
        sources.extend(searches.iter().map(make));
        return;
    }
    for scope in search_scopes {
        sources.extend(
            searches
                .iter()
                .filter(|s| s.path.as_ref() == Some(scope))
                .map(make),
        );
    }
}

fn linked_read_sources<'a>(
    reads: &'a HashMap<PathBuf, Vec<ReadRecord>>,
    read_targets: &[String],
    searches: &'a [SearchRecord],
    search_scopes: &[PathBuf],
    needs_search: bool,
    root: &Path,
) -> Vec<LinkedSource<'a>> {
    let mut sources = Vec::new();
    if needs_search {
        push_search_sources(&mut sources, searches, search_scopes);
    }
    for token in read_targets {
        let joined = root.join(token);
        let dir = joined.parent().map(Path::to_path_buf);
        for record in reads.get(&joined).into_iter().flatten() {
            if let ReadEvidence::Text(_, result_idx, text)
            | ReadEvidence::Structured(result_idx, text) = &record.evidence
            {
                sources.push(LinkedSource {
                    result_idx: *result_idx,
                    dir: dir.clone(),
                    raw_text: text,
                    norm_text: normalize_source_text(text),
                    from_verified_search: false,
                });
            }
        }
    }
    sources
}

fn line_has_other_key(line: &str, answer: &str, keys: &[String]) -> bool {
    let want_num = keys.iter().any(|k| k.bytes().all(|b| b.is_ascii_digit()));
    let want_code = keys.iter().any(|k| is_lookup_code_key(k));
    line.split(|c: char| c.is_whitespace() || matches!(c, ',' | '|' | '=' | ':'))
        .map(|f| f.trim_matches(['"', '\'']))
        .any(|f| {
            !f.is_empty()
                && f != answer
                && ((want_code && is_lookup_code_key(f))
                    || (want_num && f.bytes().all(|b| b.is_ascii_digit())))
                && !keys.iter().any(|k| k.eq_ignore_ascii_case(f))
        })
}

fn linked_report_matches_answer(text: &str, answer: &str, keys: &[String]) -> bool {
    let has_direct_row = text.lines().any(|line| {
        line_contains_field(line, answer) && keys.iter().any(|k| mentions_lookup_key(line, k))
    });
    has_direct_row
        || text.lines().any(|line| {
            line_contains_field(line, answer) && !line_has_other_key(line, answer, keys)
        })
}

fn linked_read_call_idx(ctx: &ReadMatchCtx<'_>, record: &ReadRecord) -> Option<usize> {
    match &record.evidence {
        ReadEvidence::Matching(call_idx, text) => {
            if ctx.lookup_keys.is_empty() {
                Some(*call_idx)
            } else {
                ctx.value
                    .is_some_and(|ans| linked_report_matches_answer(text, ans, ctx.lookup_keys))
                    .then_some(*call_idx)
            }
        }
        ReadEvidence::Text(call_idx, _, text) if !ctx.lookup_keys.is_empty() => ctx
            .value
            .is_some_and(|ans| linked_report_matches_answer(text, ans, ctx.lookup_keys))
            .then_some(*call_idx),
        _ => None,
    }
}

fn linked_read_supported(
    ctx: &ReadMatchCtx<'_>,
    reads: &HashMap<PathBuf, Vec<ReadRecord>>,
    read_targets: &[String],
    searches: &[SearchRecord],
    search_scopes: &[PathBuf],
) -> bool {
    let sources = linked_read_sources(
        reads,
        read_targets,
        searches,
        search_scopes,
        ctx.needs_search,
        ctx.root,
    );
    reads.values().flatten().any(|record| {
        let Some(call_idx) = linked_read_call_idx(ctx, record) else {
            return false;
        };
        (!ctx.needs_search || searches_precede_call(searches, search_scopes, call_idx))
            && sources.iter().any(|src| {
                src.result_idx < call_idx
                    && source_mentions_path_for_keys(
                        src.raw_text,
                        &src.norm_text,
                        src.dir.as_deref(),
                        &record.raw_path,
                        ctx.root,
                        ctx.lookup_keys,
                        src.from_verified_search,
                    )
            })
    })
}
