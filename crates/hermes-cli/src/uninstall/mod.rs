//! Fail-closed uninstall and filesystem deletion safety for Reformed Agent.
//!
//! Enforces substantive Reformed ownership (validated `.reformed-install`
//! marker or conservative legacy home layout), protected-root & ancestor
//! refusal, upstream `.hermes` subtree protection, symlink/Windows
//! reparse-point non-traversal, fail-closed root + nested Unix mount-point
//! verification (for both directories and regular-file bind mounts), bounded
//! preflight tree scanning (including on dry-run), and default preservation of
//! named profiles, user-created skills, `state.db*` databases, `.reformed-install`
//! identity and credentials. `--force` never weakens any safety guard.
//!
//! Concurrency assumption: CLI uninstall assumes a single-user local home
//! without hostile same-UID concurrent filesystem swaps during execution.
//! Preflight scanning, root `(dev, ino)` revalidation before deletion, exclusive
//! non-following marker creation and non-following entry removal defend against
//! static symlinks, Windows junctions, mount/bind-mount points and boundary escapes.

#[cfg(any(target_os = "linux", test))]
mod mounts;
mod safety;

#[cfg(any(target_os = "linux", test))]
use std::collections::HashSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use hermes_core::AgentError;

use safety::{
    io_err, is_preserved_entry, is_protected_system_path, is_symlink_or_reparse, name_matches,
    preflight_scan_tree, resolve_target_or_raw, strip_trailing_curdir, verify_entry_boundary,
    FOREIGN_PROJECT_MARKERS, MAX_RECURSION_DEPTH, REFORMED_HOME_NAMES, REFORMED_INSTALL_CONTENT,
    REFORMED_INSTALL_MARKER,
};

#[cfg(unix)]
use safety::{
    protected_unix_exact_paths, protected_unix_prefix_paths, shares_inode_with_protected_prefix,
};

#[cfg(target_os = "linux")]
use safety::{backing_path_aliases_protected, load_linux_mount_entries, path_is_linux_mount};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnershipKind {
    ExplicitMarker,
    LegacyHome,
}

fn validate_install_marker_file(path: &Path) -> Result<(), &'static str> {
    let meta = fs::symlink_metadata(path).map_err(|_| "invalid .reformed-install marker")?;
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(".reformed-install marker must be a regular non-symlink file");
    }
    let text = fs::read_to_string(path).map_err(|_| "unreadable .reformed-install marker")?;
    let valid = text
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case("reformed-agent"));
    if valid {
        Ok(())
    } else {
        Err(".reformed-install marker has unrecognised content")
    }
}

fn is_regular_non_empty_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !is_symlink_or_reparse(&m) && m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn is_valid_gateway_pid_file(path: &Path) -> bool {
    if !is_regular_non_empty_file(path) {
        return false;
    }
    fs::read_to_string(path)
        .map(|s| s.trim().parse::<u32>().is_ok_and(|pid| pid > 0))
        .unwrap_or(false)
}

fn verify_positive_ownership(home: &Path) -> Result<OwnershipKind, &'static str> {
    let dir_iter = fs::read_dir(home).map_err(|_| "its contents cannot be inspected")?;
    let mut entry_count = 0usize;
    let mut saw_install_marker: Option<std::ffi::OsString> = None;
    let mut has_valid_gateway_pid = false;
    let mut has_regular_config = false;
    let mut has_regular_state_db = false;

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
        if name_matches(&name, REFORMED_INSTALL_MARKER) {
            saw_install_marker = Some(name);
            continue;
        }
        let child = entry.path();
        if name_matches(&name, "gateway.pid") && is_valid_gateway_pid_file(&child) {
            has_valid_gateway_pid = true;
        }
        if (name_matches(&name, "config.yaml") || name_matches(&name, "config.toml"))
            && is_regular_non_empty_file(&child)
        {
            has_regular_config = true;
        }
        if name_matches(&name, "state.db") && is_regular_non_empty_file(&child) {
            has_regular_state_db = true;
        }
    }

    // If `.reformed-install` is present, it MUST be valid; never fall back to weaker heuristics.
    if let Some(marker_name) = saw_install_marker {
        validate_install_marker_file(&home.join(marker_name))?;
        return Ok(OwnershipKind::ExplicitMarker);
    }

    let is_named_reformed_home = home
        .file_name()
        .is_some_and(|n| REFORMED_HOME_NAMES.iter().any(|h| name_matches(n, h)));
    if is_named_reformed_home
        && (entry_count == 0
            || has_valid_gateway_pid
            || (has_regular_config && has_regular_state_db))
    {
        Ok(OwnershipKind::LegacyHome)
    } else {
        Err("it lacks positive Reformed installation ownership markers")
    }
}

struct ValidatedTarget {
    exists: bool,
    ownership: Option<OwnershipKind>,
    #[cfg(unix)]
    root_identity: Option<(u64, u64)>,
}

