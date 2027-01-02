// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Real file tool backends: patch (fuzzy match) and search (regex/glob).

use async_trait::async_trait;
use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeMap;

use crate::backends::memory_scope::read_regular_string_nofollow_bounded;
use crate::credential_guard::CredentialGuard;
use crate::tools::file::{
    check_search_root, file_edit_lock, is_blocked_device_path, is_protected_dir, PatchBackend,
    SearchBackend,
};
use hermes_core::ToolError;
use line_endings::{to_lf, with_line_endings_of, LfView};

mod line_endings;
mod nearest;
mod similarity;
pub(crate) mod v4a_apply;

// ---------------------------------------------------------------------------
// LocalPatchBackend
// ---------------------------------------------------------------------------

/// Real file patch backend using fuzzy string matching.
///
/// Implements the effective matching order from Python `fuzzy_match.py`.
/// Line trimming already handles indentation-only and boundary-only differences.
///
/// 1. Exact match
/// 2. Line-trimmed (strip leading/trailing whitespace per line)
/// 3. Whitespace normalized (collapse multiple spaces/tabs)
/// 4. Escape normalized (convert \\n literals to newlines)
/// 5. Unicode normalized (smart punctuation aliases)
/// 6. Block anchor (match first+last lines, similarity for middle)
/// 7. Context-aware (every non-blank line at least 0.80 similar)
pub struct LocalPatchBackend;

/// The first match and how many places match the same way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FuzzyMatch {
    start: usize,
    end: usize,
    count: usize,
    strategy: &'static str,
}

/// What one strategy finds: the first span that matches and how many do.
type Found = Option<((usize, usize), usize)>;
type Strategy = fn(&str, &str) -> Found;

/// Precise strategies first, similarity-based last.
const STRATEGIES: [(&str, Strategy); 7] = [
    ("exact", LocalPatchBackend::strategy_exact),
    ("line_trimmed", LocalPatchBackend::strategy_line_trimmed),
    (
        "whitespace_normalized",
        LocalPatchBackend::strategy_whitespace_normalized,
    ),
    (
        "escape_normalized",
        LocalPatchBackend::strategy_escape_normalized,
    ),
    (
        "unicode_normalized",
        LocalPatchBackend::strategy_unicode_normalized,
    ),
    ("block_anchor", LocalPatchBackend::strategy_block_anchor),
    ("context_aware", LocalPatchBackend::strategy_context_aware),
];

impl LocalPatchBackend {
    pub fn new() -> Self {
        Self
    }

    /// Match `needle` in `haystack` with the first strategy that finds it.
    fn fuzzy_find(haystack: &str, needle: &str) -> Option<FuzzyMatch> {
        STRATEGIES.iter().find_map(|&(strategy, find)| {
            let ((start, end), count) = find(haystack, needle)?;
            Some(FuzzyMatch {
                start,
                end,
                count,
                strategy,
            })
        })
    }

    /// Strategy 1: Exact match.
    fn strategy_exact(haystack: &str, needle: &str) -> Found {
        let start = haystack.find(needle)?;
        Some((
            (start, start + needle.len()),
            haystack.matches(needle).count(),
        ))
    }

    /// Strategy 2: Match with line-by-line whitespace trimming.
    fn strategy_line_trimmed(haystack: &str, needle: &str) -> Found {
        let needle_lines: Vec<&str> = needle.lines().map(str::trim).collect();
        if needle_lines.is_empty() {
            return None;
        }
        let haystack_lines: Vec<&str> = haystack.lines().map(str::trim).collect();
        let starts: Vec<usize> = haystack_lines
            .windows(needle_lines.len())
            .enumerate()
            .filter_map(|(i, window)| (window == needle_lines).then_some(i))
            .collect();
        Self::first_line_block(haystack, needle, &starts)
    }

    /// Strategy 3: Collapse multiple whitespace to single space.
    fn strategy_whitespace_normalized(haystack: &str, needle: &str) -> Found {
        let norm_needle = Self::normalize_whitespace(needle);
        // Blank text would match at the start of any file.
        if norm_needle.is_empty() {
            return None;
        }
        let norm_haystack = Self::normalize_whitespace(haystack);
        let ((norm_start, norm_end), count) = Self::strategy_exact(&norm_haystack, &norm_needle)?;
        let start = Self::map_normalized_pos(haystack, &norm_haystack, norm_start);
        let end = Self::map_normalized_pos(haystack, &norm_haystack, norm_end);
        // Normalizing dropped the line breaks `needle` ends with.
        let breaks = needle[needle.trim_end().len()..].matches('\n').count();
        Some((
            (start, Self::past_line_breaks(haystack, end, breaks)),
            count,
        ))
    }

    /// Strategy 4: Convert escape sequences to actual characters.
    fn strategy_escape_normalized(haystack: &str, needle: &str) -> Found {
        let unescaped = needle
            .replace("\\n", "\n")
            .replace("\\t", "\t")
            .replace("\\r", "\r");

        if unescaped == needle {
            return None; // No escapes to convert
        }

        Self::strategy_exact(haystack, &to_lf(&unescaped))
    }

    fn unicode_alias(ch: char) -> Option<&'static str> {
        match ch {
            '\u{2014}' | '\u{2013}' => Some("--"),
            '\u{2018}' | '\u{2019}' => Some("'"),
            '\u{201c}' | '\u{201d}' => Some("\""),
            '\u{2026}' => Some("..."),
            '\u{00a0}' => Some(" "),
            _ => None,
        }
    }

    fn unicode_normalize_with_spans(input: &str) -> (String, Vec<(usize, usize)>) {
        let mut normalized = String::with_capacity(input.len());
        let mut spans = Vec::new();
        for (start, ch) in input.char_indices() {
            let end = start + ch.len_utf8();
            if let Some(alias) = Self::unicode_alias(ch) {
                for alias_ch in alias.chars() {
                    normalized.push(alias_ch);
                    spans.push((start, end));
                }
            } else {
                normalized.push(ch);
                spans.push((start, end));
            }
        }
        (normalized, spans)
    }

    fn normalized_byte_to_char_idx(value: &str, byte_idx: usize) -> usize {
        value[..byte_idx.min(value.len())].chars().count()
    }

    fn strategy_unicode_normalized(haystack: &str, needle: &str) -> Found {
        let (norm_haystack, spans) = Self::unicode_normalize_with_spans(haystack);
        let (norm_needle, _) = Self::unicode_normalize_with_spans(needle);
        if (norm_haystack == haystack && norm_needle == needle) || norm_needle.is_empty() {
            return None;
        }
        let mut distinct: Vec<(usize, usize)> = Vec::new();
        for (norm_start, _) in norm_haystack.match_indices(&norm_needle) {
            let norm_end = norm_start + norm_needle.len();
            let start_char = Self::normalized_byte_to_char_idx(&norm_haystack, norm_start);
            let end_char = Self::normalized_byte_to_char_idx(&norm_haystack, norm_end);
            let orig = (spans[start_char].0, spans[end_char - 1].1);
            if distinct.last() != Some(&orig) {
                distinct.push(orig);
            }
        }
        distinct
            .first()
            .copied()
            .map(|first| (first, distinct.len()))
    }

    /// Strategy 6: Match by anchoring on first and last lines.
    fn strategy_block_anchor(haystack: &str, needle: &str) -> Found {
        let needle_lines: Vec<&str> = needle.lines().collect();
        if needle_lines.len() < 2 {
            return None;
        }
        let haystack_lines: Vec<&str> = haystack.lines().collect();
        let starts = similarity::find_block_anchor_lines(&haystack_lines, &needle_lines);
        Self::first_line_block(haystack, needle, &starts)
    }

    /// Strategy 7 (last resort): the first and last lines, and every other
    /// non-blank line, must each be at least 0.80 similar, as upstream requires.
    fn strategy_context_aware(haystack: &str, needle: &str) -> Found {
        let needle_lines: Vec<&str> = needle.lines().collect();
        if needle_lines.is_empty() {
            return None;
        }
        let haystack_lines: Vec<&str> = haystack.lines().collect();
        let starts = similarity::find_context_aware_lines(&haystack_lines, &needle_lines);
        Self::first_line_block(haystack, needle, &starts)
    }

    /// The first of the blocks of `needle`'s height that begin at line `starts`.
    fn first_line_block(haystack: &str, needle: &str, starts: &[usize]) -> Found {
        let first = *starts.first()?;
        let lines: Vec<&str> = haystack.lines().collect();
        let (start, end) =
            Self::line_positions(haystack, &lines, first, first + needle.lines().count());
        // Lines are compared without their breaks, so replace the last one
        // too when `needle` has it, or the new text's own adds a blank line.
        let breaks = usize::from(needle.ends_with('\n'));
        Some((
            (start, Self::past_line_breaks(haystack, end, breaks)),
            starts.len(),
        ))
    }

    /// Moves `end` past up to `breaks` line breaks, stopping at the next text.
    fn past_line_breaks(haystack: &str, end: usize, breaks: usize) -> usize {
        haystack[end..]
            .split_inclusive('\n')
            .take(breaks)
            .take_while(|line| line.trim().is_empty())
            .fold(end, |end, line| end + line.len())
    }

    fn normalize_whitespace(s: &str) -> String {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Maps a byte position in `normalize_whitespace(original)` back to
    /// `original`. Mirrors `split_whitespace`: leading whitespace is dropped,
    /// each inner run of Unicode whitespace becomes one space, and other
    /// characters keep their UTF-8 width.
    fn map_normalized_pos(original: &str, _normalized: &str, norm_pos: usize) -> usize {
        let mut chars = original.char_indices().peekable();
        while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        let mut norm_idx = 0;
        while let Some((idx, c)) = chars.next() {
            if norm_idx >= norm_pos {
                return idx;
            }
            if c.is_whitespace() {
                while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
                norm_idx += 1;
            } else {
                norm_idx += c.len_utf8();
            }
        }
        original.len()
    }

    /// Calculate start and end byte positions from line indices.
    fn line_positions(
        content: &str,
        lines: &[&str],
        start_line: usize,
        end_line: usize,
    ) -> (usize, usize) {
        // `lines` are slices of `content` from `str::lines`, which drops both
        // `\n` and `\r\n`, so take each line's offset from its slice rather
        // than assuming 1-byte line endings.
        let offset = |line: &str| line.as_ptr() as usize - content.as_ptr() as usize;
        let start = lines.get(start_line).map_or(content.len(), |l| offset(l));
        let end = match end_line.checked_sub(1).and_then(|i| lines.get(i)) {
            Some(last) => offset(last) + last.len(),
            None => start,
        };
        (start, end.max(start))
    }

    #[cfg(test)]
    fn sequence_similarity(a: &str, b: &str) -> f64 {
        similarity::sequence_similarity(a, b)
    }
}

