//! Canonical workspace boundary binding for ACP sessions.
//!
//! Binds each ACP session to a validated canonical workspace root and rejects
//! relative traversal, symlink escapes, cross-session path leaks, control or
//! NUL bytes, and unsafe device or remote UNC namespaces.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Structural reason a raw path was rejected before filesystem access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum PathRejection {
    /// Path input is empty or whitespace-only.
    Empty,
    /// Path input contains non-UTF-8 data that cannot be safely inspected.
    InvalidEncoding,
    /// Path input contains an ASCII or Unicode control character (including NUL).
    ControlCharacter,
    /// Path uses a Windows NT/device namespace or remote UNC share prefix.
    UnsafeNamespace,
    /// Path contains a parent-directory (`..`) traversal segment.
    ParentTraversal,
    /// Path uses a drive-relative form (`C:foo`) or Windows alternate data stream.
    InvalidPlatformForm,
}

impl fmt::Display for PathRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = match self {
            Self::Empty => "path must not be empty",
            Self::InvalidEncoding => "path is not valid UTF-8",
            Self::ControlCharacter => "path contains disallowed control characters",
            Self::UnsafeNamespace => "path uses a disallowed device or remote UNC namespace",
            Self::ParentTraversal => "path contains disallowed parent traversal ('..')",
            Self::InvalidPlatformForm => "path uses a disallowed drive-relative or stream form",
        };
        f.write_str(detail)
    }
}

/// Failure returned when binding or resolving a path against a session workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum WorkspaceBoundaryError {
    /// Session identifier is empty, padded, or contains control characters.
    InvalidSessionId,
    /// Raw path failed syntactic or platform safety checks before I/O.
    InvalidPath { path: String, reason: PathRejection },
    /// Workspace root resolved to a non-directory entry.
    NotADirectory { path: String },
    /// Path resolved outside the bound canonical workspace root.
    OutsideWorkspace { path: String },
    /// Symlink or junction resolved outside the bound canonical workspace root,
    /// or was a dangling symlink whose destination could not be confined.
    SymlinkEscape { path: String },
    /// Operation attempted to use a workspace boundary owned by another session.
    CrossSessionAccess {
        expected_session: String,
        actual_session: String,
    },
    /// Session does not currently have a validated canonical workspace binding.
    UnboundSession { session_id: String, reason: String },
    /// Filesystem probe or root canonicalization failed while validating a path.
    IoFailure { path: String, reason: String },
}

impl fmt::Display for WorkspaceBoundaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId => write!(f, "invalid ACP session identifier"),
            Self::InvalidPath { path, reason } => write!(f, "{reason}: {path:?}"),
            Self::NotADirectory { path } => {
                write!(f, "workspace root is not a directory: {path}")
            }
            Self::OutsideWorkspace { path } => {
                write!(f, "path escapes the session workspace boundary: {path}")
            }
            Self::SymlinkEscape { path } => write!(
                f,
                "symlink target escapes the session workspace boundary: {path}"
            ),
            Self::CrossSessionAccess {
                expected_session,
                actual_session,
            } => write!(
                f,
                "cross-session workspace access denied (bound to '{expected_session}', requested by '{actual_session}')"
            ),
            Self::UnboundSession { session_id, reason } => write!(
                f,
                "session '{session_id}' has no valid workspace binding: {reason}"
            ),
            Self::IoFailure { path, reason } => {
                write!(f, "failed to validate workspace path '{path}': {reason}")
            }
        }
    }
}

impl std::error::Error for WorkspaceBoundaryError {}

/// Validated canonical workspace root bound to one ACP session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceBoundary {
    session_id: String,
    root: PathBuf,
}

impl WorkspaceBoundary {
    /// Bind `session_id` to the canonical directory resolved from `cwd`.
    pub fn bind(
        session_id: impl Into<String>,
        cwd: impl AsRef<Path>,
    ) -> Result<Self, WorkspaceBoundaryError> {
        let session_id = validate_session_id(session_id.into())?;
        let raw = path_as_checked_str(cwd.as_ref(), cfg!(windows))?;
        let canonical = fs::canonicalize(raw).map_err(|err| WorkspaceBoundaryError::IoFailure {
            path: raw.to_string(),
            reason: err.to_string(),
        })?;
        if !canonical.is_dir() {
            return Err(WorkspaceBoundaryError::NotADirectory {
                path: raw.to_string(),
            });
        }
        Ok(Self {
            session_id,
            root: canonical,
        })
    }

    /// Reconstruct a boundary from an already-validated canonical root directory.
    pub(crate) fn from_canonical_root(session_id: String, root: PathBuf) -> Self {
        Self { session_id, root }
    }

    /// Session identifier that owns this workspace boundary.
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Canonical filesystem path of the bound workspace root.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Consume the boundary and return the canonical root `PathBuf`.
    #[must_use]
    pub fn into_root(self) -> PathBuf {
        self.root
    }