fn validate_uninstall_target(home: &Path) -> Result<ValidatedTarget, AgentError> {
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

    let clean_home = strip_trailing_curdir(home);
    let meta_opt = match fs::symlink_metadata(&clean_home) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) {
                return Err(refuse("it is a symbolic link or reparse point"));
            }
            if !meta.is_dir() {
                return Err(refuse("it is not a directory"));
            }
            Some(meta)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(io_err(&clean_home, e)),
    };

    let resolved = resolve_target_or_raw(&clean_home)?;
    if resolve_target_or_raw(&user_home)?.starts_with(&resolved) || resolved.parent().is_none() {
        return Err(refuse("it is the user's home or holds it"));
    }
    let upstream = resolve_target_or_raw(&user_home.join(".hermes"))?;
    if resolved == upstream || resolved.starts_with(&upstream) || upstream.starts_with(&resolved) {
        return Err(refuse("it is upstream Hermes's home or within its subtree"));
    }
    if is_protected_system_path(&resolved)? {
        return Err(refuse("it is a protected system directory"));
    }
    #[cfg(unix)]
    if meta_opt.is_some()
        && shares_inode_with_protected_prefix(
            &resolved,
            &protected_unix_prefix_paths(&user_home),
            &protected_unix_exact_paths(&user_home),
        )?
    {
        return Err(refuse(
            "it aliases a protected system, user-home or upstream .hermes directory",
        ));
    }

    let ownership = if meta_opt.is_some() {
        Some(verify_positive_ownership(home).map_err(refuse)?)
    } else {
        None
    };

    #[cfg(unix)]
    let root_identity = meta_opt.as_ref().map(|m| {
        use std::os::unix::fs::MetadataExt;
        (m.dev(), m.ino())
    });

    Ok(ValidatedTarget {
        exists: meta_opt.is_some(),
        ownership,
        #[cfg(unix)]
        root_identity,
    })
}

fn create_install_marker_exclusive(boundary: &Path) -> Result<(), AgentError> {
    let marker_path = boundary.join(REFORMED_INSTALL_MARKER);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker_path)
        .map_err(|e| io_err(&marker_path, e))?;
    file.write_all(REFORMED_INSTALL_CONTENT.as_bytes())
        .map_err(|e| io_err(&marker_path, e))?;
    file.sync_all().map_err(|e| io_err(&marker_path, e))
}

