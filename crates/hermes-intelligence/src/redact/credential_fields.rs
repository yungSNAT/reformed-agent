//! Structured credential-field redaction for JSON/repr objects, uppercase
//! environment assignments, password assignments, and lowercase YAML/TOML/INI
//! configuration lines.
//!
//! All scanners run in strict linear time without backtracking or panicking.

const ENV_KEYWORDS: &str = "API_KEY|APIKEY|TOKEN|SECRET|PASSWORD|PASSWD|CREDENTIAL|AUTH";
const DIRECT_SECRET_WORDS: &str =
    "token|secret|password|passwd|passphrase|apikey|bearer|credential|credentials|pin|jwt|pat";
const SECRET_WORD_SUFFIXES: &str = "apikey|privatekey|secretkey|signingkey|encryptionkey|\
    masterkey|accesskey|token|secret|password|passwd|passphrase";
const SECRET_KEY_QUALIFIERS: &str = "api|private|priv|secret|signing|sign|encryption|encrypt|\
    enc|master|access|auth|client|webhook|service|token|bearer|app|account|license|licence|\
    consumer|shared|symmetric|hmac|jwt|aes|rsa|ssh|tls|ssl|dkim|vapid";
const NON_SECRET_LITERALS: &str = "null|none|nil|~|true|false|yes|no|on|off|enabled|disabled|\
    required|optional|unset|not-needed|undefined|nan|<redacted>|<masked>|<hidden>|<empty>|\
    (empty)|[masked]|[hidden]|[omitted]";
const CODE_RECEIVER_PREFIXES: &str = "self.|this.|config.|cfg.|settings.|env.|os.|process.|\
    response.|request.|req.|ctx.|state.|args.|opts.|params.";
const TYPE_ANNOTATION_NAMES: &str =
    "str|string|String|&str|int|bool|float|number|any|unknown|never|object|bytes";
const MAX_KEY_BYTES: usize = 128;

fn has_word(list: &str, needle: &str) -> bool {
    list.split('|').any(|word| word == needle)
}

fn take_while_end(bytes: &[u8], start: usize, pred: fn(&u8) -> bool) -> usize {
    start + bytes[start..].iter().take_while(|&&b| pred(&b)).count()
}

fn is_word_byte(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || *b == b'_'
}

fn is_hspace(b: &u8) -> bool {
    b" \t".contains(b)
}

pub(super) fn mask_token(value: &str) -> String {
    let count = value.chars().count();
    if count < 18 {
        return "***".to_string();
    }
    let head: String = value.chars().take(6).collect();
    let tail: String = value.chars().skip(count - 4).collect();
    format!("{head}...{tail}")
}

fn mask_scalar(value: &str) -> String {
    // Retaining only part of an escape can invalidate an enclosing JSON string.
    if value.contains('\\')
        || is_numeric_literal(value)
        || value.as_bytes().iter().any(u8::is_ascii_whitespace)
    {
        "***".to_string()
    } else {
        mask_token(value)
    }
}

/// Cheap ASCII keyword gate for uppercase `KEY=value` environment assignments.
pub(super) fn may_have_assignment_key(text: &str) -> bool {
    let has_kw = "KEY|TOKEN|SECRET|PASS|CREDENTIAL|AUTH"
        .split('|')
        .any(|w| text.contains(w));
    text.contains('=') && (!text.is_ascii() || has_kw)
}

/// Cheap ASCII keyword gate for `password`/`passwd`/`pwd` assignments.
pub(super) fn may_have_password_key(text: &str) -> bool {
    text.contains(['=', ':'])
        && (!text.is_ascii() || {
            let lower = text.to_ascii_lowercase();
            lower.contains("pass") || lower.contains("pwd")
        })
}

fn is_numeric_literal(raw: &str) -> bool {
    let bytes = raw.strip_prefix('-').unwrap_or(raw).as_bytes();
    bytes.first().is_some_and(u8::is_ascii_digit)
        && bytes.last().is_some_and(u8::is_ascii_digit)
        && raw.parse::<f64>().is_ok()
}

