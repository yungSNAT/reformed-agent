// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Key and non-secret value classification helpers for structured credential redaction.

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

pub(super) fn has_word(list: &str, needle: &str) -> bool {
    list.split('|').any(|word| word == needle)
}

pub(super) fn is_word_byte(b: &u8) -> bool {
    b.is_ascii_alphanumeric() || *b == b'_'
}

pub(super) fn is_numeric_literal(raw: &str) -> bool {
    let bytes = raw.strip_prefix('-').unwrap_or(raw).as_bytes();
    bytes.first().is_some_and(u8::is_ascii_digit)
        && bytes.last().is_some_and(u8::is_ascii_digit)
        && raw.parse::<f64>().is_ok()
}

fn is_single_braced(v: &str) -> bool {
    if !v.starts_with("${") {
        return false;
    }
    let mut depth = 0usize;
    for (idx, b) in v.bytes().enumerate().skip(1) {
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth -= 1;
            if depth == 0 {
                return idx + 1 == v.len();
            }
        }
    }
    false
}

fn is_single_mustache(v: &str) -> bool {
    if !v.starts_with("{{") {
        return false;
    }
    let mut depth = 1usize;
    let mut skip = false;
    for (idx, pair) in v.as_bytes()[2..].windows(2).enumerate() {
        if std::mem::take(&mut skip) {
            continue;
        }
        if pair == b"{{" {
            depth += 1;
            skip = true;
        } else if pair == b"}}" {
            depth -= 1;
            skip = true;
            if depth == 0 {
                return idx + 4 == v.len();
            }
        }
    }
    false
}

fn is_single_redacted_tag(v: &str) -> bool {
    v.starts_with("[REDACTED") && v.as_bytes().iter().position(|&b| b == b']') == Some(v.len() - 1)
}

fn is_template_placeholder(v: &str) -> bool {
    let dollar = v
        .strip_prefix('$')
        .is_some_and(|rest| !rest.is_empty() && rest.as_bytes().iter().all(is_word_byte));
    is_single_braced(v) || is_single_mustache(v) || dollar
}

pub(super) fn is_non_secret_value(raw: &str) -> bool {
    let v = raw.trim();
    v.bytes().all(|b| b == b'*')
        || is_single_redacted_tag(v)
        || is_template_placeholder(v)
        || NON_SECRET_LITERALS
            .split('|')
            .any(|l| v.eq_ignore_ascii_case(l))
}

pub(super) fn is_skip_value(raw: &str, normalize_redacted: bool) -> bool {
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

pub(super) fn split_key_words(key: &str) -> Vec<String> {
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

pub(in crate::redact) fn is_credential_key(key: &str) -> bool {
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

pub(super) fn is_uppercase_env_key(key: &str) -> bool {
    let upper = key
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    !key.is_empty() && key.len() <= 112 && upper && ENV_KEYWORDS.split('|').any(|k| key.contains(k))
}

pub(super) fn is_dotted_code_ref(val: &str) -> bool {
    let prefixes = CODE_RECEIVER_PREFIXES;
    !is_numeric_literal(val) && prefixes.split('|').any(|p| val.starts_with(p))
}

pub(super) fn is_code_expression(val: &str, sep: u8) -> bool {
    let syntax = val.bytes().any(|b| b"()[]".contains(&b)) || (sep == b'=' && val.contains('&'));
    let trimmed = val.trim_end_matches([',', ';']);
    let type_ann = sep == b':'
        && ((trimmed.contains('<') && trimmed.contains('>'))
            || has_word(TYPE_ANNOTATION_NAMES, trimmed));
    syntax || is_dotted_code_ref(val) || type_ann
}
