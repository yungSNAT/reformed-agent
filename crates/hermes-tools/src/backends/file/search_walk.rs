// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Compact synchronous directory traversal (with parallel top-level subtree
//! fan-out) and zero-allocation entry filtering for [`super::LocalSearchBackend`].

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::json;

use crate::credential_guard::CredentialGuard;
use crate::tools::file::cache::CachedReadSafety;
use crate::tools::file::is_protected_dir;

use super::{
    map_parallel_ordered, CandidateFile, NameMatches, Skipped, MAX_SEARCH_DEPTH,
    MAX_SEARCH_FILE_BYTES,
};

const FAST_PROTECTED_EXACT: &[&str] = &[
    "credentials",
    "credentials.json",
    "secrets",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "secret_key",
    "service-account",
    "service_account.json",
    "service-account.json",
    "gcloud-service-key.json",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_dsa",
];

const FAST_PROTECTED_EXTS: &[&str] = &["env", "pem", "key", "p12", "pfx", "jks", "keystore", "pub"];

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Fast zero-allocation ASCII pre-check for `CredentialGuard::is_protected_file`.
pub(crate) fn fast_name_may_be_protected(name: &str) -> bool {
    if !name.is_ascii()
        || FAST_PROTECTED_EXACT
            .iter()
            .any(|&p| name.eq_ignore_ascii_case(p))
    {
        return true;
    }
    if let Some((_, ext)) = name.rsplit_once('.') {
        if !ext.is_empty()
            && FAST_PROTECTED_EXTS
                .iter()
                .any(|&p| ext.eq_ignore_ascii_case(p))
        {
            return true;
        }
    }
    let bytes = name.as_bytes();
    contains_ascii_ci(bytes, b"credential")
        || contains_ascii_ci(bytes, b"secret")
        || contains_ascii_ci(bytes, b"private_key")
}

pub(super) struct EntryFilter<'a> {
    guard: &'a CredentialGuard,
    safety: &'a hermes_config::file_safety::ReadSafetyGuard,
    root_clean: bool,
    check_safety: bool,
}

impl<'a> EntryFilter<'a> {
    pub(super) fn new(
        guard: &'a CredentialGuard,
        cached: &'a CachedReadSafety,
        real_root: &Path,
    ) -> Self {
        Self {
            guard,
            safety: &cached.guard,
            root_clean: !is_protected_dir(real_root, guard),
            check_safety: cached.may_contain_protected_bases(real_root),
        }
    }

    pub(super) fn allowed(
        &self,
        real_dir: &Path,
        file_name: &OsStr,
        name: &str,
        is_dir: bool,
        parent_is_dot_config: bool,
    ) -> bool {
        let needs_guard = !self.root_clean
            || (parent_is_dot_config && name.eq_ignore_ascii_case("gcloud"))
            || (!is_dir && fast_name_may_be_protected(name));
        if !needs_guard && !self.check_safety {
            return true;
        }
        let real = real_dir.join(file_name);
        let protected = if is_dir {
            is_protected_dir(&real, self.guard)
        } else {
            self.guard.is_protected_file(&real)
        };
        !protected && !self.safety.is_resolved_entry_blocked(&real, is_dir)
    }
}

/// Compact 40-byte entry extracted from `DirEntry` before sorting so Windows
/// `WIN32_FIND_DATAW` (~600 B/entry) is never buffered across a whole directory.
pub(super) struct SortedEntry {
    pub(super) file_name: OsString,
    pub(super) unlinked_is_dir: Option<bool>,
    pub(super) file_len: u64,
}

pub(super) fn is_dot_config_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(".config"))
}

pub(super) fn read_sorted_entries(
    dir: &Path,
    skip_pycache: bool,
    read_file_len: bool,
) -> Vec<SortedEntry> {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries = Vec::with_capacity(16);
    for entry in read_dir.flatten() {
        let file_name = entry.file_name();
        let name = file_name.to_str().unwrap_or("");
        if name.starts_with('.')
            || name == "node_modules"
            || name == "target"
            || (skip_pycache && name == "__pycache__")
        {
            continue;
        }
        let unlinked_is_dir = entry
            .file_type()
            .ok()
            .and_then(|ft| (!ft.is_symlink()).then(|| ft.is_dir()));
        let file_len = if read_file_len && unlinked_is_dir == Some(false) {
            entry.metadata().map_or(0, |m| m.len())
        } else {
            0
        };
        entries.push(SortedEntry {
            file_name,
            unlinked_is_dir,
            file_len,
        });
    }
    entries.sort_unstable_by(|a, b| a.file_name.cmp(&b.file_name));
    entries
}

