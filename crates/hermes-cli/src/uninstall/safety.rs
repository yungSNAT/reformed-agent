//! Low-level fail-closed filesystem safety primitives for `reformed uninstall`:
//! raw-byte `state.db*` family matching, canonicalised platform protected-path
//! guards, fail-closed Linux `/proc/self/mountinfo` parsing (with octal escape
//! decoding), and preflight mount/boundary tree scanning.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use hermes_core::AgentError;

pub(super) const REFORMED_INSTALL_MARKER: &str = ".reformed-install";
pub(super) const REFORMED_INSTALL_CONTENT: &str = "reformed-agent\n";
pub(super) const REFORMED_HOME_NAMES: &[&str] = &[".reformed-agent", ".hermes-agent-ultra"];

pub(super) const FOREIGN_PROJECT_MARKERS: &[&str] = &[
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

pub(super) fn name_matches(entry: &OsStr, expected: &str) -> bool {
    let Some(s) = entry.to_str() else {
        return false;
    };
    if cfg!(any(windows, target_os = "macos")) {
        s.eq_ignore_ascii_case(expected)
    } else {
        s == expected
    }
}

/// Raw-byte matching for the `state.db*` SQLite family (`state.db`,
/// `state.db-*`, `state.db.*`) without requiring UTF-8 conversion.
pub(super) fn is_state_db_family(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    const PREFIX: &[u8] = b"state.db";
    if bytes.len() < PREFIX.len() {
        return false;
    }
    if !bytes[..PREFIX.len()]
        .iter()
        .zip(PREFIX)
        .all(|(a, b)| a.to_ascii_lowercase() == *b)
    {
        return false;
    }
    bytes.len() == PREFIX.len() || matches!(bytes[PREFIX.len()], b'-' | b'.')
}

pub(super) fn is_preserved_entry(name: &OsStr) -> bool {
    is_state_db_family(name)
        || name.to_str().is_some_and(|s| {
            PRESERVED_USER_DATA_EXACT
                .iter()
                .any(|p| s.eq_ignore_ascii_case(p))
        })
}

pub(super) fn resolve_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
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
pub(super) fn is_protected_system_path(resolved: &Path) -> bool {
    PROTECTED_SYSTEM_PREFIXES.iter().any(|root| {
        let root_path = Path::new(root);
        let canon = resolve_path(root_path);
        resolved == root_path
            || resolved.starts_with(root_path)
            || root_path.starts_with(resolved)
            || resolved == canon
            || resolved.starts_with(&canon)
            || canon.starts_with(resolved)
    }) || PROTECTED_EXACT_ROOTS.iter().any(|root| {
        let root_path = Path::new(root);
        resolved == root_path || resolved == resolve_path(root_path)
    })
}

#[cfg(windows)]
fn normalize_windows_path(path: &Path) -> String {
    resolve_path(path)
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

#[cfg(windows)]
pub(super) fn is_protected_system_path(resolved: &Path) -> bool {
    let norm = normalize_windows_path(resolved);
    let b = norm.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return true;
    }
    let drive = std::env::var("SystemDrive")
        .unwrap_or_else(|_| "C:".to_string())
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    let mut protected_prefixes = vec![
        normalize_windows_path(Path::new(&format!(r"{drive}\Windows"))),
        normalize_windows_path(Path::new(&format!(r"{drive}\Program Files"))),
        normalize_windows_path(Path::new(&format!(r"{drive}\Program Files (x86)"))),
        normalize_windows_path(Path::new(&format!(r"{drive}\ProgramData"))),
    ];
    for env_key in [
        "SystemRoot",
        "WINDIR",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
    ] {
        if let Ok(val) = std::env::var(env_key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let p = normalize_windows_path(Path::new(trimmed));
                if !p.is_empty() && !protected_prefixes.contains(&p) {
                    protected_prefixes.push(p);
                }
            }
        }
    }
    let protected_exact = [
        normalize_windows_path(Path::new(&format!(r"{drive}\Users"))),
        normalize_windows_path(Path::new(&format!(r"{drive}\Temp"))),
    ];
    let norm_slash = format!(r"{norm}\");
    protected_prefixes
        .iter()
        .any(|p| norm == *p || norm.starts_with(&format!(r"{p}\")) || p.starts_with(&norm_slash))
        || protected_exact.contains(&norm)
}

/// Decodes Linux `/proc/self/mountinfo` octal escape sequences (e.g. `\040`, `\377`)
/// into raw filesystem path bytes without UTF-8 loss.
#[cfg(any(target_os = "linux", test))]
pub(super) fn unescape_mountinfo_bytes(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' {
            if i + 3 >= raw.len() {
                return Err("truncated octal escape in mountinfo");
            }
            let d0 = raw[i + 1];
            let d1 = raw[i + 2];
            let d2 = raw[i + 3];
            if !(b'0'..=b'3').contains(&d0)
                || !(b'0'..=b'7').contains(&d1)
                || !(b'0'..=b'7').contains(&d2)
            {
                return Err("invalid octal escape in mountinfo");
            }
            let byte = ((d0 - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
            out.push(byte);
            i += 4;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    Ok(out)
}

/// Parses Linux `/proc/self/mountinfo` bytes into raw mount-target paths.
/// Fails closed on empty or malformed input.
#[cfg(any(target_os = "linux", test))]
pub(super) fn parse_mountinfo_targets(bytes: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut targets = Vec::new();
    for line in bytes.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split(|&b| b == b' ').filter(|f| !f.is_empty());
        let mp = fields
            .nth(4)
            .ok_or("malformed mountinfo line missing mount point")?;
        targets.push(unescape_mountinfo_bytes(mp)?);
    }
    if targets.is_empty() {
        return Err("mountinfo contains no mount entries");
    }
    Ok(targets)
}

#[cfg(target_os = "linux")]
pub(super) fn load_linux_mount_targets() -> Result<Vec<Vec<u8>>, AgentError> {
    let bytes = fs::read("/proc/self/mountinfo").map_err(|e| {
        AgentError::Config(format!(
            "Refusing to uninstall: cannot read /proc/self/mountinfo to verify mount boundaries ({e})"
        ))
    })?;
    parse_mountinfo_targets(&bytes).map_err(|reason| {
        AgentError::Config(format!(
            "Refusing to uninstall: cannot verify mount boundaries ({reason})"
        ))
    })
}

#[cfg(target_os = "linux")]
pub(super) fn path_is_linux_mount(resolved: &Path, mounts: &[Vec<u8>]) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let raw = resolved.as_os_str().as_bytes();
    mounts.iter().any(|m| m.as_slice() == raw)
}

pub(super) fn io_err(path: &Path, e: std::io::Error) -> AgentError {
    AgentError::Io(format!("Uninstall I/O error on {}: {e}", path.display()))
}

/// Preflight safety scan across the entire non-symlink/non-reparse tree before
/// any deletion occurs so a nested mount boundary or escape refuses cleanly
/// without leaving a partially removed directory.
pub(super) fn preflight_scan_tree(
    path: &Path,
    boundary: &Path,
    #[cfg(unix)] root_dev: u64,
    #[cfg(target_os = "linux")] mounts: &[Vec<u8>],
) -> Result<(), AgentError> {
    for entry in fs::read_dir(path).map_err(|e| io_err(path, e))? {
        let child = entry.map_err(|e| io_err(path, e))?.path();
        let meta = fs::symlink_metadata(&child).map_err(|e| io_err(&child, e))?;
        if is_symlink_or_reparse(&meta) {
            continue;
        }
        let resolved = fs::canonicalize(&child).map_err(|e| io_err(&child, e))?;
        if !resolved.starts_with(boundary) {
            return Err(AgentError::Config(format!(
                "Refusing to remove {}: target escapes validated installation boundary {}",
                child.display(),
                boundary.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev() != root_dev {
                return Err(AgentError::Config(format!(
                    "Refusing to traverse mount boundary at {}",
                    child.display()
                )));
            }
            #[cfg(target_os = "linux")]
            if meta.is_dir() && path_is_linux_mount(&resolved, mounts) {
                return Err(AgentError::Config(format!(
                    "Refusing to traverse bind-mount boundary at {}",
                    child.display()
                )));
            }
        }
        if meta.is_dir() {
            preflight_scan_tree(
                &child,
                boundary,
                #[cfg(unix)]
                root_dev,
                #[cfg(target_os = "linux")]
                mounts,
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_parser_decodes_octal_and_non_utf8_and_fails_closed_on_malformed() {
        let sample = b"22 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
                       45 22 8:1 /srv /home/u/my\\040dir\\377bind rw - ext4 /dev/sda1 rw\n";
        let targets = parse_mountinfo_targets(sample).unwrap();
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0], b"/");
        assert_eq!(targets[1], b"/home/u/my dir\xffbind");

        assert!(parse_mountinfo_targets(b"").is_err());
        assert!(parse_mountinfo_targets(b"1 2 3\n").is_err());
        assert!(parse_mountinfo_targets(b"1 2 3 4 /bad\\999 - ext4\n").is_err());
        assert!(parse_mountinfo_targets(b"1 2 3 4 /trunc\\04 - ext4\n").is_err());
    }

    #[test]
    fn state_db_family_matches_suffixes_including_raw_non_utf8() {
        assert!(is_state_db_family(OsStr::new("state.db")));
        assert!(is_state_db_family(OsStr::new("state.db-wal")));
        assert!(is_state_db_family(OsStr::new("state.db-shm")));
        assert!(is_state_db_family(OsStr::new("state.db-journal")));
        assert!(is_state_db_family(OsStr::new("state.db.bak")));
        assert!(!is_state_db_family(OsStr::new("state.db_other")));
        assert!(!is_state_db_family(OsStr::new("other.db")));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let raw = OsStr::from_bytes(b"state.db-\xffbak");
            assert!(is_state_db_family(raw));
        }
    }
}
