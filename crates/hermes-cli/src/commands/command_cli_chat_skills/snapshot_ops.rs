// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bounded export and staged import of `hermes skills snapshot` archives.

#[path = "snapshot_ops/export.rs"]
mod export;
#[cfg(test)]
#[path = "snapshot_ops/tests.rs"]
mod tests;

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use crate::checklist::sanitize_display_text;
use flate2::read::GzDecoder;
use hermes_core::AgentError;
use hermes_skills::{revoked_install, revoked_repo_refusal};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use super::{normalize_install_path, read_skills_hub_lock, write_skills_hub_lock};

const MAX_SNAPSHOT_ENTRIES: usize = 2_000;
const MAX_ENTRY_BYTES: u64 = 10 * 1024 * 1024;
const MAX_TOTAL_EXTRACTED_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_STREAM_BYTES: u64 = MAX_TOTAL_EXTRACTED_BYTES + 8 * 1024 * 1024;
const MAX_SNAPSHOT_DEPTH: usize = 32;

#[derive(Default)]
struct StagedSnapshot {
    dirs: BTreeSet<PathBuf>,
    files: BTreeSet<PathBuf>,
}

#[derive(Default)]
struct StageState {
    entry_count: usize,
    total_bytes: u64,
    staged: StagedSnapshot,
}

struct BoundedReader<R> {
    inner: R,
    read_bytes: u64,
    limit: u64,
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.read_bytes = self.read_bytes.saturating_add(read as u64);
        if self.read_bytes > self.limit {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "decompressed snapshot stream exceeds maximum size ({} bytes)",
                    self.limit
                ),
            ));
        }
        Ok(read)
    }
}

// Limit the tar stream before compression, including long names, headers and padding.
struct BoundedWriter<W> {
    inner: W,
    remaining: u64,
}

impl<W: io::Write> io::Write for BoundedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.remaining {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "snapshot exceeds the import stream limit",
            ));
        }
        let written = self.inner.write(buf)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn extract_err(err: impl std::fmt::Display) -> AgentError {
    AgentError::Io(format!("Failed to extract archive: {err}"))
}

fn skills_dir_err(err: impl std::fmt::Display) -> AgentError {
    AgentError::Io(format!("Failed to create skills dir: {err}"))
}

fn is_symlink_or_reparse(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn create_private_dir(path: &Path, recursive: bool) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path)
}

fn create_private_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    opts.open(path)
}

fn open_no_follow_read(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    opts.open(path)
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((upper.starts_with("COM") || upper.starts_with("LPT"))
        && upper.len() == 4
        && upper.as_bytes()[3].is_ascii_digit())
}

pub(super) fn is_safe_segment(seg: &str) -> bool {
    let has_bad_char = seg.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
    });
    if seg.is_empty()
        || matches!(seg, "." | "..")
        || seg.ends_with(['.', ' '])
        || has_bad_char
        || is_windows_reserved_name(seg)
    {
        return false;
    }
    let mut comps = Path::new(seg).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

fn strip_skills_prefix(raw: &str, is_dir: bool) -> Result<&str, AgentError> {
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') {
        return Err(extract_err(format!("unsafe archive path {raw:?}")));
    }
    let trimmed = match raw.strip_suffix('/') {
        Some(rest) if is_dir => rest,
        Some(_) => return Err(extract_err(format!("file path ends with slash {raw:?}"))),
        None => raw,
    };
    if trimmed == "skills" {
        return Ok("");
    }
    trimmed
        .strip_prefix("skills/")
        .ok_or_else(|| extract_err(format!("archive path {raw:?} escapes skills directory")))
}

