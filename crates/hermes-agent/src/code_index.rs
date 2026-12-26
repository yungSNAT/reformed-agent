// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Workspace code indexing and repo-map rendering for always-on context.
//!
//! This module keeps a lightweight in-memory index of source files and
//! top-level symbols across common languages (Rust, Python, JS/TS, Go).
//! It is intentionally deterministic and bounded for prompt safety.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen, PinnedEntryKind};

mod symbols;

#[cfg(test)]
use symbols::MAX_IDENTIFIER_LEN;
use symbols::{
    contains_identifier, extract_symbols, is_indexable_source_path, language_for_ext,
    looks_like_identifier, symbol_emoji,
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

#[derive(Debug, Clone)]
struct IndexedFile {
    language: String,
    symbols: Vec<SymbolInfo>,
    lines: Vec<String>,
    /// The file's stamp when it was read; `None` when unknown, so it is read again.
    stamp: Option<Stamp>,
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
        if let Some(v) = env_usize("HERMES_CODE_INDEX_MAX_FILES") {
            cfg.max_indexed_files = v.max(1);
        }
        if let Some(v) = env_usize("HERMES_CODE_INDEX_MAX_FILE_BYTES") {
            cfg.max_file_bytes = v.max(4 * 1024);
        }
        if let Some(v) = env_u64("HERMES_CODE_INDEX_REFRESH_SECS") {
            cfg.refresh_interval = Duration::from_secs(v.max(1));
        }
        if let Some(v) = env_usize("HERMES_REPO_MAP_MAX_FILES") {
            cfg.repo_map_max_files = v.max(1);
        }
        if let Some(v) = env_usize("HERMES_REPO_MAP_MAX_SYMBOLS") {
            cfg.repo_map_max_symbols = v.max(8);
        }
        cfg
    }
}

fn env_usize(key: &str) -> Option<usize> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
}

fn env_u64(key: &str) -> Option<u64> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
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
        let mut stats = IndexStats::default();
        let Some(root) = open_workspace(&self.canonical_root) else {
            self.files.clear();
            self.last_refresh = Some(Instant::now());
            self.last_stats = stats.clone();
            return stats;
        };
        let candidates = collect_source_files(&root, self.config.max_indexed_files);
        stats.files_scanned = candidates.len();

        let mut previous = std::mem::take(&mut self.files);
        let mut next_files = HashMap::new();
        for (path, stamp) in candidates {
            let abs = self.workspace_root.join(&path);
            let kept = previous
                .remove(&abs)
                .filter(|file| stamp.is_some() && file.stamp == stamp);
            let indexed = match kept {
                Some(file) => file,
                None => {
                    stats.files_read += 1;
                    let Some(file) = index_file(&path, &root, self.config.max_file_bytes) else {
                        continue;
                    };
                    // The listing's stamp, taken before the read: a change after it shows as
                    // a new stamp in the next listing, so the file is read again.
                    with_listing_stamp(file, stamp)
                }
            };
            stats.files_indexed += 1;
            stats.symbols_indexed += indexed.symbols.len();
            next_files.insert(abs, indexed);
        }

        self.files = next_files;
        self.last_refresh = Some(Instant::now());
        self.last_stats = stats.clone();
        stats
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
            let abs = self.workspace_root.join(&relative);
            if let Some(indexed) = index_file(&relative, &root, self.config.max_file_bytes) {
                self.files.insert(abs, indexed);
            } else {
                self.files.remove(&abs);
            }
        }
        self.last_refresh = Some(Instant::now());
    }

    fn workspace_relative<'a>(&self, path: &'a Path) -> Option<Cow<'a, Path>> {
        let relative = if path.is_absolute() {
            path.strip_prefix(&self.workspace_root)
                .or_else(|_| path.strip_prefix(&self.canonical_root))
                .ok()?
        } else {
            path
        };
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
            .and_then(|path| self.files.get(&self.workspace_root.join(path)))
            .map(|f| f.symbols.iter().take(limit).cloned().collect())
            .unwrap_or_default()
    }

    pub fn find_references(&self, symbol: &str, limit: usize) -> Vec<ReferenceHit> {
        let sym = symbol.trim();
        if !looks_like_identifier(sym) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut paths: Vec<&PathBuf> = self.files.keys().collect();
        paths.sort();
        for path in paths {
            let file = &self.files[path];
            for (idx, line) in file.lines.iter().enumerate() {
                if contains_identifier(line, sym) {
                    out.push(ReferenceHit {
                        path: path.clone(),
                        line: idx + 1,
                        snippet: truncate(line.trim(), 180),
                    });
                    if out.len() >= limit {
                        return out;
                    }
                }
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
        let mut symbol_budget_left = symbol_limit;
        let mut rows = BTreeMap::<String, Vec<SymbolInfo>>::new();

        let mut paths: Vec<PathBuf> = self.files.keys().cloned().collect();
        paths.sort();
        for abs in paths.into_iter().take(file_limit) {
            let rel = abs
                .strip_prefix(&self.workspace_root)
                .unwrap_or(&abs)
                .to_string_lossy()
                .to_string();
            let file = &self.files[&abs];
            if symbol_budget_left == 0 {
                break;
            }
            let take = file.symbols.len().min(symbol_budget_left).min(14);
            symbol_budget_left = symbol_budget_left.saturating_sub(take);
            let symbols = file.symbols.iter().take(take).cloned().collect::<Vec<_>>();
            rows.insert(format!("{rel} ({})", file.language), symbols);
        }

        if rows.is_empty() {
            return String::new();
        }

        let mut out = String::from("## Repository Map (always-on code index)\n");
        for (file, symbols) in rows {
            out.push_str(&format!("- {file}\n"));
            if symbols.is_empty() {
                continue;
            }
            for sym in symbols {
                out.push_str(&format!(
                    "  - {} {} (line {})\n",
                    symbol_emoji(&sym.kind),
                    sym.name,
                    sym.line
                ));
            }
        }
        truncate(&out, 7_500)
    }
}

fn open_workspace(path: &Path) -> Option<PinnedDir> {
    PinnedDir::open_tree(path).ok().flatten()
}

/// Reopen each component from the pinned workspace, never through a replaceable parent path.
fn in_directory<T>(
    root: &PinnedDir,
    relative: &Path,
    read: impl FnOnce(&PinnedDir) -> std::io::Result<T>,
) -> Option<T> {
    let dirs = checked_directories(root, relative)?;
    // The root answers only for the empty path, never in place of another directory.
    let dir = dirs
        .last()
        .map(|(_, dir)| dir)
        .or_else(|| relative.as_os_str().is_empty().then_some(root))?;
    read(dir).ok()
}

fn checked_directories<'a>(
    root: &PinnedDir,
    relative: &'a Path,
) -> Option<Vec<(&'a OsStr, PinnedDir)>> {
    let mut dirs = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => {
                let parent = dirs.last().map_or(root, |(_, dir)| dir);
                let PinnedDirOpen::Opened(dir) = parent.open_child_dir_checked(name) else {
                    return None;
                };
                dirs.push((name, dir));
            }
            Component::ParentDir => {
                dirs.pop()?;
            }
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    Some(dirs)
}