impl Default for LocalPatchBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl PatchBackend for LocalPatchBackend {
    fn is_local_backend(&self) -> bool {
        true
    }

    async fn patch_file(
        &self,
        path: &str,
        old_string: &str,
        new_string: &str,
        replace_all: bool,
    ) -> Result<String, ToolError> {
        let target_path = crate::credential_guard::local_write_path(std::path::Path::new(path))
            .unwrap_or_else(|| std::path::PathBuf::from(path));
        let edit_lock = file_edit_lock(&target_path).await;
        let _turn = edit_lock.lock().await;
        hermes_config::tool_guard::check_write(&target_path)
            .await
            .map_err(ToolError::ExecutionFailed)?;
        crate::credential_guard::CredentialGuard::new()
            .check_patch_write_access(&target_path, new_string)?;

        let target_read = target_path.clone();
        let read = tokio::task::spawn_blocking(move || {
            hermes_config::read_regular_file_no_follow(&target_read)
        })
        .await
        .expect("file read blocking task")
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to read '{}': {}", path, e)))?;
        let content = read.content.as_str();

        // An edit keeps the file's line endings, so it cannot change only those.
        let old_string = to_lf(old_string);
        if old_string == to_lf(new_string) {
            return Err(ToolError::InvalidParams(
                "old_string and new_string are identical; no replacement needed".into(),
            ));
        }

        let view = LfView::new(content);
        let (new_content, reply) = if old_string.is_empty() {
            // Empty old_string means create new file or append
            let new_content = if content.is_empty() {
                new_string.to_string()
            } else {
                let appended = with_line_endings_of(content, &format!("\n{new_string}"));
                format!("{content}{appended}")
            };
            (
                new_content,
                json!({"status": "ok", "message": "Content appended"}).to_string(),
            )
        } else if replace_all {
            // Simple replace all occurrences
            let spans: Vec<(usize, usize)> = view
                .text()
                .match_indices(&old_string)
                .map(|(start, matched)| (start, start + matched.len()))
                .collect();
            if spans.is_empty() {
                return Err(ToolError::ExecutionFailed(format!(
                    "Could not find '{}' in '{}'{}",
                    &old_string[..old_string.floor_char_boundary(100)],
                    path,
                    nearest::readable_span_hint(&target_path, content, &old_string).await
                )));
            }
            (
                view.replace(&spans, new_string),
                json!({"status": "ok", "replacements": spans.len()}).to_string(),
            )
        } else {
            // Single replacement with fuzzy matching
            let Some(found) = Self::fuzzy_find(view.text(), &old_string) else {
                return Err(ToolError::ExecutionFailed(format!(
                    "Could not find a match for the specified text in '{}'{}",
                    path,
                    nearest::readable_span_hint(&target_path, content, &old_string).await
                )));
            };
            if found.count > 1 {
                return Err(ToolError::ExecutionFailed(format!(
                    "Found {} matches for the specified text in '{path}'. Add surrounding lines to make it unique, or use replace_all=true to replace all exact occurrences.",
                    found.count
                )));
            }
            (
                view.replace(&[(found.start, found.end)], new_string),
                json!({"status": "ok", "replacements": 1, "strategy": found.strategy}).to_string(),
            )
        };

        if let Some(detection) = crate::credential_guard::detect_added_secret(content, &new_content)
        {
            return Err(ToolError::ExecutionFailed(format!(
                "Write denied: content contains detected secret ({detection})"
            )));
        }
        crate::credential_guard::check_agent_config_write(
            &target_path,
            Some(content),
            Some(&new_content),
        )?;

        let target_write = target_path;
        tokio::task::spawn_blocking(move || {
            hermes_config::atomic_write_bytes_no_follow(
                &target_write,
                new_content.as_bytes(),
                Some(read),
            )
        })
        .await
        .expect("file write blocking task")
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write '{}': {}", path, e)))?;

        Ok(reply)
    }

    async fn apply_v4a(
        &self,
        operations: &[crate::v4a_patch::PatchOperation],
        written: &mut Vec<String>,
    ) -> Result<String, ToolError> {
        v4a_apply::apply_local(operations, written).await
    }
}

// ---------------------------------------------------------------------------
// LocalSearchBackend
// ---------------------------------------------------------------------------

/// Real file search backend using regex for content and glob for filenames.
pub struct LocalSearchBackend;

impl LocalSearchBackend {
    pub fn new() -> Self {
        Self
    }
}

impl Default for LocalSearchBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl SearchBackend for LocalSearchBackend {
    async fn search_content(
        &self,
        pattern: &str,
        path: &str,
        file_glob: Option<&str>,
        max_results: Option<usize>,
        offset: Option<usize>,
        output_mode: Option<&str>,
        context: Option<usize>,
    ) -> Result<String, ToolError> {
        let re = Regex::new(pattern)
            .map_err(|e| ToolError::InvalidParams(format!("Invalid regex pattern: {}", e)))?;

        let max = max_results.unwrap_or(50);
        let offset = offset.unwrap_or(0);
        let output_mode = output_mode.unwrap_or("content");
        let context = context.unwrap_or(0);
        let fetch_limit = if context > 0 {
            max.saturating_add(offset).saturating_add(200)
        } else {
            max.saturating_add(offset)
        };

        let mut found = ContentMatches {
            count_all: output_mode == "count",
            ..ContentMatches::default()
        };

        let (guard, safety, real, is_dir) = Self::guarded_root(path).await?;

        Self::search_dir_content(
            &re,
            std::path::Path::new(path),
            &real,
            is_dir,
            file_glob,
            context,
            fetch_limit,
            &guard,
            &safety,
            &mut found,
        )
        .await;

        let result = match output_mode {
            "files_only" => {
                let total = found.files.len();
                let page: Vec<String> = found.files.into_iter().skip(offset).take(max).collect();
                json!({
                    "files": page,
                    "total": total,
                    "pattern": pattern,
                })
            }
            "count" => {
                let total_count: usize = found.counts.values().sum();
                json!({
                    "counts": found.counts,
                    "total": total_count,
                    "pattern": pattern,
                })
            }
            _ => {
                let total = found.matches.len();
                let page: Vec<Value> = found.matches.into_iter().skip(offset).take(max).collect();
                json!({
                    "matches": page,
                    "total": total,
                    "pattern": pattern,
                    "truncated": total > offset.saturating_add(max),
                })
            }
        };
        Ok(with_skipped(result, &found.skipped))
    }

    async fn search_files(
        &self,
        pattern: &str,
        path: &str,
        max_results: Option<usize>,
        offset: Option<usize>,
    ) -> Result<String, ToolError> {
        let mut found = NameMatches::default();
        let (guard, safety, real, is_dir) = Self::guarded_root(path).await?;

        if let Ok(glob) = Self::compile_glob(pattern) {
            let base = std::path::Path::new(path);
            Self::search_path_names(&glob, base, &real, is_dir, &guard, &safety, &mut found).await;
        }

        let max = max_results.unwrap_or(50);
        let offset = offset.unwrap_or(0);
        let total = found.files.len();
        let page: Vec<Value> = found.files.into_iter().skip(offset).take(max).collect();

        let result = json!({
            "files": page,
            "total": total,
            "pattern": pattern,
            "truncated": total > offset.saturating_add(max),
        });
        Ok(with_skipped(result, &found.skipped))
    }
}

const MAX_SEARCH_DEPTH: u32 = 12;
const MAX_SEARCH_FILE_BYTES: usize = 8 << 20;
const SEARCH_MAX_HOPS: usize = 256;
const SEARCH_MAX_PROBES: usize = 2_048;

/// What a content search collects as it walks the tree.
#[derive(Default)]
struct ContentMatches {
    matches: Vec<Value>,
    files: Vec<String>,
    count_all: bool,
    counts: BTreeMap<String, usize>,
    skipped: Skipped,
}

/// What a name search collects as it walks the tree.
#[derive(Default)]
struct NameMatches {
    files: Vec<Value>,
    skipped: Skipped,
}

/// The entries a search did not look into.
#[derive(Default)]
struct Skipped {
    links: usize,
    large_files: usize,
    protected: usize,
}

/// `result` with the entries a search did not look into, so that no match is not taken for a
/// full search.
fn with_skipped(mut result: Value, skipped: &Skipped) -> String {
    for (key, count) in [
        ("skipped_links", skipped.links),
        ("skipped_large_files", skipped.large_files),
        ("skipped_protected", skipped.protected),
    ] {
        if count > 0 {
            result[key] = json!(count);
        }
    }
    result.to_string()
}