fn is_template_placeholder(v: &str) -> bool {
    let braced =
        (v.starts_with("${") && v.ends_with('}')) || (v.starts_with("{{") && v.ends_with("}}"));
    let dollar = v
        .strip_prefix('$')
        .is_some_and(|rest| !rest.is_empty() && rest.as_bytes().iter().all(is_word_byte));
    braced || dollar
}

fn is_non_secret_value(raw: &str) -> bool {
    let v = raw.trim();
    v.bytes().all(|b| b == b'*')
        || (v.starts_with("[REDACTED") && v.ends_with(']'))
        || is_template_placeholder(v)
        || NON_SECRET_LITERALS
            .split('|')
            .any(|l| v.eq_ignore_ascii_case(l))
}

fn is_skip_value(raw: &str, normalize_redacted: bool) -> bool {
    !(normalize_redacted && raw == "[REDACTED]") && is_non_secret_value(raw)
}

fn is_camel_split(bytes: &[u8], idx: usize) -> bool {
    if !bytes[idx].is_ascii_uppercase() {
        return false;
    }
    let prev = bytes[idx - 1];
    let next_lower = bytes.get(idx + 1).is_some_and(u8::is_ascii_lowercase);
    prev.is_ascii_lowercase() || prev.is_ascii_digit() || (prev.is_ascii_uppercase() && next_lower)
}

