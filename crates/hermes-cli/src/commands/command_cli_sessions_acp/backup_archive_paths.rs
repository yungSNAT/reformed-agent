// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub(in super::super) const CLI_BACKUP_HERMES_PREFIX: &str = "hermes";
pub(in super::super) const CLI_BACKUP_EXTERNAL_PREFIX: &str = "external";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArchiveScope {
    Hermes,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedArchiveMember {
    pub(super) scope: ArchiveScope,
    pub(super) rel: PathBuf,
    pub(super) normalized: PathBuf,
}

pub(in super::super) fn safe_relative_archive_path(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

pub(super) fn parse_archive_member(member: &Path) -> Option<ParsedArchiveMember> {
    let safe = safe_relative_archive_path(member)?;
    let mut components = safe.components();
    let first = components.next()?.as_os_str();
    let rel = components.as_path();
    if rel.as_os_str().is_empty() {
        return None;
    }
    if first == OsStr::new(CLI_BACKUP_EXTERNAL_PREFIX) {
        return Some(ParsedArchiveMember {
            scope: ArchiveScope::External,
            rel: rel.to_path_buf(),
            normalized: safe,
        });
    }
    let hermes_rel = if first == OsStr::new(CLI_BACKUP_HERMES_PREFIX) {
        rel.to_path_buf()
    } else {
        safe.clone()
    };
    Some(ParsedArchiveMember {
        scope: ArchiveScope::Hermes,
        rel: hermes_rel,
        normalized: safe,
    })
}

pub(super) fn declared_backup_prefix(
    declared: &Path,
    home_dir: &Path,
    home_resolved: &Path,
    hermes_resolved: &Path,
) -> Option<PathBuf> {
    let rel = declared
        .strip_prefix(home_dir)
        .or_else(|_| declared.strip_prefix(home_resolved))
        .ok()?;
    let safe_rel = safe_relative_archive_path(rel)?;
    if home_resolved.join(&safe_rel).starts_with(hermes_resolved) {
        return None;
    }
    Some(safe_rel)
}

pub(super) fn resolve_declared_external_backup_entry(
    file: &Path,
    root_resolved: &Path,
    declared_rel: &Path,
    home_resolved: &Path,
    hermes_resolved: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let file_resolved = file.canonicalize().ok()?;
    if !file_resolved.starts_with(root_resolved)
        || !file_resolved.starts_with(home_resolved)
        || file_resolved.starts_with(hermes_resolved)
    {
        return None;
    }
    if !seen.insert(file_resolved.clone()) {
        return None;
    }
    let rel_under_root = file_resolved.strip_prefix(root_resolved).ok()?;
    let mut archive_path = PathBuf::from(CLI_BACKUP_EXTERNAL_PREFIX);
    archive_path.push(declared_rel);
    if !rel_under_root.as_os_str().is_empty() {
        archive_path.push(rel_under_root);
    }
    Some((file_resolved, archive_path))
}

fn push_escaped_str(out: &mut String, text: &str) {
    for ch in text.chars() {
        if ch.is_control() || ch == '\\' || matches!(ch, '\u{2028}' | '\u{2029}') {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
}

#[cfg(unix)]
fn format_os_component(part: &OsStr, out: &mut String) {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;
    for chunk in part.as_bytes().utf8_chunks() {
        push_escaped_str(out, chunk.valid());
        for byte in chunk.invalid() {
            let _ = write!(out, "\\x{byte:02x}");
        }
    }
}

#[cfg(not(unix))]
fn format_os_component(part: &OsStr, out: &mut String) {
    push_escaped_str(out, &part.to_string_lossy());
}

pub(super) fn format_archive_path_for_display(path: &Path) -> String {
    let mut out = String::new();
    for (idx, part) in path.components().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        format_os_component(part.as_os_str(), &mut out);
    }
    out
}
