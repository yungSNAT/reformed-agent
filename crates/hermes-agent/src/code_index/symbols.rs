//! Language detection and regex-based top-level symbol extraction for `code_index`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::SymbolInfo;

type PatternTable = Vec<(&'static str, Option<Regex>)>;

const EXT_LANGUAGES: &[(&str, &str)] = &[
    ("rs", "rust"),
    ("py", "python"),
    ("js", "javascript"),
    ("jsx", "javascript"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("go", "go"),
    ("java", "java"),
    ("kt", "kotlin"),
    ("swift", "swift"),
];

const SYMBOL_LABELS: &[(&str, &str)] = &[
    ("function", "fn"),
    ("class", "class"),
    ("struct", "struct"),
    ("enum", "enum"),
    ("trait", "trait"),
    ("interface", "iface"),
    ("method", "method"),
    ("const", "const"),
    ("type", "type"),
];

static RUST_PATTERNS: LazyLock<PatternTable> = LazyLock::new(|| {
    compile_patterns(&[
        (
            "function",
            r"^\s*(?:pub\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        (
            "struct",
            r"^\s*(?:pub\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        ("enum", r"^\s*(?:pub\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)"),
        ("trait", r"^\s*(?:pub\s+)?trait\s+([A-Za-z_][A-Za-z0-9_]*)"),
        ("const", r"^\s*(?:pub\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)"),
    ])
});

static PYTHON_PATTERNS: LazyLock<PatternTable> = LazyLock::new(|| {
    compile_patterns(&[
        ("function", r"^\s*def\s+([A-Za-z_][A-Za-z0-9_]*)\s*\("),
        ("class", r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)"),
    ])
});

static JS_TS_PATTERNS: LazyLock<PatternTable> = LazyLock::new(|| {
    compile_patterns(&[
        (
            "function",
            r"^\s*(?:export\s+)?function\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(",
        ),
        (
            "class",
            r"^\s*(?:export\s+)?class\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        (
            "const",
            r"^\s*(?:export\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)\s*=",
        ),
        (
            "interface",
            r"^\s*(?:export\s+)?interface\s+([A-Za-z_][A-Za-z0-9_]*)",
        ),
        (
            "type",
            r"^\s*(?:export\s+)?type\s+([A-Za-z_][A-Za-z0-9_]*)\s*=",
        ),
    ])
});

static GO_PATTERNS: LazyLock<PatternTable> = LazyLock::new(|| {
    compile_patterns(&[
        (
            "function",
            r"^\s*func\s+(?:\([^)]+\)\s*)?([A-Za-z_][A-Za-z0-9_]*)\s*\(",
        ),
        ("type", r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+"),
        ("const", r"^\s*const\s+([A-Za-z_][A-Za-z0-9_]*)"),
    ])
});

fn compile_patterns(specs: &[(&'static str, &'static str)]) -> PatternTable {
    specs
        .iter()
        .map(|(kind, pat)| (*kind, Regex::new(pat).ok()))
        .collect()
}

pub(super) fn is_indexable_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            EXT_LANGUAGES
                .iter()
                .any(|(known, _)| ext.eq_ignore_ascii_case(known))
        })
}

pub(super) fn language_for_ext(path: &Path) -> &'static str {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(|ext| {
            EXT_LANGUAGES
                .iter()
                .find(|(known, _)| ext.eq_ignore_ascii_case(known))
        })
        .map_or("text", |(_, lang)| *lang)
}

pub(super) fn symbol_emoji(kind: &str) -> &'static str {
    SYMBOL_LABELS
        .iter()
        .find(|(known, _)| *known == kind)
        .map_or("sym", |(_, label)| *label)
}

pub(super) fn extract_symbols(path: &Path, content: &str) -> Vec<SymbolInfo> {
    let patterns = match language_for_ext(path) {
        "rust" => RUST_PATTERNS.as_slice(),
        "python" => PYTHON_PATTERNS.as_slice(),
        "javascript" | "typescript" => JS_TS_PATTERNS.as_slice(),
        "go" => GO_PATTERNS.as_slice(),
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        extract_with_patterns(line, idx + 1, patterns, &mut out);
    }
    out
}

fn extract_with_patterns(
    line: &str,
    line_no: usize,
    patterns: &[(&'static str, Option<Regex>)],
    out: &mut Vec<SymbolInfo>,
) {
    for (kind, re) in patterns {
        capture_symbol(line, line_no, kind, re.as_ref(), out);
    }
}

fn capture_symbol(
    line: &str,
    line_no: usize,
    kind: &str,
    re: Option<&Regex>,
    out: &mut Vec<SymbolInfo>,
) {
    let Some(name) = re
        .and_then(|rx| rx.captures(line))
        .and_then(|caps| caps.get(1))
        .map(|m| m.as_str())
    else {
        return;
    };
    out.push(SymbolInfo {
        name: name.to_string(),
        kind: kind.to_string(),
        line: line_no,
    });
}

pub(super) const MAX_IDENTIFIER_LEN: usize = 256;

pub(super) fn looks_like_identifier(name: &str) -> bool {
    if name.len() > MAX_IDENTIFIER_LEN {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

pub(super) fn contains_identifier(line: &str, ident: &str) -> bool {
    let bytes = line.as_bytes();
    line.match_indices(ident).any(|(start, _)| {
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let end = start + ident.len();
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        before_ok && after_ok
    })
}