fn split_key_words(key: &str) -> Vec<String> {
    let (bytes, mut words, mut cur) = (key.as_bytes(), Vec::new(), String::new());
    for (idx, &b) in bytes.iter().enumerate() {
        if !cur.is_empty() && (!b.is_ascii_alphanumeric() || is_camel_split(bytes, idx)) {
            words.push(std::mem::take(&mut cur));
        }
        if b.is_ascii_alphanumeric() {
            cur.push(b.to_ascii_lowercase() as char);
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn is_secret_pair(last: &str, prev: Option<&str>) -> bool {
    (last == "pwd" && prev != Some("old"))
        || (last == "code" && prev == Some("pin"))
        || (last == "key" && prev.is_some_and(|w| has_word(SECRET_KEY_QUALIFIERS, w)))
}

fn classify_terminal(last: &str, prev: Option<&str>) -> bool {
    has_word(DIRECT_SECRET_WORDS, last)
        || SECRET_WORD_SUFFIXES.split('|').any(|s| last.ends_with(s))
        || is_secret_pair(last, prev)
}

pub(super) fn is_credential_key(key: &str) -> bool {
    key != "PWD"
        && (matches_credential_words(key)
            || (key.bytes().any(|b| b.is_ascii_uppercase())
                && matches_credential_words(&key.to_ascii_lowercase())))
}

fn matches_credential_words(key: &str) -> bool {
    let words = split_key_words(key);
    let Some((last, init)) = words.split_last() else {
        return false;
    };
    if has_word("value|input", last) {
        if let Some((base, rest)) = init.split_last() {
            return classify_terminal(base, rest.last().map(String::as_str));
        }
    }
    let prev = init.last().map(String::as_str);
    (last == "material" && prev == Some("key")) || classify_terminal(last, prev)
}

fn is_uppercase_env_key(key: &str) -> bool {
    let upper = key
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    !key.is_empty() && key.len() <= 112 && upper && ENV_KEYWORDS.split('|').any(|k| key.contains(k))
}

fn scan_key_end(bytes: &[u8], start: usize) -> usize {
    let end = bytes.len().min(start + MAX_KEY_BYTES);
    take_while_end(&bytes[..end], start, |b| {
        b.is_ascii_alphanumeric() || b"_.-".contains(b)
    })
}

/// Finds the byte offset immediately after the matching closing quote at escape
/// depth `esc_len`, stopping at newlines.
fn find_closing_quote(bytes: &[u8], body_start: usize, delim: u8, esc_len: usize) -> Option<usize> {
    let (period, mut slashes) = (2 * (esc_len + 1), 0usize);
    for (offset, &b) in bytes[body_start..].iter().enumerate() {
        if b == b'\n' {
            return None;
        }
        if b == b'\\' {
            slashes += 1;
            continue;
        }
        if b == delim && slashes >= esc_len && (slashes - esc_len).is_multiple_of(period) {
            return Some(body_start + offset + 1);
        }
        slashes = 0;
    }
    None
}

fn is_dotted_code_ref(val: &str) -> bool {
    let prefixes = CODE_RECEIVER_PREFIXES;
    !is_numeric_literal(val) && prefixes.split('|').any(|p| val.starts_with(p))
}

fn is_code_expression(val: &str, sep: u8) -> bool {
    let syntax = val.bytes().any(|b| b"()[]".contains(&b)) || (sep == b'=' && val.contains('&'));
    let trimmed = val.trim_end_matches([',', ';']);
    let type_ann = sep == b':'
        && ((trimmed.contains('<') && trimmed.contains('>'))
            || has_word(TYPE_ANNOTATION_NAMES, trimmed));
    syntax || is_dotted_code_ref(val) || type_ann
}

fn skip_unicode_hspace(text: &str, start: usize) -> usize {
    let rest = &text[start..];
    let offset = rest
        .char_indices()
        .find(|&(_, ch)| !ch.is_whitespace() || matches!(ch, '\n' | '\r'))
        .map_or(rest.len(), |(idx, _)| idx);
    start + offset
}

fn parse_assign_sep(text: &str, pos: usize) -> Option<(u8, usize)> {
    let bytes = text.as_bytes();
    let sep_pos = skip_unicode_hspace(text, pos);
    let (&sep, next) = (bytes.get(sep_pos)?, bytes.get(sep_pos + 1));
    let bad_colon = sep == b':'
        && (next.is_some_and(|b| b":=".contains(b)) || text[sep_pos..].starts_with("://"));
    let bad_eq = sep == b'=' && next.is_some_and(|b| b"=>".contains(b));
    (b":=".contains(&sep) && !bad_colon && !bad_eq)
        .then(|| (sep, skip_unicode_hspace(text, sep_pos + 1)))
}

struct JsonKeyHeader {
    key_quote: u8,
    close_slashes: usize,
    val_start: usize,
}

fn parse_json_key_header(
    text: &str,
    quote_pos: usize,
    open_slashes: usize,
) -> Option<JsonKeyHeader> {
    let bytes = text.as_bytes();
    let (key_quote, key_start) = (bytes[quote_pos], quote_pos + 1);
    let key_end = scan_key_end(bytes, key_start);
    let close_q = take_while_end(bytes, key_end, |b| *b == b'\\');
    let close_slashes = close_q - key_end;
    if key_end == key_start
        || close_slashes > open_slashes
        || bytes.get(close_q) != Some(&key_quote)
        || !is_credential_key(&text[key_start..key_end])
    {
        return None;
    }
    let sep_pos = take_while_end(bytes, close_q + 1, u8::is_ascii_whitespace);
    (bytes.get(sep_pos) == Some(&b':')).then(|| JsonKeyHeader {
        key_quote,
        close_slashes,
        val_start: take_while_end(bytes, sep_pos + 1, u8::is_ascii_whitespace),
    })
}

fn try_redact_json_quoted(text: &str, hdr: &JsonKeyHeader) -> Option<(usize, String)> {
    let (bytes, quote_pos) = (text.as_bytes(), hdr.val_start + hdr.close_slashes);
    let &val_quote = bytes.get(quote_pos)?;
    if !b"\"'".contains(&val_quote) || !bytes[hdr.val_start..quote_pos].iter().all(|&b| b == b'\\')
    {
        return None;
    }
    let close_end = find_closing_quote(bytes, quote_pos + 1, val_quote, hdr.close_slashes)?;
    let inner = &text[quote_pos + 1..close_end - 1 - hdr.close_slashes];
    if is_skip_value(inner, hdr.key_quote == b'"' && val_quote == b'"') {
        return None;
    }
    let (esc, q) = (&text[hdr.val_start..quote_pos], val_quote as char);
    Some((close_end, format!("{esc}{q}{}{esc}{q}", mask_scalar(inner))))
}

fn try_redact_json_bare(text: &str, hdr: &JsonKeyHeader) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let end = take_while_end(bytes, hdr.val_start, |b| {
        b.is_ascii_alphanumeric() || b"_.+-/=".contains(b)
    });
    let raw = &text[hdr.val_start..end];
    let skip = raw.is_empty() || bytes.get(end) == Some(&b'(') || is_non_secret_value(raw);
    if skip || is_dotted_code_ref(raw) {
        return None;
    }
    let (esc, q) = ("\\".repeat(hdr.close_slashes), hdr.key_quote as char);
    Some((end, format!("{esc}{q}***{esc}{q}")))
}

fn match_json_field(text: &str, pos: usize, open_slashes: usize) -> Option<(usize, usize, String)> {
    let hdr = parse_json_key_header(text, pos, open_slashes)?;
    let (end, masked) =
        try_redact_json_quoted(text, &hdr).or_else(|| try_redact_json_bare(text, &hdr))?;
    Some((hdr.val_start, end, masked))
}

fn finish_scan(text: &str, mut out: String, copied: usize) -> String {
    if copied == 0 {
        return text.to_string();
    }
    out.push_str(&text[copied..]);
    out
}

fn may_have_json_field(text: &str) -> bool {
    text.contains(':') && text.contains(['"', '\''])
}

/// Masks quoted and bare numeric/scalar credential fields in JSON, escaped
/// JSON, and single-quoted object representations.
pub(super) fn redact_json_fields(text: &str) -> String {
    if !may_have_json_field(text) {
        return text.to_string();
    }
    let (mut out, mut copied, mut slashes) = (String::with_capacity(text.len()), 0, 0);
    for (i, byte) in text.bytes().enumerate() {
        if i < copied {
            continue;
        }
        if byte == b'\\' {
            slashes += 1;
            continue;
        }
        let open = std::mem::take(&mut slashes);
        let hit = b"\"'"
            .contains(&byte)
            .then(|| match_json_field(text, i, open))
            .flatten();
        if let Some((start, end, masked)) = hit {
            out.push_str(&text[copied..start]);
            out.push_str(&masked);
            copied = end;
        }
    }
    finish_scan(text, out, copied)
}

fn scan_env_value(bytes: &[u8], val_start: usize) -> Option<(usize, usize, usize)> {
    let &first = bytes.get(val_start)?;
    let start = if b"\"'".contains(&first) {
        if let Some(close_end) = find_closing_quote(bytes, val_start + 1, first, 0) {
            return Some((val_start + 1, close_end - 1, close_end));
        }
        val_start + 1
    } else {
        val_start
    };
    let mut escaped = false;
    let end = bytes[start..]
        .iter()
        .position(|&b| {
            let delimiter = b.is_ascii_whitespace() || (!escaped && b"\"'".contains(&b));
            escaped = !escaped && b == b'\\';
            delimiter
        })
        .map_or(bytes.len(), |offset| start + offset);
    (end > start).then_some((start, end, end))
}

#[derive(Debug, PartialEq, Eq)]
enum WordMatch {
    Replace(usize, usize, String),
    Skip(usize),
}

type WordMatcher = fn(&str, usize) -> Option<WordMatch>;

fn scan_word_replacements(text: &str, matcher: WordMatcher) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut copied, mut cursor) = (String::with_capacity(text.len()), 0usize, 0usize);
    for i in 0..bytes.len() {
        if i < cursor {
            continue;
        }
        let at_start = is_word_byte(&bytes[i]) && (i == 0 || !is_word_byte(&bytes[i - 1]));
        match at_start.then(|| matcher(text, i)).flatten() {
            Some(WordMatch::Replace(start, end, repl)) => {
                out.push_str(&text[copied..start]);
                out.push_str(&repl);
                copied = end;
                cursor = end;
            }
            Some(WordMatch::Skip(end)) => {
                cursor = end;
            }
            None => {}
        }
    }
    finish_scan(text, out, copied)
}

