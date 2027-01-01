// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Local file search backend (`search_content` and `search_files`):
//! single `spawn_blocking` sync walk, cached read-safety guard, zero-alloc
//! fast entry filtering, sound whole-file prefilter, and bounded parallel scan.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::ToolError;
use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};

use crate::credential_guard::CredentialGuard;
use crate::tools::file::cache::{cached_read_safety, CachedReadSafety};
use crate::tools::file::{check_search_root, SearchBackend};

#[path = "search_scan.rs"]
mod scan;
#[path = "search_walk.rs"]
mod walk;

pub(crate) use walk::fast_name_may_be_protected;
use walk::EntryFilter;

pub(super) const MAX_SEARCH_DEPTH: u32 = 12;
pub(super) const MAX_SEARCH_FILE_BYTES: usize = 8 << 20;
const MAX_WORKERS: usize = 8;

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

/// What a content search collects as it walks the tree.
#[derive(Default)]
pub(super) struct ContentMatches {
    pub(super) matches: Vec<Value>,
    pub(super) files: Vec<String>,
    pub(super) count_all: bool,
    pub(super) counts: BTreeMap<String, usize>,
    pub(super) skipped: Skipped,
}

/// What a name search collects as it walks the tree.
#[derive(Default)]
pub(super) struct NameMatches {
    pub(super) files: Vec<Value>,
    pub(super) skipped: Skipped,
}

/// The entries a search did not look into.
#[derive(Default, Clone, Copy)]
pub(super) struct Skipped {
    pub(super) links: usize,
    pub(super) large_files: usize,
    pub(super) protected: usize,
}

impl Skipped {
    pub(super) fn merge(&mut self, other: Self) {
        self.links += other.links;
        self.large_files += other.large_files;
        self.protected += other.protected;
    }
}

pub(super) struct CandidateFile {
    pub(super) display: PathBuf,
    pub(super) real: PathBuf,
}

pub(super) struct FileHit {
    pub(super) file: String,
    pub(super) lines: Vec<(usize, String)>,
    pub(super) count: usize,
}

impl ContentMatches {
    pub(super) fn merge_hit(&mut self, hit: FileHit, fetch_limit: usize) {
        let room = fetch_limit.saturating_sub(self.matches.len());
        for (line, content) in hit.lines.into_iter().take(room) {
            self.matches.push(json!({
                "file": hit.file,
                "line": line,
                "content": content,
            }));
        }
        if !self.counts.contains_key(&hit.file) {
            self.files.push(hit.file.clone());
        }
        *self.counts.entry(hit.file).or_default() += hit.count;
    }
}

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