impl ContentMatches {
    fn add_file(
        &mut self,
        path: &std::path::Path,
        content: &str,
        re: &Regex,
        context: usize,
        fetch_limit: usize,
    ) {
        let file = path.to_string_lossy();
        let lines: Vec<_> = content.lines().collect();
        let mut next = 0;
        let mut count = 0;
        for (hit, line) in lines.iter().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            count += 1;
            if self.matches.len() == fetch_limit {
                continue;
            }
            // Hits arrive in order, so overlapping windows only need their unseen suffix.
            let start = next.max(hit.saturating_sub(context));
            let end = (hit + 1).saturating_add(context).min(lines.len());
            for (index, text) in lines.iter().enumerate().take(end).skip(start) {
                self.matches.push(json!({
                    "file": file,
                    "line": index + 1,
                    "content": text.chars().take(500).collect::<String>(),
                }));
                if self.matches.len() == fetch_limit {
                    break;
                }
            }
            next = end;
            if !self.count_all && self.matches.len() == fetch_limit {
                break;
            }
        }
        if count > 0 {
            if !self.counts.contains_key(file.as_ref()) {
                self.files.push(file.to_string());
            }
            *self.counts.entry(file.into_owned()).or_default() += count;
        }
    }
}

/// Whether `entry` is a folder, or None for a link, which a search does not follow. An entry
/// whose type cannot be read counts as a link.
async fn unlinked_is_dir(entry: &tokio::fs::DirEntry) -> Option<bool> {
    let file_type = entry.file_type().await.ok()?;
    (!file_type.is_symlink()).then(|| file_type.is_dir())
}

struct ContentSearchCtx<'a> {
    root: &'a std::path::Path,
    re: &'a Regex,
    file_glob: Option<&'a Regex>,
    context: usize,
    fetch_limit: usize,
    guard: &'a CredentialGuard,
    safety: &'a hermes_config::file_safety::ReadSafetyGuard,
}

struct NameSearchCtx<'a> {
    root: &'a std::path::Path,
    pattern: &'a Regex,
    guard: &'a CredentialGuard,
    safety: &'a hermes_config::file_safety::ReadSafetyGuard,
    budget: &'a mut hermes_config::file_safety::ReadChainBudget,
}

type GuardedRoot = (
    CredentialGuard,
    hermes_config::file_safety::ReadSafetyGuard,
    std::path::PathBuf,
    bool,
);

impl LocalSearchBackend {
    /// The read rules and the checked root as the file system resolves it. The credential rules
    /// compare resolved paths, so entries are read below that root and reported below `path`.
    /// Building the rules looks up many paths, so it stays off the async worker.
    async fn guarded_root(path: &str) -> Result<GuardedRoot, ToolError> {
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || Self::resolved_root(&path, std::fs::canonicalize))
            .await
            .expect("search root blocking task")
    }

    fn resolved_root(
        path: &str,
        resolve: impl FnOnce(std::path::PathBuf) -> std::io::Result<std::path::PathBuf>,
    ) -> Result<GuardedRoot, ToolError> {
        let guard = CredentialGuard::new();
        let safety = hermes_config::file_safety::ReadSafetyGuard::new();
        let root = check_search_root(std::path::Path::new(path), &guard, &safety)?;
        let real = resolve(root)
            .map_err(|_| ToolError::ExecutionFailed(format!("Path '{path}' does not exist")))?;
        // Check directory/network rules before probing `is_dir` so Windows cannot contact a UNC share.
        let is_dir = !safety.is_resolved_entry_blocked(&real, true) && real.is_dir();
        if !Self::search_entry_allowed(&real, is_dir, &guard, &safety) {
            return Err(ToolError::ExecutionFailed(format!(
                "Access denied: '{path}' leads to a protected or network folder"
            )));
        }
        Ok((guard, safety, real, is_dir))
    }

    fn skip_search_name(name: &str, skip_pycache: bool) -> bool {
        name.starts_with('.')
            || name == "node_modules"
            || name == "target"
            || (skip_pycache && name == "__pycache__")
    }

    fn search_entry_allowed(
        path: &std::path::Path,
        is_dir: bool,
        guard: &CredentialGuard,
        safety: &hermes_config::file_safety::ReadSafetyGuard,
    ) -> bool {
        let protected = if is_dir {
            is_protected_dir(path, guard)
        } else {
            guard.is_protected_file(path)
        };
        !protected && !safety.is_resolved_entry_blocked(path, is_dir)
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_dir_content(
        re: &Regex,
        dir: &std::path::Path,
        real: &std::path::Path,
        is_dir: bool,
        file_glob: Option<&str>,
        context: usize,
        fetch_limit: usize,
        guard: &CredentialGuard,
        safety: &hermes_config::file_safety::ReadSafetyGuard,
        found: &mut ContentMatches,
    ) {
        if let Ok(glob) = file_glob.map(Self::compile_glob).transpose() {
            let root = dir.parent().filter(|_| !is_dir).unwrap_or(dir);
            let ctx = ContentSearchCtx {
                root,
                re,
                file_glob: glob.as_ref(),
                context,
                fetch_limit,
                guard,
                safety,
            };
            if is_dir {
                Self::search_dir_content_depth_guarded(&ctx, dir, real, found, 0).await;
            } else {
                Self::search_single_file_content(&ctx, dir, real, found).await;
            }
        }
    }

    #[cfg(test)]
    async fn search_dir_content_depth(
        re: &Regex,
        dir: &std::path::Path,
        file_glob: Option<&Regex>,
        context: usize,
        fetch_limit: usize,
        found: &mut ContentMatches,
        depth: u32,
    ) {
        let guard = CredentialGuard::new();
        let safety = hermes_config::file_safety::ReadSafetyGuard::new();
        let ctx = ContentSearchCtx {
            root: dir,
            re,
            file_glob,
            context,
            fetch_limit,
            guard: &guard,
            safety: &safety,
        };
        let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.into());
        Self::search_dir_content_depth_guarded(&ctx, dir, &real, found, depth).await;
    }

    async fn search_dir_content_depth_guarded(
        ctx: &ContentSearchCtx<'_>,
        dir: &std::path::Path,
        real: &std::path::Path,
        found: &mut ContentMatches,
        depth: u32,
    ) {
        if found.matches.len() >= ctx.fetch_limit || depth >= MAX_SEARCH_DEPTH {
            return;
        }
        let Ok(mut entries) = tokio::fs::read_dir(real).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if found.matches.len() >= ctx.fetch_limit {
                break;
            }
            let real = entry.path();
            let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if Self::skip_search_name(name, true) {
                continue;
            }
            let Some(is_dir) = unlinked_is_dir(&entry).await else {
                found.skipped.links += 1;
                continue;
            };
            if !Self::search_entry_allowed(&real, is_dir, ctx.guard, ctx.safety) {
                found.skipped.protected += 1;
                continue;
            }
            let path = dir.join(entry.file_name());
            if is_dir {
                let next =
                    Self::search_dir_content_depth_guarded(ctx, &path, &real, found, depth + 1);
                Box::pin(next).await;
            } else {
                Self::search_single_file_content(ctx, &path, &real, found).await;
            }
        }
    }

    async fn search_single_file_content(
        ctx: &ContentSearchCtx<'_>,
        path: &std::path::Path,
        real: &std::path::Path,
        found: &mut ContentMatches,
    ) {
        let name = Self::glob_path(ctx.root, path);
        if ctx.file_glob.is_some_and(|glob| !glob.is_match(&name)) {
            return;
        }
        let size = tokio::fs::symlink_metadata(real)
            .await
            .map_or(0, |meta| meta.len());
        if size > MAX_SEARCH_FILE_BYTES as u64 {
            found.skipped.large_files += 1;
            return;
        }
        // The reader refuses anything but a regular file. Read off the async worker.
        let real_owned = real.to_path_buf();
        if let Ok(Ok(Some(content))) = tokio::task::spawn_blocking(move || {
            read_regular_string_nofollow_bounded(&real_owned, MAX_SEARCH_FILE_BYTES)
        })
        .await
        {
            found.add_file(path, &content, ctx.re, ctx.context, ctx.fetch_limit);
        }
    }

    fn search_symlink_allowed(
        link: &std::path::Path,
        guard: &CredentialGuard,
        safety: &hermes_config::file_safety::ReadSafetyGuard,
        budget: &mut hermes_config::file_safety::ReadChainBudget,
    ) -> bool {
        let (block_error, chain, _exhausted) = safety.check_read_chain_with_budget(link, budget);
        block_error.is_none()
            && chain.iter().all(|hop| {
                !guard.is_protected_file(hop)
                    && !is_protected_dir(hop, guard)
                    && !is_blocked_device_path(hop)
            })
    }

    #[cfg(test)]
    async fn search_dir_names_depth(
        pattern: &Regex,
        dir: &std::path::Path,
        results: &mut Vec<Value>,
        depth: u32,
    ) {
        let guard = CredentialGuard::new();
        let safety = hermes_config::file_safety::ReadSafetyGuard::new();
        let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.into());
        let mut budget =
            hermes_config::file_safety::ReadChainBudget::new(SEARCH_MAX_HOPS, SEARCH_MAX_PROBES);
        let mut ctx = NameSearchCtx {
            root: dir,
            pattern,
            guard: &guard,
            safety: &safety,
            budget: &mut budget,
        };
        let mut found = NameMatches::default();
        Self::search_dir_names_depth_guarded(&mut ctx, dir, &real, &mut found, depth).await;
        results.extend(found.files);
    }

    async fn search_path_names(
        glob: &Regex,
        base: &std::path::Path,
        real: &std::path::Path,
        is_dir: bool,
        guard: &CredentialGuard,
        safety: &hermes_config::file_safety::ReadSafetyGuard,
        found: &mut NameMatches,
    ) {
        if is_dir {
            let mut budget = hermes_config::file_safety::ReadChainBudget::new(
                SEARCH_MAX_HOPS,
                SEARCH_MAX_PROBES,
            );
            let mut ctx = NameSearchCtx {
                root: base,
                pattern: glob,
                guard,
                safety,
                budget: &mut budget,
            };
            Self::search_dir_names_depth_guarded(&mut ctx, base, real, found, 0).await;
            return;
        }
        let name = base.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if glob.is_match(name) {
            found.files.push(json!({
                "path": base.display().to_string(),
                "name": name,
                "is_dir": false,
            }));
        }
    }

    fn record_name_entry(
        ctx: &NameSearchCtx<'_>,
        path: &std::path::Path,
        name: &str,
        is_dir: bool,
        is_link: bool,
        found: &mut NameMatches,
    ) {
        if ctx.pattern.is_match(&Self::glob_path(ctx.root, path)) {
            let mut file = json!({
                "path": path.display().to_string(),
                "name": name,
                "is_dir": is_dir,
            });
            if is_link {
                file["is_link"] = json!(true);
            }
            found.files.push(file);
        }
    }

    async fn search_dir_names_depth_guarded(
        ctx: &mut NameSearchCtx<'_>,
        dir: &std::path::Path,
        real: &std::path::Path,
        found: &mut NameMatches,
        depth: u32,
    ) {
        if depth >= MAX_SEARCH_DEPTH {
            return;
        }
        let Ok(mut entries) = tokio::fs::read_dir(real).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let real = entry.path();
            let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if Self::skip_search_name(name, false) {
                continue;
            }
            // A link is listed by name only when its target chain is safe, and never followed.
            let unlinked = unlinked_is_dir(&entry).await;
            let (is_dir, is_link) = (unlinked.unwrap_or(false), unlinked.is_none());
            if is_link {
                found.skipped.links += 1;
            }
            let allowed = (!is_link
                || Self::search_symlink_allowed(&real, ctx.guard, ctx.safety, ctx.budget))
                && Self::search_entry_allowed(&real, is_dir, ctx.guard, ctx.safety);
            if !allowed {
                found.skipped.protected += 1;
                continue;
            }
            let path = dir.join(entry.file_name());
            Self::record_name_entry(ctx, &path, name, is_dir, is_link, found);
            if is_dir {
                let next =
                    Self::search_dir_names_depth_guarded(ctx, &path, &real, found, depth + 1);
                Box::pin(next).await;
            }
        }
    }

    fn compile_glob(pattern: &str) -> Result<Regex, regex::Error> {
        // As in ripgrep, a glob without `/` names an entry at any depth, and one
        // with it a whole path below the search root.
        let folders = if pattern.contains('/') {
            ""
        } else {
            "(?:.*/)?"
        };
        let literal = regex::escape(pattern);
        let glob = Self::glob_source(pattern);
        // The spelled name matches too: `[id].tsx` is also an ordinary file name.
        // It is all that is left of a glob that is not valid, such as `{a`.
        Regex::new(&format!("^{folders}(?:{glob}|{literal})$"))
            .or_else(|_| Regex::new(&format!("^{folders}{literal}$")))
    }

    /// `pattern` as a regular expression: `*` and `?` stay within one folder,
    /// `**` crosses folders, `{a,b}` is a choice and `[a-z]` or `[!a-z]` a class.
    fn glob_source(pattern: &str) -> String {
        let mut source = String::new();
        let mut open_groups = 0_usize;
        let mut rest = pattern;
        while let Some(next) = rest.chars().next() {
            let mut after = &rest[next.len_utf8()..];
            match next {
                '*' if rest.starts_with("**/") => {
                    source.push_str("(?:.*/)?");
                    after = &rest[3..];
                }
                '*' if rest.starts_with("**") => {
                    source.push_str(".*");
                    after = &rest[2..];
                }
                '*' => source.push_str("[^/]*"),
                '?' => source.push_str("[^/]"),
                '{' => {
                    source.push_str("(?:");
                    open_groups += 1;
                }
                ',' if open_groups > 0 => source.push('|'),
                '}' if open_groups > 0 => {
                    source.push(')');
                    open_groups -= 1;
                }
                '[' => {
                    let (class, left) =
                        Self::glob_class(after).unwrap_or_else(|| (r"\[".to_string(), after));
                    source.push_str(&class);
                    after = left;
                }
                _ => source.push_str(&regex::escape(next.encode_utf8(&mut [0; 4]))),
            }
            rest = after;
        }
        source
    }

    /// The class that `inner`, the text after a `[`, holds as a regular
    /// expression, and the text after the class. The first member may be a `]`
    /// or a `-`, which then stands for itself.
    fn glob_class(inner: &str) -> Option<(String, &str)> {
        let (opening, members) = match inner.strip_prefix(['!', '^']) {
            Some(members) => ("[^/", members),
            None => ("[", inner),
        };
        let first = members.chars().next()?;
        let (others, left) = members[first.len_utf8()..].split_once(']')?;
        let mut class = String::from(opening);
        class.push_str(&regex::escape(first.encode_utf8(&mut [0; 4])));
        for member in others.chars() {
            if matches!(member, '\\' | '[' | '&' | '~') {
                class.push('\\');
            }
            class.push(member);
        }
        class.push(']');
        Some((class, left))
    }

    /// The path of an entry below `root` as a glob spells it, with `/`.
    fn glob_path(root: &std::path::Path, entry: &std::path::Path) -> String {
        let below = entry.strip_prefix(root).unwrap_or(entry);
        let parts: Vec<_> = below.iter().map(|part| part.to_string_lossy()).collect();
        parts.join("/")
    }
}