    /// Verify that `session_id` owns this boundary and resolve `target` inside it.
    pub fn validate_for_session(
        &self,
        session_id: &str,
        target: impl AsRef<Path>,
    ) -> Result<PathBuf, WorkspaceBoundaryError> {
        if self.session_id != session_id {
            return Err(WorkspaceBoundaryError::CrossSessionAccess {
                expected_session: self.session_id.clone(),
                actual_session: session_id.to_string(),
            });
        }
        self.resolve_path(target)
    }

    /// Resolve `target` (relative or absolute) and confirm it stays inside `self.root`.
    pub fn resolve_path(
        &self,
        target: impl AsRef<Path>,
    ) -> Result<PathBuf, WorkspaceBoundaryError> {
        let raw = path_as_checked_str(target.as_ref(), cfg!(windows))?;
        let (candidate, lexically_within) = build_candidate_path(&self.root, raw);
        if lexically_within {
            verify_symlink_hops_within_root(&candidate, &self.root, raw)?;
        }
        resolve_confined_candidate(&candidate, &self.root, raw, lexically_within)
    }
}

/// Validate a raw path string without touching the filesystem.
pub(crate) fn validate_raw_path_str(
    raw: &str,
    windows: bool,
) -> Result<(), WorkspaceBoundaryError> {
    if raw.trim().is_empty() {
        return Err(invalid_path(raw, PathRejection::Empty));
    }
    if raw.chars().any(char::is_control) {
        return Err(invalid_path(raw, PathRejection::ControlCharacter));
    }
    if is_unsafe_namespace_for(raw, windows) {
        return Err(invalid_path(raw, PathRejection::UnsafeNamespace));
    }
    validate_path_components(raw, windows)
}

fn invalid_path(raw: &str, reason: PathRejection) -> WorkspaceBoundaryError {
    WorkspaceBoundaryError::InvalidPath {
        path: raw.to_string(),
        reason,
    }
}

fn validate_session_id(session_id: String) -> Result<String, WorkspaceBoundaryError> {
    if session_id.is_empty()
        || session_id.trim() != session_id
        || session_id.chars().any(char::is_control)
    {
        return Err(WorkspaceBoundaryError::InvalidSessionId);
    }
    Ok(session_id)
}

fn path_as_checked_str(path: &Path, windows: bool) -> Result<&str, WorkspaceBoundaryError> {
    let raw = path
        .to_str()
        .ok_or_else(|| invalid_path("<non-utf8>", PathRejection::InvalidEncoding))?;
    validate_raw_path_str(raw, windows)?;
    Ok(raw)
}

fn validate_path_components(raw: &str, windows: bool) -> Result<(), WorkspaceBoundaryError> {
    if windows {
        return validate_windows_path_components(raw);
    }
    for component in Path::new(raw).components() {
        if matches!(component, Component::ParentDir) {
            return Err(invalid_path(raw, PathRejection::ParentTraversal));
        }
    }
    Ok(())
}

fn validate_windows_path_components(raw: &str) -> Result<(), WorkspaceBoundaryError> {
    if has_drive_relative_prefix(raw) {
        return Err(invalid_path(raw, PathRejection::InvalidPlatformForm));
    }
    let slash = raw.replace('/', "\\");
    let rest = strip_windows_verbatim_prefix(&slash);
    let body = if is_drive_rooted(rest) {
        &rest[2..]
    } else {
        rest
    };
    for segment in body.split('\\') {
        if segment == ".." {
            return Err(invalid_path(raw, PathRejection::ParentTraversal));
        }
        if segment.contains(':') {
            return Err(invalid_path(raw, PathRejection::InvalidPlatformForm));
        }
    }
    Ok(())
}

fn has_drive_relative_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes.get(2), Some(b'\\' | b'/'))
}

fn strip_windows_verbatim_prefix(slash: &str) -> &str {
    match slash.strip_prefix("\\\\?\\") {
        Some(rest) if is_drive_rooted(rest) => rest,
        _ => slash,
    }
}

pub(crate) fn is_unsafe_namespace_for(raw: &str, windows: bool) -> bool {
    let slash = raw.replace('/', "\\");
    let lower = slash.to_ascii_lowercase();
    if lower.starts_with("\\??\\")
        || lower.starts_with("\\\\.\\")
        || lower.starts_with("\\device\\")
        || lower.starts_with("\\global??\\")
    {
        return true;
    }
    if let Some(rest) = slash.strip_prefix("\\\\?\\") {
        return !is_drive_rooted(rest);
    }
    raw.starts_with("\\\\") || (windows && slash.starts_with("\\\\"))
}

fn is_drive_rooted(rest: &str) -> bool {
    matches!(
        rest.as_bytes(),
        [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic()
    )
}

fn build_candidate_path(root: &Path, raw: &str) -> (PathBuf, bool) {
    let target_path = Path::new(raw);
    let is_rooted = target_path
        .components()
        .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir));
    if !is_rooted {
        let mut joined = root.to_path_buf();
        for component in target_path.components() {
            if let Component::Normal(seg) = component {
                joined.push(seg);
            }
        }
        return (joined, true);
    }
    let candidate = PathBuf::from(raw);
    let within = path_is_within_root_for(&candidate, root, cfg!(windows));
    (candidate, within)
}

