//! Fail-closed uninstall and filesystem deletion safety for Reformed Agent.
//!
//! Enforces positive Reformed ownership (validated `.reformed-install` marker
//! or conservative legacy home layout), protected-root refusal, upstream
//! `.hermes` subtree protection, symlink/Windows reparse-point non-traversal,
//! Unix mount-point boundary checks, and default preservation of named
//! profiles, user-created skills, session databases (`state.db*`),
//! `.reformed-install` identity and credentials. `--force` never weakens any
//! safety guard.

use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_core::AgentError;

/// Options controlling `reformed uninstall`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UninstallOptions {
    /// Confirm removal; when `false`, preview only and remove nothing.
    pub yes: bool,
    /// Accepted for CLI compatibility; never bypasses protected-path, symlink,
    /// boundary or ownership checks.
    pub force: bool,
    /// Explicit opt-in to also remove preserved user data (`profiles/`,
    /// `skills/`, `sessions/`, `state.db*`, `.reformed-install` and credential files).
    pub purge_data: bool,
}

const REFORMED_INSTALL_MARKER: &str = ".reformed-install";
const REFORMED_HOME_NAMES: &[&str] = &[".reformed-agent", ".hermes-agent-ultra"];

const FOREIGN_PROJECT_MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
];

const PRESERVED_USER_DATA_EXACT: &[&str] = &[
    REFORMED_INSTALL_MARKER,
    "profiles",
    "skills",
    "sessions",
    ".env",
    "vault.json",
    "vault.enc",
    "auth.json",
    "credentials.json",
    "lumio_token.json",
];

#[cfg(unix)]
const PROTECTED_SYSTEM_PREFIXES: &[&str] = &[
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/lib",
    "/lib64",
    "/proc",
    "/root",
    "/sbin",
    "/sys",
    "/usr",
    "/System",
    "/Library",
    "/Applications",
];

#[cfg(unix)]
const PROTECTED_EXACT_ROOTS: &[&str] = &[
    "/home", "/opt", "/run", "/srv", "/tmp", "/var", "/Users", "/Volumes",
];

fn name_matches(entry: &OsStr, expected: &str) -> bool {
    let Some(s) = entry.to_str() else {
        return false;
    };
    if cfg!(any(windows, target_os = "macos")) {
        s.eq_ignore_ascii_case(expected)
    } else {
        s == expected
    }
}

fn is_state_db_family(name: &OsStr) -> bool {
    let Some(s) = name.to_str() else {
        return false;
    };
    let lower = s.to_ascii_lowercase();
    lower == "state.db" || lower.starts_with("state.db-") || lower.starts_with("state.db.")
}

fn resolve_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

#[cfg(unix)]
fn is_protected_system_path(resolved: &Path) -> bool {
    PROTECTED_SYSTEM_PREFIXES.iter().any(|root| {
        let root_path = Path::new(root);
        let canon = resolve_path(root_path);
        resolved == root_path
            || resolved.starts_with(root_path)
            || resolved == canon
            || resolved.starts_with(&canon)
    }) || PROTECTED_EXACT_ROOTS.iter().any(|root| {
        let root_path = Path::new(root);
        resolved == root_path || resolved == resolve_path(root_path)
    })
}