pub(super) fn scan_content_dir_level(
    dir: &Path,
    real: &Path,
    file_glob: Option<&Regex>,
    filter: &EntryFilter<'_>,
    candidates: &mut Vec<CandidateFile>,
    subdirs: &mut Vec<(PathBuf, PathBuf)>,
    skipped: &mut Skipped,
) {
    let parent_dot_config = is_dot_config_dir(real);
    for entry in read_sorted_entries(real, true, true) {
        let name = entry.file_name.to_str().unwrap_or("");
        let Some(is_dir) = entry.unlinked_is_dir else {
            skipped.links += 1;
            continue;
        };
        if !filter.allowed(real, &entry.file_name, name, is_dir, parent_dot_config) {
            skipped.protected += 1;
            continue;
        }
        if is_dir {
            subdirs.push((dir.join(&entry.file_name), real.join(&entry.file_name)));
        } else if file_glob.is_none_or(|glob| glob.is_match(name)) {
            if entry.file_len > MAX_SEARCH_FILE_BYTES as u64 {
                skipped.large_files += 1;
            } else {
                candidates.push(CandidateFile {
                    display: dir.join(&entry.file_name),
                    real: real.join(&entry.file_name),
                });
            }
        }
    }
}

pub(super) fn walk_content_dir(
    dir: &Path,
    real: &Path,
    file_glob: Option<&Regex>,
    filter: &EntryFilter<'_>,
    depth: u32,
    candidates: &mut Vec<CandidateFile>,
    skipped: &mut Skipped,
) {
    if depth >= MAX_SEARCH_DEPTH {
        return;
    }
    let mut subdirs = Vec::new();
    scan_content_dir_level(
        dir,
        real,
        file_glob,
        filter,
        candidates,
        &mut subdirs,
        skipped,
    );
    for (sub_dir, sub_real) in subdirs {
        walk_content_dir(
            &sub_dir,
            &sub_real,
            file_glob,
            filter,
            depth + 1,
            candidates,
            skipped,
        );
    }
}

fn scan_name_dir_level(
    pattern: &Regex,
    dir: &Path,
    real: &Path,
    filter: &EntryFilter<'_>,
    found: &mut NameMatches,
    subdirs: &mut Vec<(PathBuf, PathBuf)>,
) {
    let parent_dot_config = is_dot_config_dir(real);
    for entry in read_sorted_entries(real, false, false) {
        let name = entry.file_name.to_str().unwrap_or("");
        let is_dir = entry.unlinked_is_dir.unwrap_or(false);
        if entry.unlinked_is_dir.is_none() {
            found.skipped.links += 1;
        }
        if !filter.allowed(real, &entry.file_name, name, is_dir, parent_dot_config) {
            found.skipped.protected += 1;
            continue;
        }
        if pattern.is_match(name) {
            let path = dir.join(&entry.file_name);
            let mut file = json!({
                "path": path.display().to_string(),
                "name": name,
                "is_dir": is_dir,
            });
            if entry.unlinked_is_dir.is_none() {
                file["is_link"] = json!(true);
            }
            found.files.push(file);
        }
        if is_dir {
            subdirs.push((dir.join(&entry.file_name), real.join(&entry.file_name)));
        }
    }
}

fn walk_name_dir(
    pattern: &Regex,
    dir: &Path,
    real: &Path,
    filter: &EntryFilter<'_>,
    found: &mut NameMatches,
    depth: u32,
) {
    if depth >= MAX_SEARCH_DEPTH {
        return;
    }
    let mut subdirs = Vec::new();
    scan_name_dir_level(pattern, dir, real, filter, found, &mut subdirs);
    for (sub_dir, sub_real) in subdirs {
        walk_name_dir(pattern, &sub_dir, &sub_real, filter, found, depth + 1);
    }
}

pub(super) fn search_names_sync(
    pattern: &Regex,
    dir: &Path,
    real: &Path,
    filter: &EntryFilter<'_>,
    found: &mut NameMatches,
    start_depth: u32,
) {
    if start_depth >= MAX_SEARCH_DEPTH {
        return;
    }
    let mut subdirs = Vec::new();
    scan_name_dir_level(pattern, dir, real, filter, found, &mut subdirs);
    if subdirs.len() < 2 || start_depth + 1 >= MAX_SEARCH_DEPTH {
        for (sub_dir, sub_real) in subdirs {
            walk_name_dir(pattern, &sub_dir, &sub_real, filter, found, start_depth + 1);
        }
        return;
    }
    for sub in map_parallel_ordered(&subdirs, |(sub_dir, sub_real)| {
        let mut local = NameMatches::default();
        walk_name_dir(
            pattern,
            sub_dir,
            sub_real,
            filter,
            &mut local,
            start_depth + 1,
        );
        local
    }) {
        found.files.extend(sub.files);
        found.skipped.merge(sub.skipped);
    }
}
