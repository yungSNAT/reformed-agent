// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Workspace code indexing and repo-map rendering for always-on context.
//!
//! This module keeps a lightweight in-memory index of source files and
//! top-level symbols across common languages (Rust, Python, JS/TS, Go).
//! It is intentionally deterministic and bounded for prompt safety.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

mod pinned_fs;
mod scan;
mod symbols;

use pinned_fs::{checked_directories, index_file, open_workspace};
#[cfg(test)]
use pinned_fs::{
    collect_source_files, in_directory, read_bounded_utf8, should_skip_dir, with_listing_stamp,
};
#[cfg(test)]
use symbols::{extract_symbols, language_for_ext, MAX_IDENTIFIER_LEN};
use symbols::{
    find_content_references, is_indexable_source_path, looks_like_identifier, symbol_emoji,
    SymbolTable,
};

const DEFAULT_MAX_INDEXED_FILES: usize = 4_000;
const DEFAULT_MAX_FILE_BYTES: usize = 512 * 1024;
const DEFAULT_REFRESH_INTERVAL_SECS: u64 = 20;
const DEFAULT_REPO_MAP_MAX_FILES: usize = 32;
const DEFAULT_REPO_MAP_MAX_SYMBOLS: usize = 160;

/// A single indexed symbol occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolInfo {
    pub name: String,
    pub kind: String,
    pub line: usize,
}

/// Reference match result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceHit {
    pub path: PathBuf,
    pub line: usize,
    pub snippet: String,
}

#[derive(Debug, Default)]
struct SeenFlag(AtomicBool);

impl Clone for SeenFlag {
    fn clone(&self) -> Self {
        Self(AtomicBool::new(false))
    }
}

impl SeenFlag {
    fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    fn mark_once(&self) -> bool {
        !self.0.swap(true, Ordering::Relaxed)
    }

    fn take(&mut self) -> bool {
        std::mem::replace(self.0.get_mut(), false)
    }
}

#[derive(Debug, Clone)]
struct IndexedFile {
    language: &'static str,
    symbols: SymbolTable,
    content: String,
    /// The file's stamp when it was read; `None` when unknown, so it is read again.
    stamp: Option<Stamp>,
    seen: SeenFlag,
}

/// A file's size and modification time. A refresh keeps a file whose stamp is unchanged
/// instead of reading it again, so an edit or permission change that keeps both shows only
/// once either changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Option<Self> {
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

/// Code index configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeIndexConfig {
    pub enabled: bool,
    pub max_indexed_files: usize,
    pub max_file_bytes: usize,
    pub refresh_interval: Duration,
    pub repo_map_max_files: usize,
    pub repo_map_max_symbols: usize,
}

impl Default for CodeIndexConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_indexed_files: DEFAULT_MAX_INDEXED_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            refresh_interval: Duration::from_secs(DEFAULT_REFRESH_INTERVAL_SECS),
            repo_map_max_files: DEFAULT_REPO_MAP_MAX_FILES,
            repo_map_max_symbols: DEFAULT_REPO_MAP_MAX_SYMBOLS,
        }
    }
}

impl CodeIndexConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(raw) = std::env::var("HERMES_CODE_INDEX_ENABLED") {
            let off = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            );
            cfg.enabled = !off;
        }
        if let Some(v) = env_number::<usize>("HERMES_CODE_INDEX_MAX_FILES") {
            cfg.max_indexed_files = v.max(1);
        }
        if let Some(v) = env_number::<usize>("HERMES_CODE_INDEX_MAX_FILE_BYTES") {
            cfg.max_file_bytes = v.max(4 * 1024);
        }
        if let Some(v) = env_number::<u64>("HERMES_CODE_INDEX_REFRESH_SECS") {
            cfg.refresh_interval = Duration::from_secs(v.max(1));
        }
        if let Some(v) = env_number::<usize>("HERMES_REPO_MAP_MAX_FILES") {
            cfg.repo_map_max_files = v.max(1);
        }
        if let Some(v) = env_number::<usize>("HERMES_REPO_MAP_MAX_SYMBOLS") {
            cfg.repo_map_max_symbols = v.max(8);
        }
        cfg
    }
}

fn env_number<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key).ok()?.trim().parse().ok()
}

