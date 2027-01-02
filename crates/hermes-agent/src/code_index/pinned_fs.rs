// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Pinned-directory containment helpers and bounded UTF-8 file reading for `code_index`.

use std::ffi::OsStr;
use std::io::Read as _;
use std::path::{Component, Path};

use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen};

use super::symbols::{extract_symbol_table, language_for_ext};
use super::{IndexedFile, SeenFlag, Stamp};

#[cfg(test)]
use hermes_config::pinned_dir::PinnedEntryKind;
#[cfg(test)]
use std::ffi::OsString;
#[cfg(test)]
use std::path::PathBuf;

#[cfg(test)]
use super::symbols::is_indexable_source_path;

pub(super) fn open_workspace(path: &Path) -> Option<PinnedDir> {
    PinnedDir::open_tree(path).ok().flatten()
}

/// Reopen each component from the pinned workspace, never through a replaceable parent path.
pub(super) fn in_directory<T>(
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

pub(super) fn checked_directories<'a>(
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

pub(super) fn should_skip_dir(path: &Path) -> bool {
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

pub(super) fn read_bounded_utf8_with_hint<R: std::io::Read>(
    reader: R,
    max_file_bytes: usize,
    size_hint: usize,
) -> Option<String> {
    let limit = (max_file_bytes as u64).saturating_add(1);
    let cap = size_hint.min(max_file_bytes).saturating_add(1);
    let mut buf = Vec::with_capacity(cap);
    reader.take(limit).read_to_end(&mut buf).ok()?;
    if buf.len() > max_file_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

#[cfg(test)]
pub(super) fn read_bounded_utf8<R: std::io::Read>(
    reader: R,
    max_file_bytes: usize,
) -> Option<String> {
    read_bounded_utf8_with_hint(reader, max_file_bytes, 0)
}

pub(super) fn build_indexed_file(
    path: &Path,
    content: String,
    stamp: Option<Stamp>,
) -> IndexedFile {
    let language = language_for_ext(path);
    let symbols = extract_symbol_table(language, &content);
    IndexedFile {
        language,
        symbols,
        content,
        stamp,
        seen: SeenFlag::new(),
    }
}

pub(super) fn index_file(
    path: &Path,
    root: &PinnedDir,
    max_file_bytes: usize,
) -> Option<IndexedFile> {
    let name = path.file_name()?;
    let file = in_directory(root, path.parent()?, |dir| dir.open_regular_file(name))?;
    let meta = file.metadata().ok()?;
    if meta.len() > max_file_bytes as u64 {
        return None;
    }
    let size_hint = usize::try_from(meta.len()).unwrap_or(max_file_bytes);
    let content = read_bounded_utf8_with_hint(file, max_file_bytes, size_hint)?;
    Some(build_indexed_file(path, content, Stamp::of(&meta)))
}

#[cfg(test)]
pub(super) fn with_listing_stamp(mut file: IndexedFile, stamp: Option<Stamp>) -> IndexedFile {
    file.stamp = stamp;
    file
}

#[cfg(test)]
pub(super) fn collect_source_files(
    root: &PinnedDir,
    max_files: usize,
) -> Vec<(PathBuf, Option<Stamp>)> {
    let mut out = Vec::new();
    collect_from_dir(root, &PathBuf::new(), max_files, &mut out);
    out
}

#[cfg(test)]
fn collect_from_dir(
    dir: &PinnedDir,
    rel_dir: &Path,
    max_files: usize,
    out: &mut Vec<(PathBuf, Option<Stamp>)>,
) {
    let entries = dir.list_entries_with_stats().unwrap_or_default();
    let mut subdirs = Vec::new();
    for entry in entries {
        if entry.kind == PinnedEntryKind::Directory && !should_skip_dir(Path::new(&entry.name)) {
            subdirs.push(entry.name);
        } else if entry.kind == PinnedEntryKind::RegularFile
            && is_indexable_source_path(Path::new(&entry.name))
        {
            let stamp = entry.modified.map(|modified| Stamp {
                len: entry.len,
                modified,
            });
            out.push((rel_dir.join(&entry.name), stamp));
            if out.len() >= max_files {
                return;
            }
        }
    }
    collect_child_dirs(dir, rel_dir, &subdirs, max_files, out);
}

#[cfg(test)]
pub(super) fn collect_child_dirs(
    dir: &PinnedDir,
    rel_dir: &Path,
    subdirs: &[OsString],
    max_files: usize,
    out: &mut Vec<(PathBuf, Option<Stamp>)>,
) {
    for name in subdirs {
        if let PinnedDirOpen::Opened(child) = dir.open_child_dir_checked(name) {
            collect_from_dir(&child, &rel_dir.join(name), max_files, out);
            if out.len() >= max_files {
                return;
            }
        }
    }
}
