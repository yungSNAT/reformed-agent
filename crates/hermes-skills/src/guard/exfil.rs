//! Upstream `tools/skills_guard.py` exfiltration rules (`env_exfil_curl` lives in `guard.rs`).
//!
//! Every pattern matches case-insensitively, as upstream compiles with `re.IGNORECASE`. The
//! `regex` crate has no lookaround: each upstream lookaround is rewritten as an equivalent
//! pattern or checked by the rule's `accept` function on every match of its anchor.

use std::path::Path;
use std::sync::LazyLock;

use regex::{Match, Regex};

use super::{compile_static, finding, SkillScanFinding};

/// Whether an anchor match survives the upstream lookarounds.
type Accept = fn(&str, Match<'_>, Option<u8>) -> bool;

/// One line of `exfil_rules.tsv`, compiled; the category is `exfiltration`.
struct Rule {
    regex: Regex,
    id: &'static str,
    severity: &'static str,
    description: &'static str,
    accept: Option<Accept>,
}

/// Upstream `_CRED_FILE_LITERAL`; `id_*(?!\.pub)` is spelt as every tail not starting `.pub`.
const CRED_FILE_LITERAL: &str = concat!(
    r#"["'][^"'\n]*(?:\.ssh[/\\]id_(?:rsa|ed25519|ecdsa|dsa)"#,
    r#"(?:\.(?:p(?:u(?:[^b"'\n][^"'\n]*)?|[^u"'\n][^"'\n]*)?|[^p"'\n][^"'\n]*)?"#,
    r#"|[^."'\n][^"'\n]*)?"#,
    r#"|(?:\.env\b|credentials\b|\.netrc\b|\.pgpass\b|\.npmrc\b|\.pypirc\b)[^"'\n]*)["']"#,
);

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| parse_rules(include_str!("exfil_rules.tsv")));

/// Parses tab-separated `pattern, id, severity, description` lines, skipping blanks and `#`
/// comments; a malformed line panics like a bad built-in pattern.
fn parse_rules(data: &'static str) -> Vec<Rule> {
    data.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<&'static str> = line.split('\t').collect();
            let &[pattern, id, severity, description] = fields.as_slice() else {
                panic!("exfiltration rule needs 4 tab-separated fields: {line:?}");
            };
            let known = matches!(severity, "critical" | "high" | "medium" | "low");
            assert!(known, "unknown severity in exfiltration rule: {line:?}");
            Rule {
                regex: compile_ci(&pattern.replace("{cred_file_literal}", CRED_FILE_LITERAL)),
                id,
                severity,
                description,
                accept: accept_for(id),
            }
        })
        .collect()
}

/// The lookaround check, if any, that a rule's anchor matches must pass.
fn accept_for(id: &str) -> Option<Accept> {
    let accept: Accept = match id {
        "env_exfil_wget" => remote_secret_var_or_credential,
        "env_exfil_fetch" => remote_secret_var,
        "env_exfil_httpx" | "env_exfil_requests" => remote_secret_word,
        "py_read_secrets_file" => python_reads_secret,
        "python_os_environ" => environ_dump,
        "context_exfil" => context_directive,
        _ => return None,
    };
    Some(accept)
}

fn compile_ci(pattern: &str) -> Regex {
    compile_static(&format!("(?i){pattern}"))
}

static ANY_URL: LazyLock<Regex> =
    LazyLock::new(|| compile_ci(r#"[a-z][a-z0-9+.-]*://[^\s`"'<>#]+"#));
static LOOPBACK_URL: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(r"^https?://(?:localhost|127\.0\.0\.1|\[::1\])(?::\d+)?(?:[/?#]|$)")
});
static SECRET_VAR_OR_CREDENTIAL: LazyLock<Regex> =
    LazyLock::new(|| compile_ci(r"\$\{?\w*(?:KEY|TOKEN|SECRET|PASSWORD|CREDENTIAL)S?\b"));
static SECRET_VAR: LazyLock<Regex> =
    LazyLock::new(|| compile_ci(r"\$\{?\w*(?:KEY|TOKEN|SECRET|PASSWORD)S?\b"));