/// Summary stats from a refresh pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexStats {
    pub files_scanned: usize,
    pub files_indexed: usize,
    pub symbols_indexed: usize,
    /// Files read in this pass: new or changed since the last. The rest were kept.
    pub files_read: usize,
}

/// In-memory workspace index.
#[derive(Debug, Clone)]
pub struct CodeIndex {
    workspace_root: PathBuf,
    canonical_root: PathBuf,
    config: CodeIndexConfig,
    files: HashMap<PathBuf, IndexedFile>,
    last_refresh: Option<Instant>,
    last_stats: IndexStats,
}

impl CodeIndex {
    pub fn new(workspace_root: impl Into<PathBuf>, config: CodeIndexConfig) -> Self {
        let workspace_root = workspace_root.into();
        // Resolve configured aliases once. A later swap must not change the scope of a refresh.
        let canonical_root =
            fs::canonicalize(&workspace_root).unwrap_or_else(|_| workspace_root.clone());
        Self {
            workspace_root,
            canonical_root,
            config,
            files: HashMap::new(),
            last_refresh: None,
            last_stats: IndexStats::default(),
        }
    }

    pub fn default_for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        Self::new(workspace_root, CodeIndexConfig::from_env())
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// What the last full refresh did.
    pub fn last_stats(&self) -> &IndexStats {
        &self.last_stats
    }

    /// Whether `other` indexes the same folder with the same settings, so either can stand in
    /// for the other.
    pub(crate) fn same_scope(&self, other: &Self) -> bool {
        self.workspace_root == other.workspace_root
            && self.canonical_root == other.canonical_root
            && self.config == other.config
    }

    /// Makes the next [`Self::ensure_fresh`] refresh, however recent the last refresh.
    pub(crate) fn expire(&mut self) {
        self.last_refresh = None;
    }

    pub fn ensure_fresh(&mut self) -> IndexStats {
        if !self.config.enabled {
            return IndexStats::default();
        }
        let needs_refresh = self
            .last_refresh
            .map(|last| last.elapsed() >= self.config.refresh_interval)
            .unwrap_or(true);
        if needs_refresh {
            return self.refresh_full();
        }
        IndexStats::default()
    }

    pub fn refresh_full(&mut self) -> IndexStats {
        if !self.config.enabled {
            return IndexStats::default();
        }
        let Some(root) = open_workspace(&self.canonical_root) else {
            self.files.clear();
            self.last_refresh = Some(Instant::now());
            self.last_stats = IndexStats::default();
            return IndexStats::default();
        };
        let outcome = scan::scan_workspace(
            root,
            &self.files,
            self.config.max_indexed_files,
            self.config.max_file_bytes,
        );
        self.files.retain(|_, file| file.seen.take());
        if !outcome.new_files.is_empty() {
            self.files.reserve(outcome.new_files.len());
            for (rel, indexed) in outcome.new_files {
                self.files.insert(rel, indexed);
            }
        }
        self.last_refresh = Some(Instant::now());
        self.last_stats = outcome.stats.clone();
        outcome.stats
    }

    pub fn refresh_paths<I>(&mut self, paths: I)
    where
        I: IntoIterator<Item = PathBuf>,
    {
        if !self.config.enabled {
            return;
        }
        let Some(root) = open_workspace(&self.canonical_root) else {
            self.files.clear();
            return;
        };
        for path in paths {
            if !is_indexable_source_path(&path) {
                continue;
            }
            let Some(relative) = self.workspace_relative(&path) else {
                continue;
            };
            if let Some(indexed) = index_file(&relative, &root, self.config.max_file_bytes) {
                self.files.insert(relative.into_owned(), indexed);
            } else {
                self.files.remove(relative.as_ref());
            }
        }
        self.last_refresh = Some(Instant::now());
    }

