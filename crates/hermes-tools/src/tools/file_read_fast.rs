// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Fast single-read path and metadata-cached config lookup for `ReadFileHandler`
//! on the local backend: proves symlink-free clean paths in 1 `canonicalize`
//! syscall, reads the file once, slices lines without intermediate `Vec<&str>`,
//! and feeds `file_state::note_read_snapshot` directly from the same bytes.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

use hermes_core::ToolError;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::cache::{is_fresh, CachedReadSafety, EntryMeta};
use super::{
    cache, check_read_path_access_with, is_blocked_device_path,
    load_tool_output_config_without_env_side_effects, normalize_read_pagination, tail_spec,
    LocalDirLister, TailSpec, DEFAULT_MAX_READ_CHARS,
};
use crate::backends::file::fast_name_may_be_protected;
use crate::credential_guard::CredentialGuard;

const CONFIG_FILE_NAMES: [&str; 3] = ["gateway.json", "config.yaml", "cli-config.yaml"];
const FAST_PROTECTED_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".kube"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileToolConfig {
    pub(crate) max_lines: i64,
    pub(crate) hashline_edit: bool,
}

fn file_sha256(path: &Path) -> Option<[u8; 32]> {
    Some(Sha256::digest(std::fs::read(path).ok()?).into())
}

struct WatchedConfigFile {
    stamp: Option<EntryMeta>,
    fresh_hash: Option<[u8; 32]>,
}

impl WatchedConfigFile {
    fn capture(path: &Path, now: SystemTime) -> Self {
        let stamp = EntryMeta::from_path(path);
        let fresh_hash = stamp
            .as_ref()
            .filter(|m| !m.is_dir && is_fresh(m.modified, now))
            .and_then(|_| file_sha256(path));
        Self { stamp, fresh_hash }
    }

    fn matches(&self, path: &Path, now: SystemTime) -> bool {
        let cur = EntryMeta::from_path(path);
        if cur != self.stamp {
            return false;
        }
        match cur {
            Some(m) if !m.is_dir && is_fresh(m.modified, now) => {
                self.fresh_hash.is_some() && file_sha256(path) == self.fresh_hash
            }
            _ => true,
        }
    }
}

struct CachedConfig {
    home: PathBuf,
    files: [WatchedConfigFile; 3],
    config: FileToolConfig,
}

impl CachedConfig {
    fn matches(&self, home: &Path, now: SystemTime) -> bool {
        self.home == home
            && CONFIG_FILE_NAMES
                .iter()
                .zip(&self.files)
                .all(|(name, watched)| watched.matches(&home.join(name), now))
    }
}

static CONFIG_CACHE: LazyLock<Mutex<Option<Arc<CachedConfig>>>> = LazyLock::new(Mutex::default);

pub(crate) fn cached_file_tool_config(home: &Path) -> FileToolConfig {
    let now = SystemTime::now();
    let existing = CONFIG_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(cached) = existing.filter(|c| c.matches(home, now)) {
        return cached.config;
    }
    let files = CONFIG_FILE_NAMES.map(|name| WatchedConfigFile::capture(&home.join(name), now));
    let loaded = load_tool_output_config_without_env_side_effects(home);
    let config = FileToolConfig {
        max_lines: i64::try_from(loaded.tool_output.max_lines)
            .unwrap_or(i64::MAX)
            .max(1),
        hashline_edit: loaded.tools_config.hashline_edit,
    };
    let entry = Arc::new(CachedConfig {
        home: home.to_path_buf(),
        files,
        config,
    });
    *CONFIG_CACHE.lock().unwrap_or_else(PoisonError::into_inner) = Some(entry);
    config
}

pub(super) struct FallbackRead {
    pub(super) params: Value,
    pub(super) effective_path: String,
    pub(super) offset: Option<u64>,
    pub(super) limit: Option<u64>,
    pub(super) tail: Option<TailSpec>,
    pub(super) unbounded: bool,
    pub(super) extract: bool,
}

pub(super) enum LocalReadOutcome {
    Done(String),
    Fallback(Box<FallbackRead>),
}

fn clean_absolute_rest(raw: &str) -> Option<&str> {
    if !raw.is_ascii() || raw.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let rest = {
        let b = raw.as_bytes();
        if b.len() < 4 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
            return None;
        }
        if raw.contains('/') {
            return None;
        }
        &raw[3..]
    };
    #[cfg(not(windows))]
    let rest = {
        let r = raw.strip_prefix('/')?;
        if raw.contains('\\') {
            return None;
        }
        r
    };
    (!rest.is_empty()).then_some(rest)
}

fn path_segments_are_clean_and_unprotected(rest: &str) -> bool {
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let (mut prev_dot_config, mut leaf) = (false, "");
    for seg in rest.split(sep) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
        if FAST_PROTECTED_DIRS
            .iter()
            .any(|&d| seg.eq_ignore_ascii_case(d))
            || (prev_dot_config && seg.eq_ignore_ascii_case("gcloud"))
        {
            return false;
        }
        prev_dot_config = seg.eq_ignore_ascii_case(".config");
        leaf = seg;
    }
    !leaf.starts_with('.') && !fast_name_may_be_protected(leaf)
}