fn validate_snapshot_entry_path(
    raw_bytes: &[u8],
    is_dir: bool,
) -> Result<Option<PathBuf>, AgentError> {
    let raw = std::str::from_utf8(raw_bytes)
        .map_err(|_| extract_err("archive entry path is not valid UTF-8"))?;
    let rest = strip_skills_prefix(raw, is_dir)?;
    if rest.is_empty() {
        return if is_dir {
            Ok(None)
        } else {
            Err(extract_err("archive entry 'skills' must be a directory"))
        };
    }
    // The skills root counts as level 1. A file adds no directory level.
    let max_segments = MAX_SNAPSHOT_DEPTH - usize::from(is_dir);
    let mut rel = PathBuf::new();
    for (index, seg) in rest.split('/').enumerate() {
        if index >= max_segments {
            return Err(extract_err(format!(
                "skills directory nesting exceeds maximum depth ({MAX_SNAPSHOT_DEPTH} levels)"
            )));
        }
        if !is_safe_segment(seg) {
            return Err(extract_err(format!("unsafe archive path {raw:?}")));
        }
        rel.push(seg);
    }
    Ok(Some(rel))
}

fn ensure_real_dir_chain(
    root: &Path,
    rel: &Path,
    mut created: impl FnMut(&Path),
) -> io::Result<()> {
    let mut current = root.to_path_buf();
    for comp in rel.components() {
        current.push(comp);
        match fs::symlink_metadata(&current) {
            Ok(meta) if !is_symlink_or_reparse(&meta) && meta.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("refusing non-directory or symlink at {}", current.display()),
                ));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                create_private_dir(&current, false)?;
                created(&current);
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn check_no_symlink_components(
    root: &Path,
    rel: &Path,
    expect_dir: bool,
) -> Result<(), AgentError> {
    let mut current = root.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        current.push(comp);
        let meta = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => break,
            Err(err) => return Err(extract_err(err)),
        };
        let wrong_type = if idx + 1 == components.len() && !expect_dir {
            !meta.is_file()
        } else {
            !meta.is_dir()
        };
        if is_symlink_or_reparse(&meta) || wrong_type {
            return Err(extract_err(format!(
                "refusing unsafe destination path {}",
                current.display()
            )));
        }
    }
    Ok(())
}

/// Writes `skills_dir` to `output`; returns `None` when there is no skills directory, otherwise
/// the number of symlinks and special files left out.
pub(super) fn export_snapshot(
    skills_dir: &Path,
    output: &Path,
) -> Result<Option<usize>, AgentError> {
    let meta = match fs::symlink_metadata(skills_dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(skills_dir_err(err)),
    };
    if is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(AgentError::Io(format!(
            "Failed to archive: refusing non-directory or symlinked skills path {}",
            skills_dir.display()
        )));
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|e| AgentError::Io(format!("Failed to create archive: {e}")))?;
    if parent
        .canonicalize()?
        .starts_with(skills_dir.canonicalize()?)
    {
        return Err(AgentError::Io(
            "Failed to archive: output inside skills directory".into(),
        ));
    }
    let skipped = export::write_skills_archive(skills_dir, tmp.as_file_mut())
        .map_err(|err| AgentError::Io(format!("Failed to archive: {err}")))?;
    tmp.persist(output)
        .map_err(|err| AgentError::Io(format!("Failed to publish archive: {err}")))?;
    Ok(Some(skipped))
}

fn prepare_skills_dir(skills_dir: &Path) -> Result<bool, AgentError> {
    if let Ok(meta) = fs::symlink_metadata(skills_dir) {
        if is_symlink_or_reparse(&meta) || !meta.is_dir() {
            return Err(skills_dir_err(format!(
                "refusing non-directory or symlinked path {}",
                skills_dir.display()
            )));
        }
        return Ok(false);
    }
    create_private_dir(skills_dir, true).map_err(skills_dir_err)?;
    Ok(true)
}

