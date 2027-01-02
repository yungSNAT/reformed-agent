// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Language detection, single-pass top-level symbol extraction, and identifier
//! boundary matching for `code_index`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::SymbolInfo;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SymbolKind {
    Function,
    Class,
    Struct,
    Enum,
    Trait,
    Interface,
    Const,
    Type,
}

impl SymbolKind {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Class => "class",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "interface",
            Self::Const => "const",
            Self::Type => "type",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CompactSymbol {
    name_start: usize,
    name_len: usize,
    kind: SymbolKind,
    line: usize,
}

/// Compact per-file symbol table storing all symbol names in one buffer.
#[derive(Debug, Clone, Default)]
pub(super) struct SymbolTable {
    names: String,
    entries: Vec<CompactSymbol>,
}

impl SymbolTable {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &'static str, usize)> {
        self.entries.iter().map(|entry| {
            let end = entry.name_start + entry.name_len;
            (
                &self.names[entry.name_start..end],
                entry.kind.as_str(),
                entry.line,
            )
        })
    }

    pub(super) fn to_symbol_infos(&self, limit: usize) -> Vec<SymbolInfo> {
        self.iter()
            .take(limit)
            .map(|(name, kind, line)| SymbolInfo {
                name: name.to_string(),
                kind: kind.to_string(),
                line,
            })
            .collect()
    }

    fn push(&mut self, name: &str, kind: SymbolKind, line: usize) {
        let name_start = self.names.len();
        self.names.push_str(name);
        self.entries.push(CompactSymbol {
            name_start,
            name_len: name.len(),
            kind,
            line,
        });
    }
}

fn source_language(path: &Path) -> Option<&'static str> {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(|ext| {
            EXT_LANGUAGES
                .iter()
                .find(|(known, _)| ext.eq_ignore_ascii_case(known))
        })
        .map(|(_, lang)| *lang)
}

pub(super) fn is_indexable_source_path(path: &Path) -> bool {
    source_language(path).is_some()
}

pub(super) fn language_for_ext(path: &Path) -> &'static str {
    source_language(path).unwrap_or("text")
}

pub(super) fn symbol_emoji(kind: &str) -> &'static str {
    SYMBOL_LABELS
        .iter()
        .find(|(known, _)| *known == kind)
        .map_or("sym", |(_, label)| *label)
}

pub(super) fn extract_symbol_table(language: &str, content: &str) -> SymbolTable {
    match language {
        "rust" => extract_with(content, match_rust_line),
        "python" => extract_with(content, match_python_line),
        "javascript" | "typescript" => extract_with(content, match_js_ts_line),
        "go" => extract_with(content, match_go_line),
        _ => SymbolTable::default(),
    }
}

#[cfg(test)]
pub(super) fn extract_symbols(path: &Path, content: &str) -> Vec<SymbolInfo> {
    let table = extract_symbol_table(language_for_ext(path), content);
    table.to_symbol_infos(table.len())
}

fn extract_with(
    content: &str,
    matcher: impl Fn(&str) -> Option<(SymbolKind, &str)>,
) -> SymbolTable {
    let mut table = SymbolTable::default();
    for (idx, line) in content.lines().enumerate() {
        if let Some((kind, name)) = matcher(line) {
            table.push(name, kind, idx + 1);
        }
    }
    table
}

#[inline]
fn strip_ws_plus(s: &str) -> Option<&str> {
    let trimmed = s.trim_start();
    (trimmed.len() < s.len()).then_some(trimmed)
}

#[inline]
fn strip_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    s.strip_prefix(kw).and_then(strip_ws_plus)
}

#[inline]
fn take_ascii_ident(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let len = bytes[1..]
        .iter()
        .position(|&b| !(b.is_ascii_alphanumeric() || b == b'_'))
        .map_or(bytes.len(), |i| i + 1);
    Some((&s[..len], &s[len..]))
}

fn match_rust_line(line: &str) -> Option<(SymbolKind, &str)> {
    let s = line.trim_start();
    let first = *s.as_bytes().first()?;
    if !matches!(first, b'p' | b'a' | b'f' | b's' | b'e' | b't' | b'c') {
        return None;
    }
    let rest = strip_keyword(s, "pub").unwrap_or(s);
    if let Some(after_async) = strip_keyword(rest, "async") {
        let after_fn = strip_keyword(after_async, "fn")?;
        return Some((SymbolKind::Function, take_ascii_ident(after_fn)?.0));
    }
    let (kind, after) = match *rest.as_bytes().first()? {
        b'f' => (SymbolKind::Function, strip_keyword(rest, "fn")?),
        b's' => (SymbolKind::Struct, strip_keyword(rest, "struct")?),
        b'e' => (SymbolKind::Enum, strip_keyword(rest, "enum")?),
        b't' => (SymbolKind::Trait, strip_keyword(rest, "trait")?),
        b'c' => (SymbolKind::Const, strip_keyword(rest, "const")?),
        _ => return None,
    };
    Some((kind, take_ascii_ident(after)?.0))
}