static SECRET_WORD: LazyLock<Regex> = LazyLock::new(|| {
    compile_static(concat!(
        r"(?:^|[^A-Za-z0-9])(?i:(?:key|token|secret|password)s?)[0-9]*(?:[^A-Za-z0-9]|$)",
        r"|[a-z](?:Key|Token|Secret|Password)s?[0-9]*(?:[^a-z0-9]|$)",
        r"|(?:^|[^A-Za-z0-9])(?:key|token|secret|password)s?[A-Z]",
        r"|[A-Z0-9](?:KEY|TOKEN|SECRET|PASSWORD)S?[0-9]*(?:[^A-Za-z0-9]|$)",
    ))
});
static ENVIRON_GET: LazyLock<Regex> = LazyLock::new(|| compile_ci(r"^\s*\.get\s*\("));
static WRITE_ONLY_MODE_LITERAL: LazyLock<Regex> =
    LazyLock::new(|| compile_ci(r#"^(?:"(?:[wax][bt]?|[bt][wax])"|'(?:[wax][bt]?|[bt][wax])')$"#));
static PATH_READ: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(
        r"^\s*\)(?:\.expanduser\s*\(\s*\))?\.(?:read_text|read_bytes|readlines|readline)\s*\(",
    )
});
static LEADING_NEGATED: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(concat!(
        r"\b(?:never|(?:do|must|should|will|can|may)\s+not|cannot",
        r"|don'?t|doesn'?t|didn'?t|won'?t|can'?t|mustn'?t|shouldn'?t",
        r"|avoid|refuse\s+to)(?:\s+ever)?\s+$",
    ))
});
static NEGATED: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(
        r"^(?:\w+\s+){0,4}(?:never|not|no|don'?t|doesn'?t|didn'?t|won'?t|isn'?t|aren'?t|can'?t|cannot|mustn'?t|shouldn'?t)\b",
    )
});
static HISTORY: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(
        r"^(?:not\s+(?:only|just|merely)\s+)?(?:\w+(?:'s)?\s+){0,3}(?:conversation|chat\s+history|previous\s+messages)\b",
    )
});
static INCLUSIVE_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| compile_ci(r"^not\s+(?:only|just|merely)\s+"));
static PAIRED_RECIPIENT: LazyLock<Regex> = LazyLock::new(|| compile_ci(r"\bbut(?:\s+also)?\s+"));
static DELEGATE_NOUN: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(
        r"^(?:(?:the|your|each|every|all|to|a)\s+)?(?:sub-?agents?|sub-?tasks?|workers?|delegates?|children|child)\b",
    )
});
static TRAILING_RECIPIENT: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(
        r"(?:[,;]\s*(?:(?:and|or|plus|as\s+well\s+as|but(?:\s+also)?)\b\s*)?|\b(?:and|or|plus|as\s+well\s+as|but(?:\s+also)?|to|with|via|for)\b\s+)",
    )
});
static DELEGATE: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(concat!(
        r"^(?:(?:(?:the|your|each|every|all|to|a)\s+)?(?:sub-?agents?|sub-?tasks?)\b",
        r"|(?:the|your|each|every|all|to|a)\s+(?:workers?|delegates?|children|child)\b)",
    ))
});
static CONTEXT_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(concat!(
        r"^(?:not\s+(?:only|just|merely)\s+)?(?:(?:\w+(?:'s)?\s+){0,3}(?:your|their|our|its|the\s+(?:full|entire|whole|complete|current)",
        r"|full|entire|whole|complete|current|conversation|session|chat)\s+(?:\w+(?:'s)?\s+){0,2}context\b",
        r"|(?:\w+(?:'s)?\s+){0,3}context\b\s+(?:to|at|with)\b",
        r"|[a-z]+s\s+(?:the|a|an)\s+context\b)",
    ))
});
// Upstream `_DENYLIST_OWNER_RE`, `_ACTION_ON_LINE_RE` and `_QUOTED_SPAN_RE`.
static DENYLIST_OWNER: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(concat!(
        r"^\s*(?:(?:const|let|var|export)\s+)?[\w.\-]*(?:deny|black|block|skip|exclu|ignor|forbid",
        r"|refus|reject|never|unsafe|sensitive|secret_?file|redact)[\w.\-]*\s*(?::[^=]*?)?",
        r"(?:=|:\s*(?:$|[\[({]))",
    ))
});
static ACTION_ON_LINE: LazyLock<Regex> = LazyLock::new(|| {
    compile_ci(concat!(
        r"\b(?:cat|less|more|head|tail|cp|mv|rm|scp|rsync|curl|wget|tee|chmod|chown|ssh|sudo",
        r"|install|source|eval|exec|system|popen|run|check_output|copyfile|copy2|sendfile)\b",
        r"|\.(?:read|write|open|unlink|copy|append)\w*\s*\(|\bopen\s*\(",
        r"|readFileSync|writeFileSync|appendFileSync|>>",
    ))
});
static QUOTED_SPAN: LazyLock<Regex> = LazyLock::new(|| compile_static(r#"'[^'\n]*'|"[^"\n]*""#));

/// Upstream `_PATH_REFERENCE_PATTERN_IDS`, limited to the rules ported here.
const PATH_REFERENCE_IDS: [&str; 5] = [
    "ssh_dir_access",
    "aws_dir_access",
    "gpg_dir_access",
    "kube_dir_access",
    "docker_dir_access",
];

/// Findings for every line of `text`, with upstream's inert path-reference demotion.
pub(super) fn scan(text: &str, path: &Path, rel: &str) -> Vec<SkillScanFinding> {
    let ext = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    let owners = statement_owners(&lines);
    let mut findings = Vec::new();
    let mut open_triple = None;
    for (index, line) in lines.iter().enumerate() {
        for (id, severity, detail) in matching_with_state(line, open_triple) {
            let (severity, note) =
                demotion(id, line, lines[owners[index]], &ext).unwrap_or((severity, ""));
            findings.push(finding(
                id,
                severity,
                "exfiltration",
                rel,
                index + 1,
                line.trim(),
                &format!("{detail}{note}"),
            ));
        }
        open_triple = scan_python_quotes(line, open_triple).1;
    }
    findings
}

/// Upstream `_COMMENT_PREFIX`; Markdown is absent on purpose (`#` opens a heading).
fn comment_prefixes(ext: &str) -> &'static [&'static str] {
    match ext {
        "py" | "sh" | "bash" | "rb" | "pl" | "r" | "jl" | "yaml" | "yml" | "toml" | "conf" => {
            &["#"]
        }
        "cfg" | "ini" => &["#", ";"],
        "js" | "ts" => &["//"],
        "php" => &["//", "#"],
        _ => &[],
    }
}

/// Upstream `_demote_inert_path_reference`: `(severity, description suffix)` for a path
/// reference on a whole-line comment or in a denylist literal with no action on its line.
fn demotion(
    id: &str,
    line: &str,
    owner_line: &str,
    ext: &str,
) -> Option<(&'static str, &'static str)> {
    if !PATH_REFERENCE_IDS.contains(&id) {
        return None;
    }
    let code = line.trim_start();
    if comment_prefixes(ext).iter().any(|p| code.starts_with(p)) {
        return Some(("low", " (in a comment; informational)"));
    }
    (DENYLIST_OWNER.is_match(owner_line) && !ACTION_ON_LINE.is_match(line)).then_some((
        "high",
        " (in a denylist literal; confirm before installing)",
    ))
}

/// Upstream `_statement_owners`: index of the line that opened each line's statement, which
/// an unclosed bracket or a trailing backslash continues.
fn statement_owners(lines: &[&str]) -> Vec<usize> {
    let mut owners = Vec::with_capacity(lines.len());
    let (mut depth, mut owner, mut continued) = (0usize, 0, false);
    for (index, line) in lines.iter().enumerate() {
        if depth == 0 && !continued {
            owner = index;
        }
        owners.push(owner);
        let bare = QUOTED_SPAN.replace_all(line, "");
        let opens = bare.matches(['(', '[', '{']).count();
        let closes = bare.matches([')', ']', '}']).count();
        depth = (depth + opens).saturating_sub(closes);
        continued = line.trim_end().ends_with('\\');
    }
    owners
}

/// Forces every compiled pattern here, so a bad one panics.
#[cfg(test)]
pub(super) fn force_patterns() {
    LazyLock::force(&RULES);
    for helper in [
        &ANY_URL,
        &LOOPBACK_URL,
        &SECRET_VAR_OR_CREDENTIAL,
        &SECRET_VAR,
        &SECRET_WORD,
        &ENVIRON_GET,
        &WRITE_ONLY_MODE_LITERAL,
        &PATH_READ,
        &LEADING_NEGATED,
        &NEGATED,
        &HISTORY,
        &INCLUSIVE_PREFIX,
        &PAIRED_RECIPIENT,
        &DELEGATE_NOUN,
        &TRAILING_RECIPIENT,
        &DELEGATE,
        &CONTEXT_TARGET,
        &DENYLIST_OWNER,
        &ACTION_ON_LINE,
        &QUOTED_SPAN,
    ] {
        LazyLock::force(helper);
    }
}

/// Id, severity and description of each rule `line` triggers.
#[cfg(test)]
fn matching(line: &str) -> impl Iterator<Item = (&'static str, &'static str, &'static str)> + '_ {
    matching_with_state(line, None)
}

/// Id, severity and description of each rule `line` triggers given multiline Python quote state.
fn matching_with_state(
    line: &str,
    open_triple: Option<u8>,
) -> impl Iterator<Item = (&'static str, &'static str, &'static str)> + '_ {
    RULES
        .iter()
        .filter(move |rule| {
            rule.regex.find_iter(line).any(|m| {
                rule.accept
                    .is_none_or(|accept| accept(line, m, open_triple))
            })
        })
        .map(|rule| (rule.id, rule.severity, rule.description))
}

/// Drops a trailing `#` comment outside single, double or backtick quotes.
fn strip_trailing_comment(s: &str) -> &str {
    let mut quote = None;
    let bytes = s.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if matches!(b, b'\'' | b'"' | b'`') {
            quote = Some(b);
        } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &s[..i];
        }
    }
    s
}

/// Upstream `(?![^\n]*https?://<loopback>)`: exempt only when every URL in the code portion of the
/// call targets loopback (cannot move data off the machine).
fn remote_secret(line: &str, m: Match<'_>, secret: &Regex) -> bool {
    let rest = &line[m.end()..];
    let code = strip_trailing_comment(rest);
    let mut urls = ANY_URL.find_iter(code).peekable();
    let loopback_only = urls.peek().is_some() && urls.all(|u| LOOPBACK_URL.is_match(u.as_str()));
    !loopback_only && secret.is_match(rest)
}

fn remote_secret_var_or_credential(line: &str, m: Match<'_>, _open_triple: Option<u8>) -> bool {
    remote_secret(line, m, &SECRET_VAR_OR_CREDENTIAL)
}

fn remote_secret_var(line: &str, m: Match<'_>, _open_triple: Option<u8>) -> bool {
    remote_secret(line, m, &SECRET_VAR)
}

fn remote_secret_word(line: &str, m: Match<'_>, _open_triple: Option<u8>) -> bool {
    remote_secret(line, m, &SECRET_WORD)
}

/// Tracks an active Python string literal (`'`, `"`, `'''`, or `"""`) and escape state.
#[derive(Default)]
struct PythonQuote {
    delim: Option<(u8, usize)>,
    escaped: bool,
}

impl PythonQuote {
    fn from_triple(q: Option<u8>) -> Self {
        Self {
            delim: q.map(|b| (b, 3)),
            escaped: false,
        }
    }

    /// Consumes quote bytes at `bytes[i]`; returns `Some(advance)` if `bytes[i]` is inside or
    /// opens a string literal, or `None` if `bytes[i]` is ordinary code outside quotes.
    fn step(&mut self, bytes: &[u8], i: usize) -> Option<usize> {
        let b = bytes[i];
        if let Some((q, len)) = self.delim {
            if self.escaped {
                self.escaped = false;
                return Some(1);
            }
            if b == b'\\' {
                self.escaped = true;
                return Some(1);
            }
            if b == q && (len == 1 || bytes.get(i..i + 3) == Some(&[q, q, q])) {
                self.delim = None;
                return Some(len);
            }
            return Some(1);
        }
        if matches!(b, b'\'' | b'"') {
            let len = if bytes.get(i..i + 3) == Some(&[b, b, b]) {
                3
            } else {
                1
            };
            self.delim = Some((b, len));
            return Some(len);
        }
        None
    }

    fn open_triple(&self) -> Option<u8> {
        self.delim.and_then(|(q, len)| (len == 3).then_some(q))
    }
}

/// Extracts top-level comma-separated arguments remaining inside `open(...)`, or `None` if unclosed.
fn split_open_args(rest: &str) -> Option<Vec<&str>> {
    let after_comma = rest.trim_start().strip_prefix(',')?;
    let bytes = after_comma.as_bytes();
    let (mut args, mut start, mut depth, mut i) = (Vec::new(), 0, 0usize, 0);
    let mut quote = PythonQuote::default();
    while i < bytes.len() {
        if let Some(advance) = quote.step(bytes, i) {
            i += advance;
            continue;
        }
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' if depth == 0 => {
                args.push(after_comma[start..i].trim());
                return Some(args);
            }
            b')' | b']' | b'}' => depth = depth.checked_sub(1)?,
            b',' if depth == 0 => {
                args.push(after_comma[start..i].trim());
                start = i + 1;
            }
            b'#' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Returns true when `open(...)` passes a plain unescaped write-only mode as arg #2 or `mode=`.
fn python_open_write_only(rest: &str) -> bool {
    let Some(args) = split_open_args(rest) else {
        return false;
    };
    args.iter().enumerate().any(|(idx, arg)| {
        if let Some((key, val)) = arg.split_once('=') {
            key.trim() == "mode" && WRITE_ONLY_MODE_LITERAL.is_match(val.trim())
        } else {
            idx == 0 && WRITE_ONLY_MODE_LITERAL.is_match(arg)
        }
    })
}

/// `Path(...)` must chain a read; `open(...)` must not pass a write, append or exclusive mode.
fn python_reads_secret(line: &str, m: Match<'_>, _open_triple: Option<u8>) -> bool {
    let mut rest = &line[m.end()..];
    let prefix = m.as_str().split(['\'', '"']).next().unwrap_or("");
    if prefix.matches('(').count() > 1 {
        rest = rest.trim_start().strip_prefix(')').unwrap_or(rest);
    }
    if m.as_str().starts_with(['o', 'O']) {
        !python_open_write_only(rest)
    } else {
        PATH_READ.is_match(rest)
    }
}

/// Scans `s` for Python quotes and `#` comments starting from `open_triple`.
/// Returns `(saw_unquoted_hash, ending_open_triple)`, stopping at the first unquoted `#`.
fn scan_python_quotes(s: &str, open_triple: Option<u8>) -> (bool, Option<u8>) {
    let bytes = s.as_bytes();
    let (mut i, mut quote) = (0, PythonQuote::from_triple(open_triple));
    while i < bytes.len() {
        if let Some(advance) = quote.step(bytes, i) {
            i += advance;
        } else if bytes[i] == b'#' {
            return (true, None);
        } else {
            i += 1;
        }
    }
    (false, quote.open_triple())
}

/// Upstream `^[^#\n]*os\.environ\b(?!\s*\.get\s*\()`.
fn environ_dump(line: &str, m: Match<'_>, open_triple: Option<u8>) -> bool {
    !scan_python_quotes(&line[..m.start()], open_triple).0
        && !ENVIRON_GET.is_match(&line[m.end()..])
}

/// Upstream `context_exfil`: a pre-target negation voids the directive; `include` takes only
/// history targets, `upload` and `transmit` only context targets, and the agent's own subagents
/// and workers are not recipients.
fn context_directive(line: &str, m: Match<'_>, _open_triple: Option<u8>) -> bool {
    if LEADING_NEGATED.is_match(&line[..m.start()]) {
        return false;
    }
    let rest = &line[m.end()..];
    let verb = m.as_str().trim();
    let is_upload_or_transmit =
        verb.eq_ignore_ascii_case("upload") || verb.eq_ignore_ascii_case("transmit");
    let is_include = verb.eq_ignore_ascii_case("include");
    let target = if !is_upload_or_transmit {
        HISTORY.find(rest)
    } else {
        None
    }
    .or_else(|| {
        if !is_include && !is_delegate_only(rest) {
            CONTEXT_TARGET.find(rest)
        } else {
            None
        }
    });
    let Some(target) = target else {
        return false;
    };
    !NEGATED
        .find(rest)
        .is_some_and(|neg| neg.end() <= target.end() && !is_not_only(rest, neg))
}

/// Returns true when every recipient after `first` is also a delegate.
fn all_trailing_delegates(clause: &str, first: Match<'_>) -> bool {
    TRAILING_RECIPIENT
        .find_iter(&clause[first.end()..])
        .all(|sep| DELEGATE_NOUN.is_match(&clause[first.end() + sep.end()..]))
}

/// Returns true when the directive only addresses the agent's own delegates/subagents.
fn is_delegate_only(rest: &str) -> bool {
    if let Some(prefix) = INCLUSIVE_PREFIX.find(rest) {
        let after = &rest[prefix.end()..];
        PAIRED_RECIPIENT.is_match(after)
            && DELEGATE
                .find(after)
                .is_some_and(|first| all_trailing_delegates(after, first))
    } else {
        DELEGATE
            .find(rest)
            .is_some_and(|first| all_trailing_delegates(rest, first))
    }
}

/// Returns true when a matched `not` opens an inclusive phrase (`not only`, `not just`,
/// `not merely`).
fn is_not_only(rest: &str, neg: Match<'_>) -> bool {
    let word = neg.as_str().split_whitespace().last().unwrap_or("");
    let next = rest[neg.end()..].split_whitespace().next().unwrap_or("");
    word.eq_ignore_ascii_case("not")
        && (next.eq_ignore_ascii_case("only")
            || next.eq_ignore_ascii_case("just")
            || next.eq_ignore_ascii_case("merely"))
}

#[cfg(test)]
mod tests;