fn verify_symlink_hops_within_root(
    candidate: &Path,
    root: &Path,
    raw: &str,
) -> Result<(), WorkspaceBoundaryError> {
    let relative = strip_root_prefix(candidate, root);
    let mut cur = root.to_path_buf();
    for component in relative.components() {
        cur.push(component.as_os_str());
        if fs::symlink_metadata(&cur).is_ok_and(|meta| meta.file_type().is_symlink()) {
            let real =
                fs::canonicalize(&cur).map_err(|_| WorkspaceBoundaryError::SymlinkEscape {
                    path: raw.to_string(),
                })?;
            if !path_is_within_root_for(&real, root, cfg!(windows)) {
                return Err(WorkspaceBoundaryError::SymlinkEscape {
                    path: raw.to_string(),
                });
            }
        }
    }
    Ok(())
}

fn strip_root_prefix(candidate: &Path, root: &Path) -> PathBuf {
    if let Ok(rel) = candidate.strip_prefix(root) {
        return rel.to_path_buf();
    }
    let root_count = root.components().count();
    candidate.components().skip(root_count).collect()
}

fn resolve_confined_candidate(
    candidate: &Path,
    root: &Path,
    raw: &str,
    lexically_within: bool,
) -> Result<PathBuf, WorkspaceBoundaryError> {
    let mut probe = candidate.to_path_buf();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        match fs::symlink_metadata(&probe) {
            Ok(meta) => {
                return finish_resolved_probe(
                    &probe,
                    meta.file_type().is_symlink(),
                    tail,
                    root,
                    raw,
                    lexically_within,
                );
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                pop_or_outside(&mut probe, &mut tail, raw)?;
            }
            Err(err) => {
                return Err(classify_probe_io_error(raw, lexically_within, err));
            }
        }
    }
}

fn pop_or_outside(
    probe: &mut PathBuf,
    tail: &mut Vec<OsString>,
    raw: &str,
) -> Result<(), WorkspaceBoundaryError> {
    let Some(name) = probe.file_name().map(OsString::from) else {
        return Err(WorkspaceBoundaryError::OutsideWorkspace {
            path: raw.to_string(),
        });
    };
    tail.push(name);
    let _ = probe.pop();
    Ok(())
}

fn finish_resolved_probe(
    probe: &Path,
    is_symlink: bool,
    tail: Vec<OsString>,
    root: &Path,
    raw: &str,
    lexically_within: bool,
) -> Result<PathBuf, WorkspaceBoundaryError> {
    let canonical = fs::canonicalize(probe)
        .map_err(|err| map_probe_canonicalize_error(is_symlink, raw, lexically_within, err))?;
    if !path_is_within_root_for(&canonical, root, cfg!(windows)) {
        return Err(if is_symlink || lexically_within {
            WorkspaceBoundaryError::SymlinkEscape {
                path: raw.to_string(),
            }
        } else {
            WorkspaceBoundaryError::OutsideWorkspace {
                path: raw.to_string(),
            }
        });
    }
    append_tail_if_dir(canonical, tail, raw)
}

fn append_tail_if_dir(
    mut canonical: PathBuf,
    tail: Vec<OsString>,
    raw: &str,
) -> Result<PathBuf, WorkspaceBoundaryError> {
    if tail.is_empty() {
        return Ok(canonical);
    }
    if !canonical.is_dir() {
        return Err(WorkspaceBoundaryError::IoFailure {
            path: raw.to_string(),
            reason: "ancestor path is not a directory".to_string(),
        });
    }
    for segment in tail.into_iter().rev() {
        canonical.push(segment);
    }
    Ok(canonical)
}

fn map_probe_canonicalize_error(
    is_symlink: bool,
    raw: &str,
    lexically_within: bool,
    err: io::Error,
) -> WorkspaceBoundaryError {
    if is_symlink {
        WorkspaceBoundaryError::SymlinkEscape {
            path: raw.to_string(),
        }
    } else {
        classify_probe_io_error(raw, lexically_within, err)
    }
}

fn classify_probe_io_error(
    raw: &str,
    lexically_within: bool,
    err: io::Error,
) -> WorkspaceBoundaryError {
    if !lexically_within {
        return WorkspaceBoundaryError::OutsideWorkspace {
            path: raw.to_string(),
        };
    }
    WorkspaceBoundaryError::IoFailure {
        path: raw.to_string(),
        reason: err.to_string(),
    }
}

pub(crate) fn path_is_within_root_for(candidate: &Path, root: &Path, windows: bool) -> bool {
    if !windows {
        return candidate.starts_with(root);
    }
    let cand_parts = windows_compare_components(candidate);
    let root_parts = windows_compare_components(root);
    !root_parts.is_empty() && cand_parts.starts_with(&root_parts)
}

fn windows_compare_components(path: &Path) -> Vec<String> {
    let slash = path.to_string_lossy().replace('/', "\\");
    strip_windows_verbatim_prefix(&slash)
        .split('\\')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .map(str::to_ascii_lowercase)
        .collect()
}

#[cfg(test)]
#[path = "session_workspace_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "session_manager_scope_tests.rs"]
mod session_manager_scope_tests;