fn stage_regular_file<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    stage_root: &Path,
    rel_path: PathBuf,
    state: &mut StageState,
) -> Result<(), AgentError> {
    let declared_size = entry.size();
    if declared_size > MAX_ENTRY_BYTES {
        return Err(extract_err(format!(
            "archive entry exceeds maximum size ({MAX_ENTRY_BYTES} bytes)"
        )));
    }
    let remaining_total = MAX_TOTAL_EXTRACTED_BYTES
        .checked_sub(state.total_bytes)
        .filter(|&rem| declared_size <= rem)
        .ok_or_else(|| {
            extract_err(format!(
                "archive exceeds total extracted size limit ({MAX_TOTAL_EXTRACTED_BYTES} bytes)"
            ))
        })?;
    if let Some(parent) = rel_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        ensure_real_dir_chain(stage_root, parent, |_| {}).map_err(extract_err)?;
    }
    let copy_cap = MAX_ENTRY_BYTES.min(remaining_total);
    let mut out = create_private_file(&stage_root.join(&rel_path)).map_err(extract_err)?;
    let copied = io::copy(&mut entry.take(copy_cap), &mut out).map_err(extract_err)?;
    if copied != declared_size {
        return Err(extract_err("incomplete snapshot file"));
    }
    #[cfg(unix)]
    if entry.header().mode().map_err(extract_err)? & 0o100 != 0 {
        out.set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(extract_err)?;
    }
    state.total_bytes += copied;
    state.staged.files.insert(rel_path);
    Ok(())
}

fn stage_one_entry<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    stage_root: &Path,
    state: &mut StageState,
) -> Result<(), AgentError> {
    state.entry_count += 1;
    if state.entry_count > MAX_SNAPSHOT_ENTRIES {
        return Err(extract_err(format!(
            "archive exceeds maximum entry count ({MAX_SNAPSHOT_ENTRIES})"
        )));
    }
    let entry_type = entry.header().entry_type();
    let is_dir = entry_type.is_dir();
    if !is_dir && !entry_type.is_file() {
        return Err(extract_err(format!(
            "unsupported archive entry type {:?}",
            entry_type
        )));
    }
    let Some(rel_path) = validate_snapshot_entry_path(entry.path_bytes().as_ref(), is_dir)? else {
        return Ok(());
    };
    if is_dir {
        ensure_real_dir_chain(stage_root, &rel_path, |_| {}).map_err(extract_err)?;
        state.staged.dirs.insert(rel_path);
        return Ok(());
    }
    stage_regular_file(entry, stage_root, rel_path, state)
}

fn extract_into_stage(tar_gz: File, stage_root: &Path) -> Result<StagedSnapshot, AgentError> {
    let bounded = BoundedReader {
        inner: GzDecoder::new(tar_gz),
        read_bytes: 0,
        limit: MAX_DECOMPRESSED_STREAM_BYTES,
    };
    let mut archive = tar::Archive::new(bounded);
    let mut state = StageState::default();
    for entry in archive.entries().map_err(extract_err)? {
        let mut entry = entry.map_err(extract_err)?;
        stage_one_entry(&mut entry, stage_root, &mut state)?;
    }
    // Tar ends at a zero block. Read the gzip trailer too before accepting any files.
    io::copy(&mut archive.into_inner(), &mut io::sink()).map_err(extract_err)?;
    Ok(state.staged)
}

fn verify_staged_destinations(
    skills_dir: &Path,
    staged: &StagedSnapshot,
) -> Result<(), AgentError> {
    for rel_dir in &staged.dirs {
        check_no_symlink_components(skills_dir, rel_dir, true)?;
    }
    for rel_file in &staged.files {
        check_no_symlink_components(skills_dir, rel_file, false)?;
    }
    Ok(())
}

fn snapshot_tempdir(root: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(fs::Permissions::from_mode(0o700));
    builder.prefix(prefix).tempdir_in(root)
}

fn rollback_snapshot(
    error: io::Error,
    backups: tempfile::TempDir,
    published: Vec<(PathBuf, Option<PathBuf>)>,
    created: Vec<PathBuf>,
) -> AgentError {
    let mut rollback_error = None;
    for (destination, backup) in published.into_iter().rev() {
        let restored = match backup {
            Some(path) => fs::rename(path, destination),
            None => fs::remove_file(destination),
        };
        if let Err(err) = restored {
            rollback_error.get_or_insert(err);
        }
    }
    for dir in created.into_iter().rev() {
        if let Err(err) = fs::remove_dir(dir) {
            rollback_error.get_or_insert(err);
        }
    }
    if let Some(err) = rollback_error {
        return extract_err(format!(
            "{error}. Rollback failed ({err}). Remaining originals kept at {}",
            backups.keep().display()
        ));
    }
    extract_err(error)
}

