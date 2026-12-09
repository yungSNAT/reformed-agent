//! Fail-closed uninstall and filesystem deletion safety for Reformed Agent.
//!
//! Enforces positive Reformed ownership, protected-root refusal, symlink and
//! Windows reparse-point non-traversal, installation-boundary containment, and
//! default preservation of named profiles, user-created skills, session
//! databases and credentials. `--force` never weakens any safety guard.

use std::ffi::OsStr;
use std::fs;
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
    /// `skills/`, `sessions/`, `state.db*` and credential files).
    pub purge_data: bool,
}

const REFORMED_HOME_NAMES: &[&str] = &[".reformed-agent", ".hermes-agent-ultra"];

const REFORMED_OWNERSHIP_MARKERS: &[&str] = &[
    ".reformed-install",
    "config.yaml",
    "config.toml",
    "state.db",
    "gateway.pid",
    "sessions",
    "profiles",
    "skills",
    "memories",
    "cron",
    "logs",
    "cache",
];

const FOREIGN_PROJECT_MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
];

const PRESERVED_USER_DATA: &[&str] = &[
    "profiles",
    "skills",
    "sessions",
    "state.db",
    "state.db-wal",
    "state.db-shm",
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
fn is_protected_system_path(resolved: &Path) -> bool {
    let norm = resolved
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    let protected_prefixes = [
        r"c:\windows",
        r"c:\program files",
        r"c:\program files (x86)",
        r"c:\programdata",
    ];
    let protected_exact = [r"c:\users", r"c:\temp"];
    protected_prefixes
        .iter()
        .any(|p| norm == *p || norm.starts_with(&format!(r"{p}\")))
        || protected_exact.iter().any(|p| norm == *p)
}

fn is_preserved_entry(name: &OsStr) -> bool {
    name.to_str().is_some_and(|s| {
        PRESERVED_USER_DATA
            .iter()
            .any(|p| s.eq_ignore_ascii_case(p))
    })
}

fn verify_positive_ownership(home: &Path) -> Result<(), &'static str> {
    let entries: Vec<String> = fs::read_dir(home)
        .map_err(|_| "its contents cannot be inspected")?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();

    if entries
        .iter()
        .any(|name| FOREIGN_PROJECT_MARKERS.contains(&name.as_str()))
    {
        return Err("it contains foreign project markers (ambiguous ownership)");
    }

    let has_reformed_marker = entries
        .iter()
        .any(|name| REFORMED_OWNERSHIP_MARKERS.contains(&name.as_str()));
    let is_named_reformed_home = home
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|n| REFORMED_HOME_NAMES.contains(&n));

    if has_reformed_marker || (is_named_reformed_home && entries.is_empty()) {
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
        Err(_) => false,
    };

    let resolved = resolve_path(home);
    if resolve_path(&user_home).starts_with(&resolved) || resolved.parent().is_none() {
        return Err(refuse("it is the user's home or holds it"));
    }
    if resolve_path(&user_home.join(".hermes")).starts_with(&resolved) {
        return Err(refuse("it is upstream Hermes's home or holds it"));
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

/// Remove a path inside `boundary` without ever following symlinks or
/// Windows reparse points.
fn remove_entry_no_follow(path: &Path, boundary: &Path) -> Result<(), AgentError> {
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
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| io_err(path, e))? {
            let child = entry.map_err(|e| io_err(path, e))?.path();
            remove_entry_no_follow(&child, boundary)?;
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
    let mut preserved = Vec::new();
    for entry in fs::read_dir(home).map_err(|e| io_err(home, e))? {
        let entry = entry.map_err(|e| io_err(home, e))?;
        let name = entry.file_name();
        if !options.purge_data && is_preserved_entry(&name) {
            preserved.push(name.to_string_lossy().into_owned());
            continue;
        }
        remove_entry_no_follow(&entry.path(), &boundary)?;
    }

    if preserved.is_empty() {
        fs::remove_dir(home).map_err(|e| io_err(home, e))?;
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
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("keep.txt");
        fs::write(&outside_file, "safe").unwrap();

        let err = remove_entry_no_follow(&outside_file, &boundary).unwrap_err();
        assert!(err
            .to_string()
            .contains("escapes validated installation boundary"));
        assert!(outside_file.is_file());

        let missing = dir.path().join("does-not-exist");
        let io = remove_entry_no_follow(&missing, &boundary).unwrap_err();
        assert!(io.to_string().contains("Uninstall I/O error"));
    }
}
