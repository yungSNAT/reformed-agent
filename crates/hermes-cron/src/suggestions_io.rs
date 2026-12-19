//! Bounded, symlink-safe file I/O helpers for the suggestions store.

use std::path::Path;

use super::SuggestionError;

pub(super) const MAX_SUGGESTIONS_FILE_BYTES: u64 = 2 * 1024 * 1024;

pub(super) fn read_suggestions_bounded(path: &Path) -> Result<Option<String>, SuggestionError> {
    let Some(meta) = symlink_metadata_opt(path)? else {
        return Ok(None);
    };
    read_suggestions_entry(path, &meta, meta.file_type().is_symlink())
}

fn read_suggestions_entry(
    path: &Path,
    meta: &std::fs::Metadata,
    is_symlink: bool,
) -> Result<Option<String>, SuggestionError> {
    if is_symlink {
        return handle_symlink(path);
    }
    read_regular_bounded(path, meta).map(Some)
}

fn symlink_metadata_opt(path: &Path) -> Result<Option<std::fs::Metadata>, SuggestionError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(SuggestionError::Io(err)),
    }
}

fn handle_symlink(path: &Path) -> Result<Option<String>, SuggestionError> {
    if !path.exists() {
        return Ok(None);
    }
    Err(SuggestionError::Corrupted(format!(
        "refusing to follow symlink at {}",
        path.display()
    )))
}

fn read_regular_bounded(path: &Path, meta: &std::fs::Metadata) -> Result<String, SuggestionError> {
    ensure_regular_bounded(path, meta)?;
    let file = std::fs::File::open(path)?;
    let handle_meta = file.metadata()?;
    ensure_regular_bounded(path, &handle_meta)?;
    ensure_same_file(path, meta, &handle_meta)?;
    read_bounded_utf8(file, path, MAX_SUGGESTIONS_FILE_BYTES)
}

fn read_bounded_utf8(
    reader: impl std::io::Read,
    path: &Path,
    max_bytes: u64,
) -> Result<String, SuggestionError> {
    let cap = max_bytes.saturating_add(1);
    let mut buf = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(reader, cap), &mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(oversized_suggestions_error(path));
    }
    String::from_utf8(buf)
        .map_err(|err| SuggestionError::Corrupted(format!("suggestions store is not UTF-8: {err}")))
}

#[cfg(test)]
pub(super) fn read_suggestions_entry_for_test(
    path: &Path,
    meta: &std::fs::Metadata,
    is_symlink: bool,
) -> Result<Option<String>, SuggestionError> {
    read_suggestions_entry(path, meta, is_symlink)
}

#[cfg(test)]
pub(super) fn read_bounded_utf8_for_test(
    reader: impl std::io::Read,
    path: &Path,
    max_bytes: u64,
) -> Result<String, SuggestionError> {
    read_bounded_utf8(reader, path, max_bytes)
}

fn ensure_regular_bounded(path: &Path, meta: &std::fs::Metadata) -> Result<(), SuggestionError> {
    if !meta.is_file() {
        return Err(SuggestionError::Corrupted(format!(
            "suggestions store is not a regular file: {}",
            path.display()
        )));
    }
    if meta.len() > MAX_SUGGESTIONS_FILE_BYTES {
        return Err(oversized_suggestions_error(path));
    }
    Ok(())
}

fn oversized_suggestions_error(path: &Path) -> SuggestionError {
    SuggestionError::Corrupted(format!(
        "suggestions store exceeds {MAX_SUGGESTIONS_FILE_BYTES} bytes: {}",
        path.display()
    ))
}

#[cfg(unix)]
fn ensure_same_file(
    path: &Path,
    path_meta: &std::fs::Metadata,
    handle_meta: &std::fs::Metadata,
) -> Result<(), SuggestionError> {
    use std::os::unix::fs::MetadataExt;
    if handle_meta.dev() != path_meta.dev() || handle_meta.ino() != path_meta.ino() {
        return Err(SuggestionError::Corrupted(format!(
            "suggestions store changed during open: {}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_same_file(
    _path: &Path,
    _path_meta: &std::fs::Metadata,
    _handle_meta: &std::fs::Metadata,
) -> Result<(), SuggestionError> {
    Ok(())
}

/// Creates a new staging file, owner-only from the start on Unix: it is staged
/// in a linked target's folder, which others may be able to read.
pub(super) fn create_staged_file(path: &Path) -> Result<std::fs::File, std::io::Error> {
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(unix)]
pub(super) fn secure_dir(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
pub(super) fn secure_dir(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
pub(super) fn secure_file(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
pub(super) fn secure_file(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}