#[cfg(windows)]
fn normalize_windows_path(path: &Path) -> String {
    path.to_string_lossy()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

#[cfg(windows)]
fn is_protected_system_path(resolved: &Path) -> bool {
    let norm = normalize_windows_path(resolved);
    // Reject bare drive roots (e.g. `c:`, `d:`).
    let b = norm.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return true;
    }
    let drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    let mut protected_prefixes = vec![
        format!(r"{drive}\windows"),
        format!(r"{drive}\program files"),
        format!(r"{drive}\program files (x86)"),
        format!(r"{drive}\programdata"),
    ];
    for env_key in [
        "SystemRoot",
        "WINDIR",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val
                .trim()
                .trim_end_matches(['\\', '/'])
                .replace('/', "\\")
                .to_ascii_lowercase();
            if !trimmed.is_empty() && !protected_prefixes.contains(&trimmed) {
                protected_prefixes.push(trimmed);
            }
        }
    }
    let protected_exact = [format!(r"{drive}\users"), format!(r"{drive}\temp")];
    protected_prefixes
        .iter()
        .any(|p| norm == *p || norm.starts_with(&format!(r"{p}\")))
        || protected_exact.contains(&norm)
}

fn is_preserved_entry(name: &OsStr) -> bool {
    is_state_db_family(name)
        || name.to_str().is_some_and(|s| {
            PRESERVED_USER_DATA_EXACT
                .iter()
                .any(|p| s.eq_ignore_ascii_case(p))
        })
}

fn has_valid_install_marker(home: &Path, entry_name: &OsStr) -> bool {
    if !name_matches(entry_name, REFORMED_INSTALL_MARKER) {
        return false;
    }
    let marker_path = home.join(entry_name);
    fs::symlink_metadata(&marker_path)
        .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
        .unwrap_or(false)
}

fn verify_positive_ownership(home: &Path) -> Result<(), &'static str> {
    let dir_iter = fs::read_dir(home).map_err(|_| "its contents cannot be inspected")?;
    let mut entry_count = 0usize;
    let mut has_install_marker = false;
    let mut has_gateway_pid = false;
    let mut has_config_file = false;
    let mut has_agent_state = false;

    for raw in dir_iter {
        let entry = raw.map_err(|_| "directory enumeration failed")?;
        entry_count += 1;
        let name = entry.file_name();
        if FOREIGN_PROJECT_MARKERS
            .iter()
            .any(|marker| name_matches(&name, marker))
        {
            return Err("it contains foreign project markers (ambiguous ownership)");
        }
        if has_valid_install_marker(home, &name) {
            has_install_marker = true;
        }
        if name_matches(&name, "gateway.pid") {
            has_gateway_pid = true;
        }
        if name_matches(&name, "config.yaml") || name_matches(&name, "config.toml") {
            has_config_file = true;
        }
        if is_state_db_family(&name)
            || name_matches(&name, "profiles")
            || name_matches(&name, "sessions")
            || name_matches(&name, "skills")
        {
            has_agent_state = true;
        }
    }

    if has_install_marker {
        return Ok(());
    }

    let is_named_reformed_home = home
        .file_name()
        .is_some_and(|n| REFORMED_HOME_NAMES.iter().any(|h| name_matches(n, h)));
    if is_named_reformed_home
        && (entry_count == 0 || has_gateway_pid || (has_config_file && has_agent_state))
    {
        Ok(())
    } else {
        Err("it lacks positive Reformed installation ownership markers")
    }
}

fn validate_uninstall_target(home: &Path) -> Result<bool, AgentError> {
    let refuse = |reason: &str| {
        AgentError::Config(format!(
            "Refusing to uninstall {}: {reason}. Set HERMES_HOME to this agent's own home.",
            home.display()
        ))
    };

    let user_home = hermes_config::user_home_dir();
    if !user_home.is_absolute() {
        return Err(refuse("the user's home is unknown"));
    }

    let exists = match fs::symlink_metadata(home) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(refuse("it is a symbolic link or reparse point"));
            }
            if !meta.is_dir() {
                return Err(refuse("it is not a directory"));
            }
            true
        }
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(io_err(home, e)),
    };

    let resolved = resolve_path(home);
    if resolve_path(&user_home).starts_with(&resolved) || resolved.parent().is_none() {
        return Err(refuse("it is the user's home or holds it"));
    }
    let upstream = resolve_path(&user_home.join(".hermes"));
    if resolved == upstream || resolved.starts_with(&upstream) || upstream.starts_with(&resolved) {
        return Err(refuse("it is upstream Hermes's home or within its subtree"));
    }
    if is_protected_system_path(&resolved) {
        return Err(refuse("it is a protected system directory"));
    }
    if exists {
        verify_positive_ownership(home).map_err(refuse)?;
    }
    Ok(exists)
}

fn io_err(path: &Path, e: std::io::Error) -> AgentError {
    AgentError::Io(format!("Uninstall I/O error on {}: {e}", path.display()))
}

#[cfg(target_os = "linux")]
fn is_linux_mount_point(resolved: &Path) -> bool {
    let Ok(mountinfo) = fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    let target = resolved.to_string_lossy();
    mountinfo.lines().any(|line| {
        line.split_whitespace()
            .nth(4)
            .is_some_and(|mp| mp == target.as_ref())
    })
}