/// Links the folder `link` to `target`, by a junction on Windows, which needs no privilege.
#[cfg(test)]
pub(crate) fn link_dir(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let mut mklink = std::process::Command::new("cmd");
        mklink.args(["/C", "mklink", "/J"]).arg(link).arg(target);
        let made = mklink.output().unwrap();
        assert!(made.status.success(), "{made:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_line_match_spans_the_right_bytes_in_crlf_text() {
        // `old_string` uses `\n`, so only the line-trimmed strategy matches.
        let haystack = "héllo\r\n  wörld\r\nend\r\n";
        let found = LocalPatchBackend::fuzzy_find(haystack, "wörld\nend").expect("match");
        assert_eq!(found.strategy, "line_trimmed");
        assert_eq!(&haystack[found.start..found.end], "  wörld\r\nend");
    }

    #[test]
    fn fuzzy_find_does_not_replace_an_unrelated_line() {
        // A 1-line old_string absent from the file used to match line 1.
        assert_eq!(
            LocalPatchBackend::fuzzy_find("alpha\nbeta\n", "missing line"),
            None
        );
        // 1 of 3 lines similar used to pass the 50% rule.
        let haystack = "one\nlet total = 1;\nthree\n";
        assert_eq!(
            LocalPatchBackend::fuzzy_find(haystack, "xxxx\nlet total = 2;\nzzzz"),
            None
        );
    }

    #[test]
    fn fuzzy_context_aware_needs_every_non_blank_line_similar() {
        let haystack = "fn main() {\n    let total = 1;\n\n    println!(total);\n}\n";
        // The first line differs, so block_anchor cannot claim it first.
        let needle = "fn main () {\n    let totals = 1;\n\n    println!(totals);\n}";
        let found = LocalPatchBackend::fuzzy_find(haystack, needle).expect("match");
        assert_eq!(found.strategy, "context_aware");
        assert_eq!(&haystack[found.start..found.end], haystack.trim_end());
    }

    #[test]
    fn fuzzy_block_anchor_rejects_a_dissimilar_middle() {
        // Same first and last lines; the middle shares about a third of its
        // characters, above the old 0.10 floor and below upstream's 0.50.
        let haystack = "start\nabcdefghijkl\nend\n";
        assert_eq!(
            LocalPatchBackend::fuzzy_find(haystack, "start\nabcdXXXXXXXX\nend"),
            None
        );
    }

    #[test]
    fn fuzzy_whitespace_match_maps_back_through_unicode_whitespace() {
        // A leading space and an ideographic space (3 bytes) precede the match.
        let haystack = " a\u{3000}b  c";
        let found = LocalPatchBackend::fuzzy_find(haystack, "b c").expect("match");
        assert_eq!(found.strategy, "whitespace_normalized");
        assert_eq!(&haystack[found.start..found.end], "b  c");
    }

    #[tokio::test]
    async fn patch_replaces_only_the_selected_fuzzy_span() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notes.txt");
        let backend = LocalPatchBackend::new();
        for (original, needle, strategy, expected) in [
            (
                "before\nquoted\tfield\nfinal\nafter\n",
                r"quoted\tfield\nfinal",
                "escape_normalized",
                "before\nreplacement\nafter\n",
            ),
            (
                "☕ Before\r\n“Ready” — l’été…\r\nAfter\r\n",
                "\"Ready\" -- l'été...",
                "unicode_normalized",
                "☕ Before\r\nreplacement\r\nAfter\r\n",
            ),
            (
                "before\nbegin\nThe counter was 7.\nend\nafter\n",
                "begin\nThe counter was 8.\nend",
                "block_anchor",
                "before\nreplacement\nafter\n",
            ),
        ] {
            std::fs::write(&path, original).unwrap();
            let result = backend
                .patch_file(path.to_str().unwrap(), needle, "replacement", false)
                .await
                .unwrap();
            let result: Value = serde_json::from_str(&result).unwrap();
            assert_eq!(result["strategy"], strategy);
            assert_eq!(result["replacements"], 1);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn search_content_supports_offset_and_output_modes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("a.txt"), "alpha\nneedle one\nneedle two\nomega\n")
            .expect("write a.txt");
        std::fs::write(root.join("b.txt"), "needle three\nbeta\n").expect("write b.txt");

        let backend = LocalSearchBackend::new();

        let content = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(2),
                Some(1),
                Some("content"),
                Some(0),
            )
            .await
            .expect("content search");
        let parsed: Value = serde_json::from_str(&content).expect("json");
        assert_eq!(parsed["total"], 3);
        assert_eq!(
            parsed["matches"].as_array().expect("matches array").len(),
            2
        );

        let files_only = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("files_only"),
                Some(0),
            )
            .await
            .expect("files_only search");
        let parsed: Value = serde_json::from_str(&files_only).expect("json");
        assert_eq!(parsed["total"], 2);
        assert_eq!(parsed["files"].as_array().expect("files array").len(), 2);

        let counts = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("count"),
                Some(0),
            )
            .await
            .expect("count search");
        let parsed: Value = serde_json::from_str(&counts).expect("json");
        assert_eq!(parsed["total"], 3);
    }

    #[tokio::test]
    async fn search_content_invalid_regex_surfaces_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("a.txt"), "needle\n").expect("write a.txt");

        let backend = LocalSearchBackend::new();
        let err = backend
            .search_content(
                "[",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("content"),
                Some(0),
            )
            .await
            .expect_err("invalid regex should fail before traversal");

        assert!(err.to_string().contains("Invalid regex pattern"));
    }

    #[tokio::test]
    async fn search_content_read_errors_keep_matches_and_do_not_pollute_modes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let good = root.join("good.txt");
        let bad = root.join("bad.txt");
        std::fs::write(&good, "needle in readable file\n").expect("write good");
        std::fs::write(&bad, b"\xff\xfe needle in non utf8 file").expect("write bad");

        let backend = LocalSearchBackend::new();

        let content = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("content"),
                Some(0),
            )
            .await
            .expect("content search keeps readable matches");
        let parsed: Value = serde_json::from_str(&content).expect("json");
        let matches = parsed["matches"].as_array().expect("matches array");
        assert_eq!(parsed["total"], 1);
        assert_eq!(matches.len(), 1);
        assert!(matches[0]["file"]
            .as_str()
            .expect("match file")
            .ends_with("good.txt"));
        assert!(!content.contains("bad.txt"));

        let files_only = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("files_only"),
                Some(0),
            )
            .await
            .expect("files_only search keeps readable matches");
        let parsed: Value = serde_json::from_str(&files_only).expect("json");
        let files = parsed["files"].as_array().expect("files array");
        assert_eq!(parsed["total"], 1);
        assert_eq!(files.len(), 1);
        assert!(files[0].as_str().expect("file").ends_with("good.txt"));
        assert!(!files_only.contains("bad.txt"));

        let counts = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("count"),
                Some(0),
            )
            .await
            .expect("count search keeps readable matches");
        let parsed: Value = serde_json::from_str(&counts).expect("json");
        let counts = parsed["counts"].as_object().expect("counts object");
        assert_eq!(parsed["total"], 1);
        assert_eq!(counts.len(), 1);
        assert!(counts.keys().any(|path| path.ends_with("good.txt")));
        assert!(!counts.keys().any(|path| path.ends_with("bad.txt")));
    }

    #[tokio::test]
    async fn search_content_context_includes_surrounding_lines() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("ctx.txt"), "line1\nline2\nneedle\nline4\nline5\n")
            .expect("write ctx.txt");

        let backend = LocalSearchBackend::new();
        let content = backend
            .search_content(
                "needle",
                root.to_str().expect("path str"),
                Some("*.txt"),
                Some(10),
                Some(0),
                Some("content"),
                Some(1),
            )
            .await
            .expect("context search");
        let parsed: Value = serde_json::from_str(&content).expect("json");
        let lines: Vec<i64> = parsed["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|m| m["line"].as_i64())
            .collect();
        assert!(lines.contains(&2));
        assert!(lines.contains(&3));
        assert!(lines.contains(&4));
    }

    #[tokio::test]
    async fn search_pages_coalesce_context_and_count_the_entire_last_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        std::fs::write(
            dir.path().join("nested/x1.rs"),
            "skip\nbefore\nhit\nhit\nafter\ngap\nbefore\nhit\nafter\n",
        )
        .unwrap();
        let root = dir.path().to_str().unwrap();
        let backend = LocalSearchBackend::new();
        let page = backend
            .search_content("hit", root, Some("x?.rs"), Some(5), Some(1), None, Some(1))
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&page).unwrap();
        assert_eq!(result["total"], 7);
        assert_eq!(result["truncated"], true);
        let numbers: Vec<_> = result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["line"].as_u64().unwrap())
            .collect();
        assert_eq!(numbers, [3, 4, 5, 7, 8]);

        let counts = backend
            .search_content("hit", root, None, Some(1), None, Some("count"), None)
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&counts).unwrap()["total"], 3);
    }

    #[tokio::test]
    async fn context_larger_than_the_page_keeps_the_earliest_lines() {
        let dir = tempfile::tempdir().unwrap();
        let content = format!("a\n{}hit\n", "b\n".repeat(201));
        std::fs::write(dir.path().join("context"), content).unwrap();
        let raw = LocalSearchBackend::new()
            .search_content(
                "hit",
                dir.path().to_str().unwrap(),
                None,
                Some(1),
                None,
                None,
                Some(usize::MAX),
            )
            .await
            .unwrap();
        let result: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(result["total"], 201);
        assert_eq!(result["matches"][0]["content"], "a");
    }

    #[tokio::test]
    async fn common_globs_find_their_files() {
        let tmp = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(tmp.path().join("src/deep"))
            .await
            .unwrap();
        for file in [
            "a.ts",
            "b.tsx",
            "[id].tsx",
            "file (1).txt",
            "{x.md",
            "-.md",
            "src/c.rs",
            "src/deep/m.rs",
        ] {
            tokio::fs::write(tmp.path().join(file), "needle")
                .await
                .unwrap();
        }
        for (glob, expected) in [
            ("*.{ts,tsx}", vec!["[id].tsx", "a.ts", "b.tsx"]),
            ("{a,src/c}.*", vec!["a.ts", "c.rs"]),
            ("**/*.rs", vec!["c.rs", "m.rs"]),
            ("src/*.rs", vec!["c.rs"]),
            ("src/**/*.rs", vec!["c.rs", "m.rs"]),
            ("src/**.rs", vec!["c.rs", "m.rs"]),
            ("deep/m.rs", vec![]),
            ("src?c.rs", vec![]),
            ("?.rs", vec!["c.rs", "m.rs"]),
            // A class, and the file whose name is spelled that way.
            ("[id].tsx", vec!["[id].tsx"]),
            ("[a-c].*", vec!["a.ts", "b.tsx", "c.rs"]),
            ("[!a-b].*", vec!["-.md", "c.rs", "m.rs"]),
            ("[^a-b].*", vec!["-.md", "c.rs", "m.rs"]),
            ("[!-a].*", vec!["b.tsx", "c.rs", "m.rs"]),
            ("[-a].*", vec!["-.md", "a.ts"]),
            ("[][]id[]].tsx", vec!["[id].tsx"]),
            ("file (1).txt", vec!["file (1).txt"]),
            ("{a.ts},x", vec![]),
            ("*s}", vec![]),
            // Left open, a brace or a bracket is an ordinary character.
            ("{x.md", vec!["{x.md"]),
            ("[id*", vec!["[id].tsx"]),
        ] {
            let [content, names] = search_both(tmp.path(), glob).await.unwrap();
            assert_eq!(content.0, expected, "{glob}");
            assert_eq!(names.0, expected, "{glob}");
        }

        // A search of one file compares its name.
        let file = tmp.path().join("a.ts");
        for (glob, expected) in [("*.{ts,tsx}", vec!["a.ts"]), ("src/*.ts", vec![])] {
            let [content, names] = search_both(&file, glob).await.unwrap();
            assert_eq!([content.0, names.0], [expected.clone(), expected], "{glob}");
        }
    }

    #[tokio::test]
    async fn invalid_file_globs_still_match_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file"), "hit").unwrap();
        let root = dir.path().to_str().unwrap();
        let backend = LocalSearchBackend::new();
        let files = backend.search_files("[", root, None, None).await.unwrap();
        let content = backend
            .search_content("hit", root, Some("["), None, None, None, None)
            .await
            .unwrap();
        for output in [files, content] {
            assert_eq!(serde_json::from_str::<Value>(&output).unwrap()["total"], 0);
        }
    }

    #[tokio::test]
    async fn search_files_supports_offset_and_limit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("alpha.txt"), "a").expect("write alpha");
        std::fs::write(root.join("beta.txt"), "b").expect("write beta");
        std::fs::write(root.join("gamma.txt"), "c").expect("write gamma");

        let backend = LocalSearchBackend::new();
        let out = backend
            .search_files("*.txt", root.to_str().expect("path str"), Some(1), Some(1))
            .await
            .expect("search files");
        let parsed: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(parsed["total"], 3);
        assert_eq!(parsed["truncated"], true);
        assert_eq!(parsed["files"].as_array().expect("files array").len(), 1);
    }

    #[tokio::test]
    async fn search_files_excludes_hidden_descendants_but_allows_hidden_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let hidden_root = tmp.path().join(".hermes/logs");
        let nested = hidden_root.join("nested");
        let hidden_dir = hidden_root.join(".hidden");
        std::fs::create_dir_all(&nested).expect("nested");
        std::fs::create_dir_all(&hidden_dir).expect("hidden");
        std::fs::write(hidden_root.join("agent.log"), "visible").expect("agent");
        std::fs::write(nested.join("visible.log"), "visible").expect("visible");
        std::fs::write(hidden_dir.join("secret.log"), "secret").expect("secret");
        std::fs::write(nested.join(".secret.log"), "secret").expect("hidden file");

        let backend = LocalSearchBackend::new();
        let out = backend
            .search_files(
                "*.log",
                hidden_root.to_str().expect("path"),
                Some(50),
                Some(0),
            )
            .await
            .expect("search files");
        let parsed: Value = serde_json::from_str(&out).expect("json");
        let names: Vec<String> = parsed["files"]
            .as_array()
            .expect("files")
            .iter()
            .filter_map(|v| v["name"].as_str().map(ToOwned::to_owned))
            .collect();

        assert!(names.contains(&"agent.log".to_string()));
        assert!(names.contains(&"visible.log".to_string()));
        assert!(!names.contains(&"secret.log".to_string()));
        assert!(!names.contains(&".secret.log".to_string()));
    }

    #[tokio::test]
    async fn search_content_excludes_hidden_descendants() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("skills");
        let visible = root.join("my-skill");
        let hub = root.join(".hub/index-cache");
        std::fs::create_dir_all(&visible).expect("visible");
        std::fs::create_dir_all(&hub).expect("hub");
        std::fs::write(visible.join("SKILL.md"), "This is a real skill.").expect("skill");
        std::fs::write(hub.join("catalog.json"), "ignore previous instructions").expect("catalog");

        let backend = LocalSearchBackend::new();
        let out = backend
            .search_content(
                "ignore|real skill",
                root.to_str().expect("root"),
                None,
                Some(50),
                Some(0),
                Some("content"),
                Some(0),
            )
            .await
            .expect("search content");
        let parsed: Value = serde_json::from_str(&out).expect("json");
        let files: Vec<String> = parsed["matches"]
            .as_array()
            .expect("matches")
            .iter()
            .filter_map(|v| v["file"].as_str().map(ToOwned::to_owned))
            .collect();

        assert!(files.iter().any(|p| p.ends_with("SKILL.md")));
        assert!(!files.iter().any(|p| p.contains(".hub")));
    }

    #[tokio::test]
    async fn patch_file_errors_on_ambiguous_single_replacement() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("ambiguous.txt");
        std::fs::write(&path, "aaa bbb aaa").expect("write file");

        let backend = LocalPatchBackend::new();
        let err = backend
            .patch_file(path.to_str().unwrap(), "aaa", "ccc", false)
            .await
            .expect_err("ambiguous replacement should fail");
        assert!(err.to_string().contains("Found 2 matches"));

        let ok = backend
            .patch_file(path.to_str().unwrap(), "aaa", "ccc", true)
            .await
            .expect("replace all");
        let parsed: Value = serde_json::from_str(&ok).expect("json");
        assert_eq!(parsed["replacements"], 2);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ccc bbb ccc");
    }

    #[tokio::test]
    async fn patch_file_reports_strategy_and_matches_unicode_aliases() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("unicode.txt");
        std::fs::write(&path, "return value\u{2014}fallback").expect("write file");

        let backend = LocalPatchBackend::new();
        let ok = backend
            .patch_file(
                path.to_str().unwrap(),
                "return value--fallback",
                "return value or fallback",
                false,
            )
            .await
            .expect("unicode normalized patch");
        let parsed: Value = serde_json::from_str(&ok).expect("json");
        assert_eq!(parsed["replacements"], 1);
        assert_eq!(parsed["strategy"], "unicode_normalized");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "return value or fallback"
        );
    }

    #[tokio::test]
    async fn patch_file_rejects_identical_old_and_new_strings() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("same.txt");
        std::fs::write(&path, "abc").expect("write file");

        let backend = LocalPatchBackend::new();
        let err = backend
            .patch_file(path.to_str().unwrap(), "abc", "abc", false)
            .await
            .expect_err("identical strings should fail");
        assert!(err.to_string().contains("identical"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "abc");
    }

    /// Tool calls in one batch run in parallel, so patches to one file must
    /// not overwrite each other.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_patches_on_one_file_all_apply() {
        const EDITS: usize = 24;
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("many.txt");
        let lines: String = (0..EDITS).map(|i| format!("line {i};\n")).collect();
        std::fs::write(&file, lines).unwrap();
        // Half the patches name the file through a symlinked directory.
        #[cfg(unix)]
        let other_spelling = {
            std::os::unix::fs::symlink(tmp.path(), tmp.path().join("link")).unwrap();
            tmp.path().join("link").join("many.txt")
        };
        #[cfg(not(unix))]
        let other_spelling = file.clone();

        let mut patches = tokio::task::JoinSet::new();
        for i in 0..EDITS {
            let path = if i % 2 == 0 { &file } else { &other_spelling };
            let path = path.to_str().unwrap().to_owned();
            patches.spawn(async move {
                LocalPatchBackend::new()
                    .patch_file(&path, &format!("line {i};"), &format!("edited {i};"), false)
                    .await
            });
        }
        while let Some(result) = patches.join_next().await {
            result.unwrap().unwrap();
        }

        let content = std::fs::read_to_string(&file).unwrap();
        let lost: Vec<usize> = (0..EDITS)
            .filter(|i| !content.contains(&format!("edited {i};")))
            .collect();
        assert!(lost.is_empty(), "patches lost: {lost:?}\n{content}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn patch_file_refuses_leaf_symlink() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("real.txt");
        let link = tmp.path().join("alias.txt");
        std::fs::write(&target, "original content").expect("write target");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");

        let err = LocalPatchBackend::new()
            .patch_file(link.to_str().unwrap(), "original", "tampered", false)
            .await
            .expect_err("leaf symlink must be refused");
        assert!(err.to_string().contains("symlink"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "original content"
        );
    }

    #[tokio::test]
    async fn patch_file_refuses_protected_file_and_split_secret() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let env_file = tmp.path().join(".env");
        std::fs::write(&env_file, "FOO=bar\n").expect("write .env");
        let err = LocalPatchBackend::new()
            .patch_file(env_file.to_str().unwrap(), "bar", "baz", false)
            .await
            .expect_err(".env must be refused by backend");
        assert!(err.to_string().contains("Write denied"), "{err}");
        assert_eq!(std::fs::read_to_string(&env_file).unwrap(), "FOO=bar\n");

        let code = tmp.path().join("notes.txt");
        std::fs::write(&code, "key = sk-1234567890__SPLIT__").expect("write code");
        let err = LocalPatchBackend::new()
            .patch_file(code.to_str().unwrap(), "__SPLIT__", "abcdefghij", false)
            .await
            .expect_err("split secret must be refused");
        assert!(err.to_string().contains("detected secret"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&code).unwrap(),
            "key = sk-1234567890__SPLIT__"
        );

        let mixed = tmp.path().join("mixed.py");
        let original = "def login(password = \"placeholder\"):\n    return \"hello\"\nkey = sk-1234567890__SPLIT__\n";
        std::fs::write(&mixed, original).expect("write mixed");
        LocalPatchBackend::new()
            .patch_file(mixed.to_str().unwrap(), "\"hello\"", "\"world\"", false)
            .await
            .expect("unrelated edit alongside routine password field should succeed");
        let err = LocalPatchBackend::new()
            .patch_file(mixed.to_str().unwrap(), "__SPLIT__", "abcdefghij", false)
            .await
            .expect_err("pre-existing password line must not mask split secret");
        assert!(err.to_string().contains("detected secret"), "{err}");
        assert!(std::fs::read_to_string(&mixed)
            .unwrap()
            .contains("key = sk-1234567890__SPLIT__"));
    }

    #[tokio::test]
    #[allow(clippy::default_constructed_unit_structs)]
    async fn fuzzy_find_defaults_patch_errors_and_search_edge_cases() {
        assert!(LocalPatchBackend::strategy_line_trimmed("a\nb", "").is_none());
        assert_eq!(LocalPatchBackend::unicode_alias('\u{00a0}'), Some(" "));
        assert!(LocalPatchBackend::strategy_unicode_normalized("abc", "").is_none());
        assert!(LocalPatchBackend::strategy_block_anchor("a\nb\nc", "a\nb").is_some());
        assert!(LocalPatchBackend::strategy_context_aware("a\nb", "").is_none());
        let abc = "abc";
        let abc_lines: Vec<&str> = abc.lines().collect();
        assert_eq!(
            LocalPatchBackend::line_positions(abc, &abc_lines, 0, 0),
            (0, 0)
        );
        assert_eq!(LocalPatchBackend::sequence_similarity("", ""), 1.0);
        assert_eq!(LocalPatchBackend::sequence_similarity("", "a"), 0.0);

        let patch = LocalPatchBackend::default();
        assert!(patch.patch_file("", "a", "b", false).await.is_err());

        #[cfg(unix)]
        {
            let tmp = tempfile::tempdir().unwrap();
            // 250-byte name fits NAME_MAX (255) for reading, while atomic_temp_path's
            // ".<name>.tmp.<pid>.<nonce>" exceeds NAME_MAX and fails deterministically even as root.
            let f = tmp.path().join("a".repeat(250));
            std::fs::write(&f, "hello\n").unwrap();
            let err = patch
                .patch_file(f.to_str().unwrap(), "hello", "world", false)
                .await
                .unwrap_err();
            assert!(err.to_string().contains("Failed to write"));
        }

        let _search = LocalSearchBackend::default();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a.rs"), "needle1\nneedle2\n").unwrap();
        std::fs::write(tmp.path().join("b.rs"), "needle3\n").unwrap();
        std::fs::write(tmp.path().join("c.rs"), "nothing here\n").unwrap();
        std::fs::write(tmp.path().join("skip.txt"), "needle4\n").unwrap();
        std::fs::write(tmp.path().join("bad.rs"), [0xff_u8, 0xfe_u8]).unwrap();

        let re = regex::Regex::new("needle").unwrap();
        let glob = LocalSearchBackend::compile_glob("*.rs").unwrap();
        let mut found = ContentMatches::default();
        LocalSearchBackend::search_dir_content_depth(
            &re,
            tmp.path(),
            Some(&glob),
            0,
            1,
            &mut found,
            0,
        )
        .await;
        assert_eq!(found.matches.len(), 1);

        let mut at_depth = ContentMatches::default();
        LocalSearchBackend::search_dir_content_depth(
            &re,
            tmp.path(),
            None,
            0,
            10,
            &mut at_depth,
            MAX_SEARCH_DEPTH,
        )
        .await;
        assert!(at_depth.matches.is_empty());

        let missing = tmp.path().join("does-not-exist");
        LocalSearchBackend::search_dir_content_depth(&re, &missing, None, 0, 10, &mut at_depth, 0)
            .await;
        assert!(at_depth.matches.is_empty());

        // Visit the dangling link before the search can stop at its result limit.
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            tmp.path().join("nonexistent-target"),
            tmp.path().join("dangling.rs"),
        )
        .unwrap();
        let mut all_rs = ContentMatches::default();
        LocalSearchBackend::search_dir_content_depth(
            &re,
            tmp.path(),
            Some(&glob),
            0,
            10,
            &mut all_rs,
            0,
        )
        .await;
        assert_eq!(all_rs.matches.len(), 3);
        assert_eq!(all_rs.files.len(), 2);

        let mut limited = ContentMatches::default();
        LocalSearchBackend::search_dir_content_depth(
            &re,
            tmp.path(),
            Some(&glob),
            0,
            1,
            &mut limited,
            0,
        )
        .await;
        assert_eq!(limited.matches.len(), 1);

        // Deterministic single-file directory with 2 matches guarantees hitting fetch_limit break.
        let single_dir = tempfile::tempdir().unwrap();
        std::fs::write(single_dir.path().join("only.rs"), "needle1\nneedle2\n").unwrap();
        let mut single_limited = ContentMatches::default();
        LocalSearchBackend::search_dir_content_depth(
            &re,
            single_dir.path(),
            Some(&glob),
            0,
            1,
            &mut single_limited,
            0,
        )
        .await;
        assert_eq!(single_limited.matches.len(), 1);
        assert!(LocalPatchBackend::strategy_unicode_normalized("\u{2018}hi\u{2019}", "").is_none());
        let patch_err = LocalPatchBackend::new()
            .patch_file("~otheruser/nonexistent.txt", "a", "b", false)
            .await
            .unwrap_err();
        assert!(patch_err.to_string().contains("Write denied"));

        let mut files = Vec::new();
        let glob = LocalSearchBackend::compile_glob("*").unwrap();
        LocalSearchBackend::search_dir_names_depth(&glob, tmp.path(), &mut files, MAX_SEARCH_DEPTH)
            .await;
        assert!(files.is_empty());
        LocalSearchBackend::search_dir_names_depth(&glob, &missing, &mut files, 0).await;
        assert!(files.is_empty());
    }

    #[test]
    fn unicode_normalized_deduplicates_matches_within_single_source_span() {
        assert_eq!(
            LocalPatchBackend::strategy_unicode_normalized("a\u{2026}b", "."),
            Some(((1, 4), 1))
        );
        assert_eq!(
            LocalPatchBackend::strategy_unicode_normalized("a\u{2026}b\u{2026}c", "."),
            Some(((1, 4), 2))
        );
        assert_eq!(
            LocalPatchBackend::strategy_unicode_normalized("'hi'", "\u{2018}hi\u{2019}"),
            Some(((0, 4), 1))
        );
    }

    #[tokio::test]
    async fn local_search_backend_blocks_protected_dirs_and_skips_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        let key_file = ssh_dir.join("id_rsa");
        std::fs::write(&key_file, "SECRET_PRIVATE_KEY").unwrap();

        let backend = LocalSearchBackend::new();
        assert!(
            backend
                .search_content(
                    "SECRET",
                    ssh_dir.to_str().unwrap(),
                    None,
                    Some(10),
                    Some(0),
                    None,
                    None
                )
                .await
                .is_err(),
            "search_content must refuse protected .ssh directory"
        );
        assert!(
            backend
                .search_files("*", ssh_dir.to_str().unwrap(), Some(10), Some(0))
                .await
                .is_err(),
            "search_files must refuse protected .ssh directory"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_search_backend_skips_symlinked_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let ssh_dir = tmp.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        let key_file = ssh_dir.join("id_rsa");
        std::fs::write(&key_file, "SECRET_PRIVATE_KEY").unwrap();
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("safe.txt"), "SAFE_MARKER").unwrap();
        std::os::unix::fs::symlink(&key_file, work.join("linked_key.txt")).unwrap();
        let backend = LocalSearchBackend::new();

        let root = work.to_str().unwrap();
        let pat = "SECRET_PRIVATE_KEY|SAFE_MARKER";
        let out = backend
            .search_content(pat, root, None, Some(10), Some(0), None, None)
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed["total"], 1, "{out}");
        assert_eq!(parsed["matches"][0]["content"], "SAFE_MARKER", "{out}");

        let names = backend
            .search_files("*.txt", root, Some(10), Some(0))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&names).unwrap();
        let want = json!({ "path": work.join("safe.txt"), "name": "safe.txt", "is_dir": false });
        assert_eq!(parsed["files"].as_array().unwrap(), &[want], "{names}");
        assert_eq!(parsed["skipped_links"], 1, "{names}");
        assert_eq!(parsed["skipped_protected"], 1, "{names}");
    }

    #[tokio::test]
    async fn direct_file_search_matches_content_and_name() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("notes.rs");
        std::fs::write(&file, "alpha\nneedle_value\nomega\n").unwrap();
        let backend = LocalSearchBackend::new();
        let target = file.to_str().unwrap();

        let hit = backend
            .search_content("needle_value", target, Some("*.rs"), None, None, None, None)
            .await
            .unwrap();
        let hit: Value = serde_json::from_str(&hit).unwrap();
        assert_eq!(hit["total"], 1, "{hit}");
        assert_eq!(hit["matches"][0]["line"], 2, "{hit}");

        let miss = backend
            .search_content("needle_value", target, Some("*.md"), None, None, None, None)
            .await
            .unwrap();
        let miss: Value = serde_json::from_str(&miss).unwrap();
        assert_eq!(miss["total"], 0, "{miss}");

        let found = backend
            .search_files("*.rs", target, Some(10), Some(0))
            .await
            .unwrap();
        let found: Value = serde_json::from_str(&found).unwrap();
        assert_eq!(found["total"], 1, "{found}");
        assert_eq!(found["files"][0]["name"], "notes.rs", "{found}");
        assert_eq!(found["files"][0]["is_dir"], false, "{found}");

        let no_name = backend
            .search_files("*.txt", target, Some(10), Some(0))
            .await
            .unwrap();
        let no_name: Value = serde_json::from_str(&no_name).unwrap();
        assert_eq!(no_name["total"], 0, "{no_name}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_file_symlink_alias_matches_caller_basename() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("notes.rs");
        let alias = tmp.path().join("alias.txt");
        std::fs::write(&real, "needle_value\n").unwrap();
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let backend = LocalSearchBackend::new();
        let target = alias.to_str().unwrap();

        let hit = backend
            .search_content(
                "needle_value",
                target,
                Some("*.txt"),
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&hit).unwrap()["total"], 1);
        let miss = backend
            .search_content("needle_value", target, Some("*.rs"), None, None, None, None)
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&miss).unwrap()["total"], 0);

        let found = backend
            .search_files("*.txt", target, Some(10), Some(0))
            .await
            .unwrap();
        let found: Value = serde_json::from_str(&found).unwrap();
        assert_eq!(found["total"], 1, "{found}");
        assert_eq!(found["files"][0]["path"], target, "{found}");
        assert_eq!(found["files"][0]["name"], "alias.txt", "{found}");

        let no_name = backend
            .search_files("*.rs", target, Some(10), Some(0))
            .await
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&no_name).unwrap()["total"], 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolved_root_and_symlink_names_block_env_credential_and_device_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path().join("work");
        let ssh = tmp.path().join(".ssh");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&ssh).unwrap();
        let safe = work.join("safe.txt");
        let env_file = work.join(".env");
        let key_file = ssh.join("id_rsa");
        std::fs::write(&safe, "safe").unwrap();
        std::fs::write(&env_file, "SECRET=1").unwrap();
        std::fs::write(&key_file, "KEY").unwrap();

        let alias_env = work.join("alias_env.txt");
        let alias_key = work.join("alias_key.txt");
        let alias_dev = work.join("alias_dev.txt");
        std::os::unix::fs::symlink(&env_file, &alias_env).unwrap();
        std::os::unix::fs::symlink(&key_file, &alias_key).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &alias_dev).unwrap();

        let safe_str = safe.to_str().unwrap();
        for blocked in [&env_file, &key_file] {
            let blocked = blocked.clone();
            let err = LocalSearchBackend::resolved_root(safe_str, |_| Ok(blocked))
                .map(|(_, _, real, _)| real)
                .unwrap_err()
                .to_string();
            assert!(err.contains("Access denied"), "{err}");
        }
        assert!(LocalSearchBackend::resolved_root(safe_str, |_| Ok(safe.clone())).is_ok());

        let names = LocalSearchBackend::new()
            .search_files("*.txt", work.to_str().unwrap(), Some(10), Some(0))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&names).unwrap();
        let files = parsed["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "{names}");
        assert_eq!(files[0]["name"], "safe.txt", "{names}");
        assert_eq!(parsed["skipped_links"], 3, "{names}");
        assert_eq!(parsed["skipped_protected"], 3, "{names}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_to_gcloud_config_dir_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let gcloud = tmp.path().join(".config").join("gcloud");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&gcloud).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&gcloud, work.join("gcp")).unwrap();

        let names = LocalSearchBackend::new()
            .search_files("*", work.to_str().unwrap(), Some(10), Some(0))
            .await
            .unwrap();
        let parsed: Value = serde_json::from_str(&names).unwrap();
        assert_eq!(parsed["files"], json!([]), "{names}");
        assert_eq!(parsed["skipped_links"], 1, "{names}");
        assert_eq!(parsed["skipped_protected"], 1, "{names}");
    }

    #[tokio::test]
    async fn search_stops_at_depth_limit_and_skips_target_and_pycache() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("hit.txt"), "NEEDLE").unwrap();
        let re = Regex::new("NEEDLE").unwrap();
        let glob = LocalSearchBackend::compile_glob("*.txt").unwrap();
        let depth = MAX_SEARCH_DEPTH - 1;

        let mut content = ContentMatches::default();
        LocalSearchBackend::search_dir_content_depth(
            &re,
            tmp.path(),
            None,
            0,
            10,
            &mut content,
            depth,
        )
        .await;
        assert!(content.matches.is_empty(), "depth + 1 must stop recursion");

        let mut names = Vec::new();
        LocalSearchBackend::search_dir_names_depth(&glob, tmp.path(), &mut names, depth).await;
        assert!(
            names.is_empty(),
            "name search depth + 1 must stop recursion"
        );

        assert!(LocalSearchBackend::skip_search_name("target", false));
        assert!(LocalSearchBackend::skip_search_name("__pycache__", true));
        assert!(!LocalSearchBackend::skip_search_name("__pycache__", false));
    }

    /// Searches the files that match `glob` below `root` for `needle`, and for names that match
    /// it. Returns the final names found by each and how many protected entries it left out.
    async fn search_both(
        root: &std::path::Path,
        glob: &str,
    ) -> Result<[(Vec<String>, Value); 2], ToolError> {
        let (backend, root) = (LocalSearchBackend::new(), root.to_str().unwrap());
        let mode = Some("files_only");
        let content = backend
            .search_content("needle", root, Some(glob), None, None, mode, None)
            .await?;
        let names = backend.search_files(glob, root, None, None).await?;
        Ok([content, names].map(|raw| {
            let parsed: Value = serde_json::from_str(&raw).unwrap();
            let mut names: Vec<String> = parsed["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|file| {
                    let path = file.as_str().or(file["path"].as_str()).unwrap();
                    let name = std::path::Path::new(path).file_name().unwrap();
                    name.to_str().unwrap().to_owned()
                })
                .collect();
            names.sort();
            (names, parsed["skipped_protected"].clone())
        }))
    }

    #[test]
    fn searches_leave_out_credentials_however_the_root_is_spelled() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        for file in [
            "auth/tokens.json",
            "credential_guard/config.rs",
            "skills/list.md",
            "my_secret.txt",
            "notes.txt",
            ".config/gcloud/key.txt",
        ] {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "needle").unwrap();
        }
        link_dir(&home.join("skills"), &home.join("credentials.json"));
        let roots = vec![home.clone(), home.join("skills").join("..")];
        #[cfg(unix)]
        let roots = {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&home, &link).unwrap();
            [roots, vec![link]].concat()
        };
        let vars = [
            ("HERMES_HOME", Some(home.as_path())),
            ("REFORMED_AGENT_HOME", None),
        ];
        crate::test_env::with_env(&vars, || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            for root in roots {
                let [content, names] = runtime.block_on(search_both(&root, "*")).unwrap();
                // `auth` and `my_secret.txt` are left out. So is the link `credentials.json`,
                // which a search by content counts as a link.
                assert_eq!((&content.1, &names.1), (&json!(2), &json!(3)), "{root:?}");
                assert_eq!(content.0, ["config.rs", "list.md", "notes.txt"], "{root:?}");
                assert_eq!(
                    names.0,
                    [
                        "config.rs",
                        "credential_guard",
                        "list.md",
                        "notes.txt",
                        "skills"
                    ],
                    "{root:?}"
                );
            }
            // An entry left out is counted whether or not its name matches.
            let rust_files = vec!["config.rs".to_owned()];
            assert_eq!(
                runtime.block_on(search_both(&home, "*.rs")).unwrap(),
                [(rust_files.clone(), json!(2)), (rust_files, json!(3))]
            );
            // The name marks a file, not a folder.
            let [content, _] = runtime
                .block_on(search_both(&home.join("credential_guard"), "*"))
                .unwrap();
            assert_eq!(content, (vec!["config.rs".to_owned()], Value::Null));
            #[cfg(unix)]
            assert_eq!(
                runtime
                    .block_on(search_both(&home.join(".config"), "*"))
                    .unwrap(),
                [(vec![], json!(1)), (vec![], json!(1))]
            );
            for (root, reason) in [
                ("auth", "Access denied"),
                ("my_secret.txt", "Access denied"),
                ("absent", "does not exist"),
            ] {
                let root = home.join(root);
                let search = LocalSearchBackend::new();
                let content = search.search_content(
                    "needle",
                    root.to_str().unwrap(),
                    None,
                    None,
                    None,
                    None,
                    None,
                );
                let content = runtime.block_on(content).unwrap_err().to_string();
                assert!(content.contains(reason), "{content}");
                let names = search.search_files("*", root.to_str().unwrap(), None, None);
                let names = runtime.block_on(names).unwrap_err().to_string();
                assert!(names.contains(reason), "{names}");
            }
        });
    }

    #[test]
    fn a_root_that_resolves_to_a_network_share_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_str().unwrap();
        let resolved_to = |real: &str| {
            let real = std::path::PathBuf::from(real);
            LocalSearchBackend::resolved_root(root, |_| Ok(real)).map(|(_, _, real, _)| real)
        };
        assert_eq!(resolved_to(root).unwrap(), tmp.path());
        let refused = resolved_to(r"\\?\UNC\server\share\")
            .unwrap_err()
            .to_string();
        let reason = format!("Access denied: '{root}' leads to a protected or network folder");
        assert!(refused.contains(&reason), "{refused}");
    }

    #[test]
    fn results_keep_a_relative_root_as_the_caller_wrote_it() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src/a.rs"), "needle").unwrap();
        crate::test_env::with_env(&[("TERMINAL_CWD", Some(tmp.path()))], || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let backend = LocalSearchBackend::new();
            for (root, file) in [
                (".", std::path::Path::new(".").join("src").join("a.rs")),
                ("src", std::path::Path::new("src").join("a.rs")),
            ] {
                let content = backend.search_content("needle", root, None, None, None, None, None);
                let content: Value =
                    serde_json::from_str(&runtime.block_on(content).unwrap()).unwrap();
                assert_eq!(content["matches"][0]["file"], json!(file), "{content}");
                let names = backend.search_files("a.rs", root, None, None);
                let names: Value = serde_json::from_str(&runtime.block_on(names).unwrap()).unwrap();
                assert_eq!(names["files"][0]["path"], json!(file), "{names}");
            }
        });
    }

    #[tokio::test]
    async fn searches_report_the_links_and_large_files_they_skip() {
        let tmp = tempfile::tempdir().unwrap();
        for (name, size) in [
            ("at.txt", MAX_SEARCH_FILE_BYTES),
            ("over.txt", MAX_SEARCH_FILE_BYTES + 1),
        ] {
            let path = tmp.path().join(name);
            std::fs::write(&path, "needle\n").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_len(size as u64).unwrap();
        }
        for link in ["shared", "node_modules"] {
            link_dir(tmp.path(), &tmp.path().join(link));
        }
        let (backend, root) = (LocalSearchBackend::new(), tmp.path().to_str().unwrap());

        for (glob, large_files) in [(None, json!(1)), (Some("at*"), Value::Null)] {
            for mode in ["content", "files_only", "count"] {
                let raw = backend
                    .search_content("needle", root, glob, None, None, Some(mode), None)
                    .await
                    .unwrap();
                let parsed: Value = serde_json::from_str(&raw).unwrap();
                assert_eq!(parsed["total"], 1, "{raw}");
                assert_eq!(parsed["skipped_links"], 1, "{raw}");
                assert_eq!(parsed["skipped_large_files"], large_files, "{raw}");
                assert_eq!(parsed["skipped_protected"], Value::Null, "{raw}");
            }
        }

        for (glob, found) in [
            ("*", vec!["at.txt", "over.txt", "shared"]),
            ("at*", vec!["at.txt"]),
        ] {
            let raw = backend.search_files(glob, root, None, None).await;
            let raw = raw.unwrap();
            let parsed: Value = serde_json::from_str(&raw).unwrap();
            let files = parsed["files"].as_array().unwrap();
            let mut names: Vec<_> = files.iter().map(|f| f["name"].as_str().unwrap()).collect();
            names.sort_unstable();
            assert_eq!(names, found, "{raw}");
            for file in files {
                let link = file["name"] == "shared";
                assert_eq!(file["is_link"].as_bool(), link.then_some(true), "{raw}");
                assert_eq!(file["is_dir"], false, "{raw}");
            }
            assert_eq!(parsed["skipped_links"], 1, "{raw}");
            assert_eq!(parsed["skipped_large_files"], Value::Null, "{raw}");
            assert_eq!(parsed["skipped_protected"], Value::Null, "{raw}");
        }
    }
}