/// Up to `max_files` source files under `root`, each with its stamp from the directory listing
/// (on Windows, without a further system call).
fn collect_source_files(root: &PinnedDir, max_files: usize) -> Vec<(PathBuf, Option<Stamp>)> {
    let mut out = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(dir) = stack.pop() {
        let Some(entries) = in_directory(root, &dir, PinnedDir::list_entries_with_stats) else {
            continue;
        };
        for entry in entries {
            let path = dir.join(entry.name);
            if entry.kind == PinnedEntryKind::Directory && !should_skip_dir(&path) {
                stack.push(path);
            } else if entry.kind == PinnedEntryKind::RegularFile && is_indexable_source_path(&path)
            {
                let stamp = entry.modified.map(|modified| Stamp {
                    len: entry.len,
                    modified,
                });
                out.push((path, stamp));
                if out.len() >= max_files {
                    return out;
                }
            }
        }
    }
    out
}

fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | ".venv"
            | "venv"
            | ".next"
            | ".cache"
            | "dist"
            | "build"
            | "__pycache__"
    )
}

fn with_listing_stamp(mut file: IndexedFile, stamp: Option<Stamp>) -> IndexedFile {
    file.stamp = stamp;
    file
}

fn read_bounded_utf8<R: std::io::Read>(reader: R, max_file_bytes: usize) -> Option<String> {
    use std::io::Read as _;

    let limit = (max_file_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    reader.take(limit).read_to_end(&mut buf).ok()?;
    if buf.len() > max_file_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn index_file(path: &Path, root: &PinnedDir, max_file_bytes: usize) -> Option<IndexedFile> {
    let name = path.file_name()?;
    let file = in_directory(root, path.parent()?, |dir| dir.open_regular_file(name))?;
    let meta = file.metadata().ok()?;
    if meta.len() > max_file_bytes as u64 {
        return None;
    }
    let content = read_bounded_utf8(file, max_file_bytes)?;
    let language = language_for_ext(path).to_string();
    let symbols = extract_symbols(path, &content);
    let lines = content.lines().map(str::to_string).collect::<Vec<_>>();
    Some(IndexedFile {
        language,
        symbols,
        lines,
        stamp: Stamp::of(&meta),
    })
}

fn truncate(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    let mut out = input.chars().take(max_chars).collect::<String>();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests;