fn match_env_assign(text: &str, start: usize) -> Option<WordMatch> {
    let bytes = text.as_bytes();
    let key_end = take_while_end(bytes, start, |b| {
        b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_'
    });
    if bytes.get(key_end).is_some_and(is_word_byte) || !is_uppercase_env_key(&text[start..key_end])
    {
        return None;
    }
    let (b'=', val_start) = parse_assign_sep(text, key_end)? else {
        return None;
    };
    let (inner_s, inner_e, total_e) = scan_env_value(bytes, val_start)?;
    let inner = &text[inner_s..inner_e];
    let quoted = b"\"'".contains(&bytes[inner_s - 1]);
    if is_skip_value(inner, quoted) {
        return Some(WordMatch::Skip(total_e));
    }
    let masked = mask_scalar(inner);
    Some(WordMatch::Replace(
        inner_s,
        total_e,
        format!("{masked}{}", &text[inner_e..total_e]),
    ))
}

/// Masks uppercase `ENV_VAR=value` credential assignments.
pub(super) fn redact_env_assignments(text: &str) -> String {
    if !may_have_assignment_key(text) {
        return text.to_string();
    }
    scan_word_replacements(text, match_env_assign)
}

fn match_password_assign(text: &str, start: usize) -> Option<WordMatch> {
    let bytes = text.as_bytes();
    let key_end = take_while_end(bytes, start, u8::is_ascii_alphabetic);
    let lower = text[start..key_end].to_ascii_lowercase();
    if !has_word("password|passwd|pwd", &lower) || bytes.get(key_end).is_some_and(is_word_byte) {
        return None;
    }
    let (sep, val_start) = parse_assign_sep(text, key_end)?;
    let prefix = text[..start].trim_end_matches([' ', '\t']);
    let prefix = prefix
        .strip_suffix('-')
        .unwrap_or(prefix)
        .trim_end_matches([' ', '\t']);
    let (inner_s, inner_e, total_e) = if !b"\"'#".contains(bytes.get(val_start)?)
        && (prefix.is_empty() || prefix.ends_with(['\n', '\r']))
    {
        let line = text[val_start..].split(['\n', '\r']).next()?;
        let end = val_start + plain_scalar(line).len();
        (val_start, end, end)
    } else {
        scan_env_value(bytes, val_start)?
    };
    let inner = &text[inner_s..inner_e];
    if (sep == b'=' && inner_s == val_start && inner.contains('&')) || inner.chars().count() < 4 {
        return None;
    }
    if is_non_secret_value(inner) {
        return Some(WordMatch::Skip(total_e));
    }
    Some(WordMatch::Replace(
        start,
        total_e,
        "[REDACTED_PASSWORD]".to_string(),
    ))
}