fn commit_staged_snapshot(
    stage_root: &Path,
    skills_dir: &Path,
    staged: &StagedSnapshot,
    link: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), AgentError> {
    verify_staged_destinations(skills_dir, staged)?;
    let backups =
        snapshot_tempdir(skills_dir, ".skills-snapshot-rollback-").map_err(extract_err)?;
    let mut created = Vec::new();
    let mut published = Vec::new();
    let publish = (|| -> io::Result<()> {
        let mut record_dir = |path: &Path| created.push(path.to_owned());
        for rel_dir in &staged.dirs {
            ensure_real_dir_chain(skills_dir, rel_dir, &mut record_dir)?;
        }
        for rel_file in &staged.files {
            let parent = rel_file.parent().filter(|p| !p.as_os_str().is_empty());
            if let Some(parent) = parent {
                ensure_real_dir_chain(skills_dir, parent, &mut record_dir)?;
            }
            let destination = skills_dir.join(rel_file);
            let mut moved = false;
            // Preserve the relative name so a failed rollback leaves usable backups.
            let backup = if destination.try_exists()? {
                if let Some(parent) = parent {
                    ensure_real_dir_chain(backups.path(), parent, |_| {})?;
                }
                let path = backups.path().join(rel_file);
                if link(&destination, &path).is_err() {
                    // A copy would lose the original file's identity on rollback.
                    fs::rename(&destination, &path)?;
                    moved = true;
                }
                Some(path)
            } else {
                None
            };
            let result = fs::rename(stage_root.join(rel_file), &destination);
            if moved || result.is_ok() {
                published.push((destination, backup));
            }
            result?;
        }
        Ok(())
    })();
    publish.map_err(|error| rollback_snapshot(error, backups, published, created))
}

/// Refuses an archive whose install record names a revoked repository, and keeps the local records the
/// archive does not replace, so that skills already installed stay tied to their repositories.
fn check_staged_install_record(stage_root: &Path, skills_dir: &Path) -> Result<(), AgentError> {
    if !stage_root.join(".hub").join("lock.json").is_file() {
        return Ok(());
    }
    let mut staged = read_skills_hub_lock(stage_root)?;
    for entry in &mut staged.installed {
        entry.install_path = normalize_install_path(skills_dir, &entry.install_path, &entry.name);
        if let Some(repo) = revoked_install(&entry.source, &entry.identifier, &entry.metadata) {
            return Err(AgentError::Config(format!(
                "Nothing was imported, because the archive holds the revoked skill '{}'. {}",
                sanitize_display_text(&entry.name).replace(['\n', '\t'], " "),
                revoked_repo_refusal(repo)
            )));
        }
    }
    let mut kept = read_skills_hub_lock(skills_dir)?.installed;
    kept.retain(|local| {
        // The import adds to a folder without emptying it, so a revoked skill's files can remain.
        let revoked = revoked_install(&local.source, &local.identifier, &local.metadata).is_some()
            && !matches!(skills_dir.join(&local.install_path).try_exists(), Ok(false));
        let mut imported = staged.installed.iter();
        revoked || !imported.any(|entry| entry.install_path == local.install_path)
    });
    if kept.is_empty() {
        return Ok(());
    }
    staged.installed.extend(kept);
    write_skills_hub_lock(stage_root, &staged)
}

pub(super) fn import_snapshot(skills_dir: &Path, input: &Path) -> Result<(), AgentError> {
    let tar_gz =
        File::open(input).map_err(|e| AgentError::Io(format!("Failed to open archive: {e}")))?;
    let created_root = prepare_skills_dir(skills_dir)?;
    let result = snapshot_tempdir(skills_dir, ".skills-snapshot-stage-")
        .map_err(extract_err)
        .and_then(|stage| {
            let staged = extract_into_stage(tar_gz, stage.path())?;
            check_staged_install_record(stage.path(), skills_dir)?;
            commit_staged_snapshot(stage.path(), skills_dir, &staged, |from, to| {
                fs::hard_link(from, to)
            })
        });
    if result.is_err() && created_root {
        let _ = fs::remove_dir(skills_dir);
    }
    result
}