fn format_content_result(
    found: ContentMatches,
    output_mode: &str,
    pattern: &str,
    offset: usize,
    max: usize,
) -> String {
    let skipped = found.skipped;
    let result = match output_mode {
        "files_only" => {
            let total = found.files.len();
            let page: Vec<String> = found.files.into_iter().skip(offset).take(max).collect();
            json!({ "files": page, "total": total, "pattern": pattern })
        }
        "count" => {
            let total_count: usize = found.counts.values().sum();
            json!({ "counts": found.counts, "total": total_count, "pattern": pattern })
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
    with_skipped(result, &skipped)
}

pub(super) fn worker_count(work_items: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(2, MAX_WORKERS)
        .min(work_items)
}

/// Maps `items` across bounded worker threads via `std::thread::scope` with
/// per-worker reusable state and returns results in deterministic index order.
pub(super) fn map_parallel_ordered_with<T: Sync, S, R: Send>(
    items: &[T],
    init: impl Fn() -> S + Sync,
    f: impl Fn(&mut S, &T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let threads = worker_count(items.len());
    let mut parts: Vec<(usize, R)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (next, init, f) = (&next, &init, &f);
                scope.spawn(move || {
                    let (mut state, mut out) = (init(), Vec::new());
                    loop {
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        if idx >= items.len() {
                            break;
                        }
                        out.push((idx, f(&mut state, &items[idx])));
                    }
                    out
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    parts.sort_unstable_by_key(|(idx, _)| *idx);
    parts.into_iter().map(|(_, r)| r).collect()
}

/// Maps `items` across bounded worker threads via `std::thread::scope` and
/// returns results in deterministic input index order.
pub(super) fn map_parallel_ordered<T: Sync, R: Send>(
    items: &[T],
    f: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    map_parallel_ordered_with(items, || (), |_, item| f(item))
}

/// Builds a sound whole-file prefilter regex that never false-negatives on
/// any line matched by `re` (including `^`/`$` anchors on LF and CRLF files).
pub(super) fn build_prefilter(pattern: &str, re: &Regex) -> Option<Regex> {
    if pattern.contains("\\A")
        || pattern.contains("\\z")
        || pattern.contains("(?-m")
        || pattern.contains("(?-R")
    {
        return None;
    }
    if !pattern.contains('^') && !pattern.contains('$') {
        return Some(re.clone());
    }
    RegexBuilder::new(pattern)
        .multi_line(true)
        .crlf(true)
        .build()
        .ok()
}

pub(super) type GuardedRoot = (CredentialGuard, Arc<CachedReadSafety>, PathBuf);

impl LocalSearchBackend {
    pub(super) fn resolved_root(
        path: &str,
        resolve: impl FnOnce(PathBuf) -> std::io::Result<PathBuf>,
    ) -> Result<GuardedRoot, ToolError> {
        let guard = CredentialGuard::new();
        let cached = cached_read_safety();
        let root = check_search_root(Path::new(path), &guard, &cached.guard)?;
        let real = resolve(root)
            .map_err(|_| ToolError::ExecutionFailed(format!("Path '{path}' does not exist")))?;
        if cached.guard.is_resolved_entry_blocked(&real, true) {
            return Err(ToolError::ExecutionFailed(format!(
                "Access denied: '{path}' leads to a protected or network folder"
            )));
        }
        Ok((guard, cached, real))
    }

    pub(super) fn compile_glob(pattern: &str) -> Result<Regex, regex::Error> {
        let re_pattern = pattern
            .replace('.', "\\.")
            .replace('*', ".*")
            .replace('?', ".");
        Regex::new(&format!("^{}$", re_pattern))
    }

    #[cfg(test)]
    pub(super) async fn search_dir_content_depth(
        re: &Regex,
        dir: &Path,
        file_glob: Option<&Regex>,
        context: usize,
        fetch_limit: usize,
        found: &mut ContentMatches,
        depth: u32,
    ) {
        let (re, dir, glob, count_all) = (
            re.clone(),
            dir.to_path_buf(),
            file_glob.cloned(),
            found.count_all,
        );
        let res = tokio::task::spawn_blocking(move || {
            let (guard, cached) = (CredentialGuard::new(), cached_read_safety());
            let real = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            let filter = EntryFilter::new(&guard, &cached, &real);
            let prefilter = build_prefilter(re.as_str(), &re);
            let mut out = ContentMatches {
                count_all,
                ..ContentMatches::default()
            };
            let query = scan::SearchQuery {
                re: &re,
                prefilter: prefilter.as_ref(),
                file_glob: glob.as_ref(),
                context,
                fetch_limit,
                filter: &filter,
            };
            scan::search_content_sync(&query, &dir, &real, &mut out, depth);
            out
        })
        .await
        .expect("search test blocking task");
        *found = res;
    }

    #[cfg(test)]
    pub(super) async fn search_dir_names_depth(
        pattern: &Regex,
        dir: &Path,
        results: &mut Vec<Value>,
        depth: u32,
    ) {
        let (pattern, dir) = (pattern.clone(), dir.to_path_buf());
        let files = tokio::task::spawn_blocking(move || {
            let (guard, cached) = (CredentialGuard::new(), cached_read_safety());
            let real = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            let filter = EntryFilter::new(&guard, &cached, &real);
            let mut found = NameMatches::default();
            walk::search_names_sync(&pattern, &dir, &real, &filter, &mut found, depth);
            found.files
        })
        .await
        .expect("search names test blocking task");
        results.extend(files);
    }
}

fn execute_content_search_blocking(
    re: &Regex,
    prefilter: Option<&Regex>,
    path: &str,
    glob_res: Option<Result<Regex, regex::Error>>,
    context: usize,
    fetch_limit: usize,
    count_all: bool,
) -> Result<ContentMatches, ToolError> {
    let (guard, cached, real) = LocalSearchBackend::resolved_root(path, std::fs::canonicalize)?;
    let mut found = ContentMatches {
        count_all,
        ..ContentMatches::default()
    };
    let glob = match glob_res {
        Some(Ok(g)) => Some(g),
        Some(Err(_)) => return Ok(found),
        None => None,
    };
    let filter = EntryFilter::new(&guard, &cached, &real);
    let query = scan::SearchQuery {
        re,
        prefilter,
        file_glob: glob.as_ref(),
        context,
        fetch_limit,
        filter: &filter,
    };
    scan::search_content_sync(&query, Path::new(path), &real, &mut found, 0);
    Ok(found)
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
        let prefilter = build_prefilter(pattern, &re);
        let glob_res = file_glob.map(Self::compile_glob);
        let (max, offset, context) = (
            max_results.unwrap_or(50),
            offset.unwrap_or(0),
            context.unwrap_or(0),
        );
        let output_mode = output_mode.unwrap_or("content");
        let extra = usize::from(context > 0) * 200;
        let fetch_limit = max.saturating_add(offset).saturating_add(extra);
        let (path_owned, count_all) = (path.to_owned(), output_mode == "count");
        let found = tokio::task::spawn_blocking(move || {
            execute_content_search_blocking(
                &re,
                prefilter.as_ref(),
                &path_owned,
                glob_res,
                context,
                fetch_limit,
                count_all,
            )
        })
        .await
        .expect("search content blocking task")?;
        Ok(format_content_result(
            found,
            output_mode,
            pattern,
            offset,
            max,
        ))
    }

    async fn search_files(
        &self,
        pattern: &str,
        path: &str,
        max_results: Option<usize>,
        offset: Option<usize>,
    ) -> Result<String, ToolError> {
        let (glob_res, path_owned) = (Self::compile_glob(pattern), path.to_owned());
        let found = tokio::task::spawn_blocking(move || -> Result<NameMatches, ToolError> {
            let (guard, cached, real) = Self::resolved_root(&path_owned, std::fs::canonicalize)?;
            let mut found = NameMatches::default();
            if let Ok(glob) = glob_res {
                let filter = EntryFilter::new(&guard, &cached, &real);
                walk::search_names_sync(
                    &glob,
                    Path::new(&path_owned),
                    &real,
                    &filter,
                    &mut found,
                    0,
                );
            }
            Ok(found)
        })
        .await
        .expect("search content blocking task")?;

        let (max, offset) = (max_results.unwrap_or(50), offset.unwrap_or(0));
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

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