/// Masks `password`/`passwd`/`pwd` assignments with `[REDACTED_PASSWORD]`.
pub(super) fn redact_password_assignments(text: &str) -> String {
    if !may_have_password_key(text) {
        return text.to_string();
    }
    scan_word_replacements(text, match_password_assign)
}

fn strip_config_prefix(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let pos = take_while_end(bytes, 0, is_hspace);
    let rest = &body[pos..];
    if rest.is_empty() || rest.starts_with('#') || rest.starts_with("//") {
        return None;
    }
    let after = ["- ", "-\t", "export ", "export\t"]
        .iter()
        .find_map(|p| rest.starts_with(p).then_some(pos + p.len()));
    let next = after.map_or(pos, |idx| take_while_end(bytes, idx, is_hspace));
    (next < bytes.len()).then_some(next)
}

fn parse_config_key(body: &str, start: usize) -> Option<(&str, usize, bool)> {
    let bytes = body.as_bytes();
    if b"\"'".contains(&bytes[start]) {
        let close = find_closing_quote(bytes, start + 1, bytes[start], 0)?;
        return Some((&body[start + 1..close - 1], close, true));
    }
    (bytes[start].is_ascii_alphabetic() || bytes[start] == b'_').then(|| {
        let end = scan_key_end(bytes, start);
        (&body[start..end], end, false)
    })
}