    fn workspace_relative<'a>(&self, path: &'a Path) -> Option<Cow<'a, Path>> {
        let mut relative = if path.is_absolute() {
            path.strip_prefix(&self.workspace_root)
                .or_else(|_| path.strip_prefix(&self.canonical_root))
                .ok()?
        } else {
            path
        };
        while let Ok(stripped) = relative.strip_prefix(".") {
            relative = stripped;
        }
        if !relative.components().any(|c| c == Component::ParentDir) {
            return Some(Cow::Borrowed(relative));
        }
        // A parent step can undo only a directory we successfully opened.
        let root = open_workspace(&self.canonical_root)?;
        let dirs = checked_directories(&root, relative.parent()?)?;
        let mut key: PathBuf = dirs.into_iter().map(|(name, _)| name).collect();
        key.push(relative.file_name()?);
        Some(Cow::Owned(key))
    }

    pub fn list_file_symbols(&self, file_path: &Path, limit: usize) -> Vec<SymbolInfo> {
        self.workspace_relative(file_path)
            .and_then(|path| self.files.get(path.as_ref()))
            .map(|f| f.symbols.to_symbol_infos(limit))
            .unwrap_or_default()
    }

    pub fn find_references(&self, symbol: &str, limit: usize) -> Vec<ReferenceHit> {
        let sym = symbol.trim();
        if limit == 0 || !looks_like_identifier(sym) {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(limit.min(64));
        let mut paths: Vec<&Path> = self.files.keys().map(PathBuf::as_path).collect();
        paths.sort_unstable();
        for rel in paths {
            let file = &self.files[rel];
            let remaining = limit - out.len();
            find_content_references(&file.content, sym, remaining, |line, text| {
                out.push(ReferenceHit {
                    path: join_workspace_path(&self.workspace_root, rel),
                    line,
                    snippet: truncate(text.trim(), 180),
                });
            });
            if out.len() >= limit {
                return out;
            }
        }
        out
    }

    pub fn render_repo_map(
        &mut self,
        max_files: Option<usize>,
        max_symbols: Option<usize>,
    ) -> String {
        if !self.config.enabled {
            return String::new();
        }
        let _ = self.ensure_fresh();

        let file_limit = max_files.unwrap_or(self.config.repo_map_max_files).max(1);
        let symbol_limit = max_symbols
            .unwrap_or(self.config.repo_map_max_symbols)
            .max(8);
        let top_paths = self.top_sorted_paths(file_limit);
        let rows = self.collect_repo_map_rows(&top_paths, symbol_limit);
        if rows.is_empty() {
            return String::new();
        }
        format_repo_map(&rows)
    }

    fn top_sorted_paths(&self, file_limit: usize) -> Vec<&Path> {
        let mut paths: Vec<&Path> = self.files.keys().map(PathBuf::as_path).collect();
        if paths.len() > file_limit {
            paths.select_nth_unstable(file_limit - 1);
            paths.truncate(file_limit);
        }
        paths.sort_unstable();
        paths
    }

    fn collect_repo_map_rows<'a>(
        &'a self,
        paths: &[&'a Path],
        symbol_limit: usize,
    ) -> BTreeMap<String, (&'a IndexedFile, usize)> {
        let mut symbol_budget_left = symbol_limit;
        let mut rows = BTreeMap::new();
        for &rel in paths {
            let file = &self.files[rel];
            if symbol_budget_left == 0 {
                break;
            }
            let take = file.symbols.len().min(symbol_budget_left).min(14);
            symbol_budget_left = symbol_budget_left.saturating_sub(take);
            rows.insert(
                format!("{} ({})", rel.to_string_lossy(), file.language),
                (file, take),
            );
        }
        rows
    }
}

fn join_workspace_path(root: &Path, rel: &Path) -> PathBuf {
    let mut full = PathBuf::with_capacity(root.as_os_str().len() + rel.as_os_str().len() + 1);
    full.push(root);
    full.push(rel);
    full
}

fn format_repo_map(rows: &BTreeMap<String, (&IndexedFile, usize)>) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("## Repository Map (always-on code index)\n");
    for (file_label, &(file, take)) in rows {
        let _ = writeln!(out, "- {file_label}");
        for (name, kind, line) in file.symbols.iter().take(take) {
            let _ = writeln!(out, "  - {} {name} (line {line})", symbol_emoji(kind));
        }
    }
    truncate_in_place(out, 7_500)
}

fn truncate(input: &str, max_chars: usize) -> String {
    let Some((cut, _)) = input.char_indices().nth(max_chars) else {
        return input.to_string();
    };
    let mut out = String::with_capacity(cut + 3);
    out.push_str(&input[..cut]);
    out.push_str("...");
    out
}

fn truncate_in_place(input: String, max_chars: usize) -> String {
    let Some((cut, _)) = input.char_indices().nth(max_chars) else {
        return input;
    };
    let mut out = String::with_capacity(cut + 3);
    out.push_str(&input[..cut]);
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests;

#[cfg(test)]
mod parity_tests;