fn remove_entry_no_follow(
    path: &Path,
    boundary: &Path,
    depth: usize,
    #[cfg(unix)] root_dev: u64,
    #[cfg(any(target_os = "linux", test))] mounts: &HashSet<Vec<u8>>,
) -> Result<(), AgentError> {
    if depth > MAX_RECURSION_DEPTH {
        return Err(AgentError::Config(format!(
            "Refusing to uninstall: directory tree exceeds maximum depth ({MAX_RECURSION_DEPTH}) at {}",
            path.display()
        )));
    }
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
    verify_entry_boundary(
        path,
        &meta,
        boundary,
        #[cfg(unix)]
        root_dev,
        #[cfg(any(target_os = "linux", test))]
        mounts,
    )?;
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(|e| io_err(path, e))? {
            let child = entry.map_err(|e| io_err(path, e))?.path();
            remove_entry_no_follow(
                &child,
                boundary,
                depth + 1,
                #[cfg(unix)]
                root_dev,
                #[cfg(any(target_os = "linux", test))]
                mounts,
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
    let target = validate_uninstall_target(home)?;

    if !target.exists {
        if !options.yes {
            return Ok(format!(
                "Nothing to uninstall: {} does not exist.",
                home.display()
            ));
        }
        return Ok(format!(
            "Nothing to uninstall: {} does not exist.",
            home.display()
        ));
    }

    let boundary = fs::canonicalize(home).map_err(|e| io_err(home, e))?;
    #[cfg(unix)]
    let root_dev = {
        use std::os::unix::fs::MetadataExt;
        let cur = fs::symlink_metadata(&boundary).map_err(|e| io_err(&boundary, e))?;
        if target.root_identity != Some((cur.dev(), cur.ino())) {
            return Err(AgentError::Config(format!(
                "Refusing to uninstall {}: directory identity changed after validation",
                home.display()
            )));
        }
        if let Some(parent) = boundary.parent() {
            let parent_meta = fs::symlink_metadata(parent).map_err(|e| io_err(parent, e))?;
            if parent_meta.dev() != cur.dev() {
                return Err(AgentError::Config(format!(
                    "Refusing to uninstall {}: target is a filesystem mount point",
                    home.display()
                )));
            }
        }
        cur.dev()
    };
    #[cfg(target_os = "linux")]
    let mounts = {
        use std::os::unix::ffi::OsStrExt;
        let (entries, m) = load_linux_mount_entries()?;
        if path_is_linux_mount(&boundary, &m) {
            return Err(AgentError::Config(format!(
                "Refusing to uninstall {}: target is a Linux mount or bind-mount point",
                home.display()
            )));
        }
        let user_home = hermes_config::user_home_dir();
        let prefixes: Vec<Vec<u8>> = protected_unix_prefix_paths(&user_home)
            .into_iter()
            .map(|p| {
                resolve_target_or_raw(&p)
                    .unwrap_or(p)
                    .as_os_str()
                    .as_bytes()
                    .to_vec()
            })
            .collect();
        let exacts: Vec<Vec<u8>> = protected_unix_exact_paths(&user_home)
            .into_iter()
            .map(|p| {
                resolve_target_or_raw(&p)
                    .unwrap_or(p)
                    .as_os_str()
                    .as_bytes()
                    .to_vec()
            })
            .collect();
        if backing_path_aliases_protected(
            boundary.as_os_str().as_bytes(),
            &prefixes,
            &exacts,
            &entries,
        )
        .map_err(|reason| {
            AgentError::Config(format!(
                "Refusing to uninstall {}: cannot verify mount backing location ({reason})",
                home.display()
            ))
        })? {
            return Err(AgentError::Config(format!(
                "Refusing to uninstall {}: target aliases a protected directory through a bind mount",
                home.display()
            )));
        }
        m
    };
    #[cfg(all(test, not(target_os = "linux")))]
    let mounts: HashSet<Vec<u8>> = HashSet::new();

    // Preflight scan entire tree (including on dry-run) before removing any
    // entry so nested mount boundaries refuse cleanly without partial deletion.
    preflight_scan_tree(
        &boundary,
        &boundary,
        0,
        #[cfg(unix)]
        root_dev,
        #[cfg(any(target_os = "linux", test))]
        &mounts,
    )?;

    if !options.yes {
        if options.purge_data {
            return Ok(format!(
                "Uninstall would remove {} and all user data (--purge-data). Re-run uninstall with --yes --purge-data to remove it.",
                home.display()
            ));
        }
        return Ok(format!(
            "Uninstall would remove {} (preserving profiles, skills, sessions, state.db*, .reformed-install and credentials unless --purge-data is passed). Re-run uninstall with --yes to remove it.",
            home.display()
        ));
    }

    let mut preserved = Vec::new();
    let mut to_remove = Vec::new();
    for entry in fs::read_dir(&boundary).map_err(|e| io_err(&boundary, e))? {
        let entry = entry.map_err(|e| io_err(&boundary, e))?;
        let name = entry.file_name();
        if !options.purge_data && is_preserved_entry(&name) {
            preserved.push(name.to_string_lossy().into_owned());
        } else {
            to_remove.push(entry.path());
        }
    }

    // Re-verify root identity on Unix immediately before any mutation.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let cur = fs::symlink_metadata(&boundary).map_err(|e| io_err(&boundary, e))?;
        if target.root_identity != Some((cur.dev(), cur.ino())) {
            return Err(AgentError::Config(format!(
                "Refusing to uninstall {}: directory identity changed before deletion",
                home.display()
            )));
        }
    }

    // For a validated markerless legacy home keeping preserved user data, persist
    // `.reformed-install` exclusively (O_CREAT|O_EXCL) before removing config/pid
    // so a follow-up `--purge-data` remains positively authorised.
    if !options.purge_data
        && !preserved.is_empty()
        && target.ownership == Some(OwnershipKind::LegacyHome)
    {
        create_install_marker_exclusive(&boundary)?;
        preserved.push(REFORMED_INSTALL_MARKER.to_string());
    }

    for path in to_remove {
        remove_entry_no_follow(
            &path,
            &boundary,
            0,
            #[cfg(unix)]
            root_dev,
            #[cfg(any(target_os = "linux", test))]
            &mounts,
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
    use std::ffi::OsStr;

    #[test]
    fn remove_entry_no_follow_refuses_out_of_boundary_and_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let boundary = fs::canonicalize(dir.path()).unwrap();
        #[cfg(unix)]
        let root_dev = {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(&boundary).unwrap().dev()
        };
        let mounts: HashSet<Vec<u8>> = HashSet::new();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("keep.txt");
        fs::write(&outside_file, "safe").unwrap();

        let err = remove_entry_no_follow(
            &outside_file,
            &boundary,
            0,
            #[cfg(unix)]
            root_dev,
            &mounts,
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
            0,
            #[cfg(unix)]
            root_dev,
            &mounts,
        )
        .unwrap_err();
        assert!(io.to_string().contains("Uninstall I/O error"));
    }

    #[test]
    fn exclusive_marker_creation_refuses_preexisting_file() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(REFORMED_INSTALL_MARKER), "existing").unwrap();
        assert!(create_install_marker_exclusive(dir.path()).is_err());
    }

    #[test]
    fn invalid_install_marker_fails_closed_without_legacy_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".reformed-agent");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join(".reformed-install"), "wrong-content\n").unwrap();
        fs::write(home.join("config.yaml"), "model: local\n").unwrap();
        fs::write(home.join("state.db"), b"sqlite").unwrap();
        assert!(verify_positive_ownership(&home).is_err());

        // Markerless legacy home with config.yaml + state.db validates as LegacyHome.
        fs::remove_file(home.join(".reformed-install")).unwrap();
        assert_eq!(
            verify_positive_ownership(&home).unwrap(),
            OwnershipKind::LegacyHome
        );

        // Suppress unused import warning on OsStr if needed.
        assert!(name_matches(OsStr::new("state.db"), "state.db"));
    }
}