fn parse_config_assign(body: &str) -> Option<(u8, usize)> {
    let (key, after_key, quoted) = parse_config_key(body, strip_config_prefix(body)?)?;
    let (sep, val_start) = parse_assign_sep(body, after_key)?;
    let block = body[val_start..].starts_with(['|', '>']);
    let skip = (quoted && sep != b'=' && !block) || (sep == b'=' && is_uppercase_env_key(key));
    (!skip && is_credential_key(key)).then_some((sep, val_start))
}

fn find_closing_single_quote(bytes: &[u8], body_start: usize) -> Option<usize> {
    let mut idx = body_start;
    while idx < bytes.len() {
        match bytes[idx] {
            b'\n' => return None,
            b'\'' if bytes.get(idx + 1) == Some(&b'\'') => idx += 2,
            b'\'' => return Some(idx + 1),
            _ => idx += 1,
        }
    }
    None
}

fn config_quoted_span(body: &str, val_start: usize, quote: u8) -> Option<(usize, usize)> {
    let close = if quote == b'\'' {
        find_closing_single_quote(body.as_bytes(), val_start + 1)?
    } else {
        find_closing_quote(body.as_bytes(), val_start + 1, quote, 0)?
    };
    let tail = body[close..].trim_start_matches([' ', '\t']);
    let ok = tail.is_empty() || tail.as_bytes().first().is_some_and(|b| b"#,;".contains(b));
    ok.then_some((val_start + 1, close - 1))
}

fn plain_scalar(rest: &str) -> &str {
    let bytes = rest.as_bytes();
    let cut = bytes
        .windows(2)
        .position(|w| is_hspace(&w[0]) && w[1] == b'#');
    rest[..cut.unwrap_or(rest.len())].trim_end_matches([' ', '\t'])
}

fn config_unquoted_span(body: &str, val_start: usize, sep: u8) -> Option<(usize, usize)> {
    let val = plain_scalar(&body[val_start..]);
    let ok =
        !val.is_empty() && (sep == b'=' || !val.as_bytes().iter().any(u8::is_ascii_whitespace));
    (ok && !is_code_expression(val, sep)).then_some((val_start, val_start + val.len()))
}

fn redact_config_line(line: &str, block: &mut Option<usize>) -> Option<String> {
    let body = line.trim_end_matches(['\r', '\n']);
    if let Some(indent) = *block {
        let content = body.trim_start_matches([' ', '\t']);
        if content.is_empty() {
            return None;
        }
        let depth = body.len() - content.len();
        if depth > indent {
            return Some(format!("{}***{}", &body[..depth], &line[body.len()..]));
        }
        *block = None;
    }
    let (sep, val_start) = parse_config_assign(body)?;
    let &first = body.as_bytes().get(val_start)?;
    if sep == b':' && matches!(first, b'|' | b'>') {
        *block = strip_config_prefix(body);
        return None;
    }
    let (s, e) = if b"#{[|>".contains(&first) {
        return None;
    } else if b"\"'".contains(&first) {
        config_quoted_span(body, val_start, first)?
    } else {
        config_unquoted_span(body, val_start, sep)?
    };
    let inner = &body[s..e];
    if is_non_secret_value(inner) {
        return None;
    }
    let (masked, end) = (mask_scalar(inner), &line[body.len()..]);
    Some(format!("{}{masked}{}{end}", &body[..s], &body[e..]))
}

/// Masks lowercase and mixed-case YAML, TOML, and INI credential assignments
/// (`api_key: ...`, `client_secret: ...`, `private_key: ...`, etc.).
pub(super) fn redact_config_assignments(text: &str) -> String {
    if !text.contains([':', '=']) {
        return text.to_string();
    }
    let mut block = None;
    text.split_inclusive('\n')
        .map(|line| redact_config_line(line, &mut block).unwrap_or_else(|| line.to_string()))
        .collect()
}

#[cfg(test)]
#[path = "credential_field_boundaries.rs"]
mod boundaries;