/// Remove a path inside `boundary` without following symlinks, Windows reparse
/// points or Unix mount boundaries.
fn remove_entry_no_follow(
    path: &Path,
    boundary: &Path,
    #[cfg(unix)] root_dev: u64,
) -> Result<(), AgentError> {
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, e))?;
    if is_symlink_or_reparse(&meta) {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
            if (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                return fs::remove_dir(path).map_err(|e| io_err(path, e));
            }
        }
        return fs::remove_file(path).map_err(|e| io_err(path, e));
    }
    let resolved = fs::canonicalize(path).map_err(|e| io_err(path, e))?;
    if !resolved.starts_with(boundary) {
        return Err(AgentError::Config(format!(
            "Refusing to remove {}: target escapes validated installation boundary {}",
            path.display(),
            boundary.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.dev() != root_dev {
            return Err(AgentError::Config(format!(
                "Refusing to traverse mount boundary at {}",
                path.display()
            )));
        }
        #[cfg(target_os = "linux")]
        if meta.is_dir() && is_linux_mount_point(&resolved) {
            return Err(AgentError::Config(format!(
                "Refusing to traverse bind-mount boundary at {}",
                path.display()
            )));
        }
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| io_err(path, e))? {
            let child = entry.map_err(|e| io_err(path, e))?.path();
            remove_entry_no_follow(
                &child,
                boundary,
                #[cfg(unix)]
                root_dev,
            )?;
        }
        fs::remove_dir(path).map_err(|e| io_err(path, e))
    } else {
        fs::remove_file(path).map_err(|e| io_err(path, e))
    }
}

/// Safely uninstall `home` according to `options`.
pub fn uninstall_home_with_options(
    home: &Path,
    options: UninstallOptions,
) -> Result<String, AgentError> {
    let exists = validate_uninstall_target(home)?;

    if !options.yes {
        if options.purge_data {
            return Ok(format!(
                "Uninstall would remove {} and all user data (--purge-data). Re-run uninstall with --yes --purge-data to remove it.",
                home.display()
            ));
        }
        return Ok(format!(
            "Uninstall would remove {} (preserving profiles, skills, sessions and credentials unless --purge-data is passed). Re-run uninstall with --yes to remove it.",
            home.display()
        ));
    }

    if !exists {
        return Ok(format!(
            "Nothing to uninstall: {} does not exist.",
            home.display()
        ));
    }

    let boundary = fs::canonicalize(home).map_err(|e| io_err(home, e))?;
    #[cfg(unix)]
    let root_dev = {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(&boundary)
            .map_err(|e| io_err(&boundary, e))?
            .dev()
    };
    let mut preserved = Vec::new();
    for entry in fs::read_dir(&boundary).map_err(|e| io_err(&boundary, e))? {
        let entry = entry.map_err(|e| io_err(&boundary, e))?;
        let name = entry.file_name();
        if !options.purge_data && is_preserved_entry(&name) {
            preserved.push(name.to_string_lossy().into_owned());
            continue;
        }
        remove_entry_no_follow(
            &entry.path(),
            &boundary,
            #[cfg(unix)]
            root_dev,
        )?;
    }

    if preserved.is_empty() {
        fs::remove_dir(&boundary).map_err(|e| io_err(&boundary, e))?;
        Ok(format!("Removed {}", home.display()))
    } else {
        preserved.sort();
        Ok(format!(
            "Cleaned {} (preserved user data: {}; pass --purge-data to remove).",
            home.display(),
            preserved.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remove_entry_no_follow_refuses_out_of_boundary_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let boundary = fs::canonicalize(dir.path()).unwrap();
        #[cfg(unix)]
        let root_dev = {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(&boundary).unwrap().dev()
        };
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("keep.txt");
        fs::write(&outside_file, "safe").unwrap();

        let err = remove_entry_no_follow(
            &outside_file,
            &boundary,
            #[cfg(unix)]
            root_dev,
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("escapes validated installation boundary"));
        assert!(outside_file.is_file());

        let missing = dir.path().join("does-not-exist");
        let io = remove_entry_no_follow(
            &missing,
            &boundary,
            #[cfg(unix)]
            root_dev,
        )
        .unwrap_err();
        assert!(io.to_string().contains("Uninstall I/O error"));
    }
}