fn match_python_line(line: &str) -> Option<(SymbolKind, &str)> {
    let s = line.trim_start();
    match *s.as_bytes().first()? {
        b'd' => {
            let (name, after) = take_ascii_ident(strip_keyword(s, "def")?)?;
            after
                .trim_start()
                .starts_with('(')
                .then_some((SymbolKind::Function, name))
        }
        b'c' => {
            let (name, _) = take_ascii_ident(strip_keyword(s, "class")?)?;
            Some((SymbolKind::Class, name))
        }
        _ => None,
    }
}

fn match_js_ts_line(line: &str) -> Option<(SymbolKind, &str)> {
    let s = line.trim_start();
    let first = *s.as_bytes().first()?;
    if !matches!(first, b'e' | b'f' | b'c' | b'i' | b't') {
        return None;
    }
    let rest = strip_keyword(s, "export").unwrap_or(s);
    match *rest.as_bytes().first()? {
        b'f' => {
            let (name, after) = take_ascii_ident(strip_keyword(rest, "function")?)?;
            after
                .trim_start()
                .starts_with('(')
                .then_some((SymbolKind::Function, name))
        }
        b'c' => match_js_ts_class_or_const(rest),
        b'i' => Some((
            SymbolKind::Interface,
            take_ascii_ident(strip_keyword(rest, "interface")?)?.0,
        )),
        b't' => {
            let (name, after) = take_ascii_ident(strip_keyword(rest, "type")?)?;
            after
                .trim_start()
                .starts_with('=')
                .then_some((SymbolKind::Type, name))
        }
        _ => None,
    }
}

fn match_js_ts_class_or_const(rest: &str) -> Option<(SymbolKind, &str)> {
    if let Some(after_class) = strip_keyword(rest, "class") {
        return Some((SymbolKind::Class, take_ascii_ident(after_class)?.0));
    }
    let (name, after) = take_ascii_ident(strip_keyword(rest, "const")?)?;
    after
        .trim_start()
        .starts_with('=')
        .then_some((SymbolKind::Const, name))
}

fn match_go_line(line: &str) -> Option<(SymbolKind, &str)> {
    let s = line.trim_start();
    match *s.as_bytes().first()? {
        b'f' => match_go_func(strip_keyword(s, "func")?),
        b't' => {
            let (name, tail) = take_ascii_ident(strip_keyword(s, "type")?)?;
            strip_ws_plus(tail).map(|_| (SymbolKind::Type, name))
        }
        b'c' => Some((
            SymbolKind::Const,
            take_ascii_ident(strip_keyword(s, "const")?)?.0,
        )),
        _ => None,
    }
}

fn match_go_func(mut after: &str) -> Option<(SymbolKind, &str)> {
    if let Some(in_recv) = after.strip_prefix('(') {
        let close = in_recv.find(')')?;
        if close == 0 {
            return None;
        }
        after = in_recv[close + 1..].trim_start();
    }
    let (name, tail) = take_ascii_ident(after)?;
    tail.trim_start()
        .starts_with('(')
        .then_some((SymbolKind::Function, name))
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

fn is_ident_char(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric() || c == '_';
    }
    // Use the same Unicode word class as the original regex boundaries.
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w").expect("valid word class"));
    WORD.is_match(c.encode_utf8(&mut [0; 4]))
}

fn has_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    !text[..start].chars().next_back().is_some_and(is_ident_char)
        && !text[end..].chars().next().is_some_and(is_ident_char)
}

fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

fn enclosing_line(content: &str, pos: usize, end: usize) -> (&str, usize) {
    let bytes = content.as_bytes();
    let start = bytes[..pos]
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |idx| idx + 1);
    let raw_end = bytes[end..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |idx| end + idx);
    let line_end = if raw_end < bytes.len() && raw_end > start && bytes[raw_end - 1] == b'\r' {
        raw_end - 1
    } else {
        raw_end
    };
    (&content[start..line_end], raw_end.saturating_add(1))
}

pub(super) fn find_content_references(
    content: &str,
    sym: &str,
    remaining: usize,
    mut on_hit: impl FnMut(usize, &str),
) {
    let Some(mut pos) = content.find(sym) else {
        return;
    };
    let bytes = content.as_bytes();
    let mut counted_up_to = 0usize;
    let mut line_no = 1usize;
    let mut hits = 0usize;
    loop {
        let end = pos + sym.len();
        let next_search = if has_word_boundaries(content, pos, end) {
            line_no += count_newlines(&bytes[counted_up_to..pos]);
            let (line_slice, next_offset) = enclosing_line(content, pos, end);
            on_hit(line_no, line_slice);
            hits += 1;
            if hits >= remaining || next_offset >= bytes.len() {
                break;
            }
            counted_up_to = next_offset;
            line_no += 1;
            next_offset
        } else {
            pos + 1
        };
        let Some(rel) = content[next_search..].find(sym) else {
            break;
        };
        pos = next_search + rel;
    }
}