fn canonical_matches_raw(canonical: &Path, raw: &str) -> bool {
    #[cfg(windows)]
    {
        canonical
            .to_str()
            .map(|s| s.strip_prefix(r"\\?\").unwrap_or(s))
            .is_some_and(|s| s == raw)
    }
    #[cfg(not(windows))]
    {
        canonical.as_os_str() == raw
    }
}

/// One-syscall fast preflight for clean, symlink-free, non-protected absolute
/// local paths. Any symlink, junction, dot-segment, protected dir/file,
/// dotfile, UNC/NT path, non-ASCII path, or path overlapping a Hermes home
/// returns `None` and falls back to the full `check_read_path_access_with`.
pub(super) fn try_fast_clean_local_read_path(
    raw: &str,
    safety: &CachedReadSafety,
) -> Option<(String, PathBuf)> {
    let rest = clean_absolute_rest(raw)?;
    if !path_segments_are_clean_and_unprotected(rest) {
        return None;
    }
    let path = Path::new(raw);
    if is_blocked_device_path(path) || safety.may_contain_protected_bases(path) {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    canonical_matches_raw(&canonical, raw).then(|| (raw.to_owned(), canonical))
}

pub(super) fn execute_local_read_blocking(
    raw_path: &str,
    params: Value,
    lister: impl LocalDirLister,
) -> Result<LocalReadOutcome, ToolError> {
    let (guard, safety) = (CredentialGuard::new(), cache::cached_read_safety());
    let (effective_path, canonical) = match try_fast_clean_local_read_path(raw_path, &safety) {
        Some((eff, canon)) => (eff, Some(canon)),
        None => (
            check_read_path_access_with(raw_path, true, cfg!(windows), &guard, &safety.guard)?,
            None,
        ),
    };
    if let Some(listing) = lister(&effective_path, &guard, &safety.guard)? {
        return Ok(LocalReadOutcome::Done(listing));
    }
    let unbounded = params.get("limit").is_none();
    let (offset, limit) = normalize_read_pagination(params.get("offset"), params.get("limit"));
    let tail = tail_spec(&params, limit, unbounded);
    let extract = params.get("raw").and_then(Value::as_bool) != Some(true);
    if tail.is_some()
        || (extract && super::super::doc_extract::document_kind(&effective_path).is_some())
    {
        return Ok(LocalReadOutcome::Fallback(Box::new(FallbackRead {
            params,
            effective_path,
            offset,
            limit,
            tail,
            unbounded,
            extract,
        })));
    }
    let content = read_local_regular_sync(
        &effective_path,
        canonical,
        raw_path,
        &params,
        offset,
        limit,
        unbounded,
    )?;
    Ok(LocalReadOutcome::Done(content))
}

pub(super) fn exceeds_unbounded_read_limit(unbounded: bool, content: &str) -> bool {
    unbounded
        && content.len() > DEFAULT_MAX_READ_CHARS
        && content.chars().count() > DEFAULT_MAX_READ_CHARS
}

pub(super) fn slice_lines_with_span(
    text: &str,
    offset: Option<u64>,
    limit: Option<u64>,
    count_all_lines: bool,
) -> (String, usize, usize, usize) {
    let req_start = usize::try_from(offset.unwrap_or(0)).unwrap_or(usize::MAX);
    let req_end = limit.map_or(usize::MAX, |l| {
        usize::try_from(l).map_or(usize::MAX, |n| req_start.saturating_add(n))
    });
    let (mut out, mut total) = (String::new(), 0usize);
    for line in text.lines() {
        if total >= req_start && total < req_end {
            if total == req_start {
                out.reserve(text.len().min(32 * 1024));
            } else {
                out.push('\n');
            }
            out.push_str(line);
        }
        total += 1;
        if !count_all_lines && total >= req_end {
            break;
        }
    }
    (out, total, req_start.min(total), req_end.min(total))
}

fn slice_read_content<'a>(
    full_text: &'a str,
    offset: Option<u64>,
    limit: Option<u64>,
    need_credit: bool,
) -> (Cow<'a, str>, usize, usize, usize) {
    if offset.is_none() && limit.is_none() {
        let total = if need_credit {
            full_text.lines().count()
        } else {
            0
        };
        return (Cow::Borrowed(full_text), total, 0, total);
    }
    let (sliced, total, start, end) = slice_lines_with_span(full_text, offset, limit, need_credit);
    (Cow::Owned(sliced), total, start, end)
}

pub(super) fn read_local_regular_sync(
    effective_path: &str,
    canonical: Option<PathBuf>,
    raw_path: &str,
    params: &Value,
    offset: Option<u64>,
    limit: Option<u64>,
    unbounded: bool,
) -> Result<String, ToolError> {
    let full_text = std::fs::read_to_string(effective_path).map_err(|e| {
        ToolError::ExecutionFailed(
            hermes_core::AgentError::Io(format!("Failed to read file '{effective_path}': {e}"))
                .to_string(),
        )
    })?;
    let need_credit = crate::file_state::has_call(params);
    let (content, total, start, end) = slice_read_content(&full_text, offset, limit, need_credit);
    if exceeds_unbounded_read_limit(unbounded, &content) {
        return Err(ToolError::ExecutionFailed(format!(
            "Read safety limit exceeded for '{raw_path}'; use offset and limit to read smaller chunks"
        )));
    }
    if need_credit {
        let file = canonical.unwrap_or_else(|| {
            std::fs::canonicalize(effective_path).unwrap_or_else(|_| PathBuf::from(effective_path))
        });
        crate::file_state::note_read_snapshot(
            params,
            file,
            full_text.as_bytes(),
            total,
            start,
            end,
        );
    }
    Ok(match content {
        Cow::Borrowed(_) => full_text,
        Cow::Owned(sliced) => sliced,
    })
}
