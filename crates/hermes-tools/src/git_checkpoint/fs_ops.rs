//! No-follow filesystem operations, permission policy and streaming Git blob hashing (`T3C-1`).

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use hermes_core::subprocess::CommandNoWindowExt;
use sha2::{Digest, Sha256};

use super::limits::{
    apply_scrubbed_subprocess_env, hardened_git_cmd, is_unsafe_segment, run_git_bounded,
    run_git_checked, validate_hex_oid, validate_rel_path_excluding, CheckpointError,
    MAX_META_STDOUT_BYTES,
};

/// Fallback absolute Windows `cmd.exe` path when `SystemRoot` is absent or invalid.
const DEFAULT_WINDOWS_CMD_PATH: &str = "C:\\Windows\\System32\\cmd.exe";

fn has_windows_drive_root(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let drive_root = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    #[cfg(windows)]
    {
        Path::new(raw).is_absolute() && drive_root
    }
    #[cfg(not(windows))]
    {
        drive_root
    }
}

fn is_valid_root_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains(['"', '<', '>', '|', '?', '*'])
        && !is_unsafe_segment(seg)
}

fn validated_windows_system_root(raw: &str) -> Option<String> {
    let valid_prefix = raw.trim() == raw
        && !raw.bytes().any(|b| b.is_ascii_control())
        && has_windows_drive_root(raw);
    let rest = valid_prefix
        .then_some(raw)?
        .trim_end_matches(['\\', '/'])
        .get(3..)?;
    let segments: Vec<&str> = rest.split(['\\', '/']).collect();
    segments
        .iter()
        .copied()
        .all(is_valid_root_segment)
        .then(|| format!("{}:\\{}", &raw[..1], segments.join("\\")))
}

/// Resolves an absolute Windows `cmd.exe` path from `system_root`.
///
/// Validates that `system_root` is an absolute local drive path without `..`
/// traversal, UNC/device prefixes, NUL bytes, reserved device names or
/// bare-drive roots, falling back to `C:\Windows\System32\cmd.exe`.
#[must_use]
pub fn resolve_windows_cmd_path(system_root: Option<&str>) -> PathBuf {
    match system_root.and_then(validated_windows_system_root) {
        Some(root) => PathBuf::from(format!("{root}\\System32\\cmd.exe")),
        None => PathBuf::from(DEFAULT_WINDOWS_CMD_PATH),
    }
}

/// Builds a hardened Windows `cmd.exe` command with a validated `SystemRoot`
/// executable path, scrubbed minimal environment and suppressed console window.
#[must_use]
pub fn hardened_windows_cmd(system_root: Option<&str>) -> Command {
    let mut cmd = Command::new(resolve_windows_cmd_path(system_root));
    apply_scrubbed_subprocess_env(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .suppress_windows_console();
    cmd
}

/// Computes the exact Git blob OID for an already-opened no-follow `file` handle
/// via `git hash-object --no-filters --stdin`, streaming directly from the OS
/// file descriptor without invoking repository clean/smudge/process filters.
pub(super) fn hash_file_blob_oid(
    top: &Path,
    hooks_dir: &Path,
    file: File,
    deadline: Instant,
) -> Result<String, CheckpointError> {
    let mut cmd = hardened_git_cmd(top, hooks_dir, None)?;
    cmd.args(["hash-object", "--no-filters", "--stdin"])
        .stdin(Stdio::from(file));
    let raw = run_git_checked(cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    Ok(validate_hex_oid(String::from_utf8_lossy(&raw).trim())?.to_owned())
}

/// Opens `path` as a regular file without following symlinks/reparse points.
/// Returns `Ok(None)` when the path does not exist, and `Err(SymlinkOrSpecialFile)`
/// when the leaf is a symlink, reparse point, directory, FIFO, socket or device.
pub(super) fn open_regular_nofollow(
    path: &Path,
    rel: &str,
) -> Result<Option<File>, CheckpointError> {
    #[cfg(windows)]
    match std::fs::symlink_metadata(path) {
        Ok(sym) => {
            if !sym.file_type().is_file() {
                return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CheckpointError::Io(e)),
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
        }
        Err(e) => return Err(CheckpointError::Io(e)),
    };
    verify_opened_regular(file, rel).map(Some)
}

fn verify_opened_regular(file: File, rel: &str) -> Result<File, CheckpointError> {
    let meta = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
        }
    }
    if !meta.file_type().is_file() {
        return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
    }
    Ok(file)
}

/// Ensures parent directories for `rel` exist under `worktree_root`, verifying
/// every path segment with `symlink_metadata` and excluding Git metadata dirs.
pub(super) fn ensure_parent_dirs_nofollow(
    worktree_root: &Path,
    rel: &str,
    excluded_dirs: &[&Path],
) -> Result<PathBuf, CheckpointError> {
    validate_rel_path_excluding(worktree_root, Path::new(rel), excluded_dirs)?;
    let mut cursor = worktree_root.to_path_buf();
    let segments: Vec<&str> = rel.split('/').collect();
    for seg in &segments[..segments.len().saturating_sub(1)] {
        let parent = cursor.clone();
        cursor.push(seg);
        match std::fs::create_dir(&cursor) {
            Ok(()) => sync_dir_durable(&parent)?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => sync_dir_durable(&parent)?,
            Err(e) => return Err(CheckpointError::Io(e)),
        }
    }
    Ok(cursor)
}

/// Computes Unix permissions for a restored file without widening restrictive
/// confidentiality bits on existing destinations, and using conservative
/// owner-only permissions (`0o600` / `0o700`) for newly created files.
pub(super) fn compute_restored_unix_mode(existing_mode: Option<u32>, git_mode: &str) -> u32 {
    let want_exec = git_mode == "100755";
    match existing_mode {
        Some(raw) => {
            let m = raw & 0o777;
            if want_exec {
                let exec_for_readers = ((m & 0o400) >> 2) | ((m & 0o040) >> 2) | ((m & 0o004) >> 2);
                m | exec_for_readers
            } else {
                m & !0o111
            }
        }
        None => {
            if want_exec {
                0o700
            } else {
                0o600
            }
        }
    }
}

pub(crate) fn reject_symbolic_ref(
    top: &Path,
    hooks_dir: &Path,
    ref_name: &str,
    deadline: Instant,
) -> Result<(), CheckpointError> {
    let mut sym = hardened_git_cmd(top, hooks_dir, None)?;
    sym.args(["symbolic-ref", "--quiet", ref_name]);
    let out = run_git_bounded(sym, None, deadline, MAX_META_STDOUT_BYTES)?;
    if out.status.success() {
        return Err(CheckpointError::SymbolicRef(ref_name.to_owned()));
    }
    Ok(())
}

fn path_matches_or_under(candidate: &str, gitlink: &str) -> bool {
    candidate == gitlink
        || candidate
            .strip_prefix(gitlink)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn extract_gitlink_paths(raw: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        if entry.starts_with(b"160000 ") {
            if let Some(tab) = entry.iter().position(|&b| b == b'\t') {
                out.push(String::from_utf8_lossy(&entry[tab + 1..]).into_owned());
            }
        }
    }
    out
}

pub(crate) fn reject_submodules(
    top: &Path,
    hooks_dir: &Path,
    tree_oids: &[&str],
    paths: &[String],
    deadline: Instant,
) -> Result<(), CheckpointError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut gitlinks = Vec::new();
    let mut idx_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    idx_cmd.args(["ls-files", "--stage", "-z"]);
    let idx_raw = run_git_checked(idx_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    gitlinks.extend(extract_gitlink_paths(&idx_raw));
    for tree in tree_oids {
        let mut tree_cmd = hardened_git_cmd(top, hooks_dir, None)?;
        tree_cmd.args(["ls-tree", "-r", "-z", tree]);
        let tree_raw = run_git_checked(tree_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
        gitlinks.extend(extract_gitlink_paths(&tree_raw));
    }
    for rel in paths {
        if let Some(gl) = gitlinks.iter().find(|g| path_matches_or_under(rel, g)) {
            return Err(CheckpointError::SubmoduleUnsupported(gl.clone()));
        }
    }
    Ok(())
}

/// Resolves `spec` to a verified tree OID using `git rev-parse --verify <spec>^{tree}`.
pub(crate) fn verify_tree_oid(
    top: &Path,
    hooks_dir: &Path,
    spec: &str,
    deadline: Instant,
) -> Result<String, CheckpointError> {
    let mut cmd = hardened_git_cmd(top, hooks_dir, None)?;
    cmd.args([
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("{spec}^{{tree}}"),
    ]);
    let raw = run_git_checked(cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    let oid = String::from_utf8_lossy(&raw).trim().to_owned();
    Ok(validate_hex_oid(&oid)?.to_owned())
}

pub(super) fn workspace_mode_matches(meta: &std::fs::Metadata, expected_mode: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = meta.permissions().mode() & 0o111 != 0;
        (expected_mode == "100755") == is_exec
    }
    #[cfg(not(unix))]
    {
        let _ = (meta, expected_mode);
        true
    }
}

pub(super) fn apply_file_mode(
    tmp_path: &Path,
    existing_dest: &Path,
    git_mode: &str,
) -> Result<(), CheckpointError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let existing_mode = std::fs::symlink_metadata(existing_dest)
            .ok()
            .filter(|m| m.file_type().is_file())
            .map(|m| m.permissions().mode());
        let perm = compute_restored_unix_mode(existing_mode, git_mode);
        std::fs::set_permissions(tmp_path, std::fs::Permissions::from_mode(perm))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (
            tmp_path,
            existing_dest,
            compute_restored_unix_mode(None, git_mode),
        );
    }
    Ok(())
}

pub(super) fn require_regular_if_exists(abs: &Path, rel: &str) -> Result<bool, CheckpointError> {
    if let Ok(meta) = std::fs::symlink_metadata(abs) {
        if !meta.file_type().is_file() {
            return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
        }
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().into()
}

pub(super) fn staged_temp_path(parent: &Path, rel: &str) -> PathBuf {
    let digest = sha256_bytes(rel.as_bytes());
    let tag = hex::encode(&digest[..8]);
    parent.join(format!(".hermes-cp-restore-{tag}.tmp"))
}

pub(super) fn sync_dir_durable(dir: &Path) -> Result<(), CheckpointError> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE
        const DIR_SYNC_ACCESS: u32 = 0x0010_0083;
        // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
        const DIR_SYNC_FLAGS: u32 = 0x0220_0000;
        OpenOptions::new()
            .access_mode(DIR_SYNC_ACCESS)
            .custom_flags(DIR_SYNC_FLAGS)
            .open(dir)?
            .sync_all()?;
    }
    Ok(())
}

pub(super) fn cleanup_staged_temp(parent: &Path, rel: &str) -> Result<(), CheckpointError> {
    let tmp = staged_temp_path(parent, rel);
    match std::fs::symlink_metadata(&tmp) {
        Ok(meta) if meta.file_type().is_file() => {
            std::fs::remove_file(&tmp)?;
            sync_dir_durable(parent)?;
            Ok(())
        }
        Ok(_) => Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CheckpointError::Io(e)),
    }
}

pub(super) fn write_staged_atomic<F>(
    parent: &Path,
    abs: &Path,
    rel: &str,
    bytes: &[u8],
    apply_mode: F,
) -> Result<(), CheckpointError>
where
    F: FnOnce(&Path) -> Result<(), CheckpointError>,
{
    cleanup_staged_temp(parent, rel)?;
    let tmp = staged_temp_path(parent, rel);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(&tmp)?;
    let publish = (|| -> Result<(), CheckpointError> {
        file.write_all(bytes)?;
        apply_mode(&tmp)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, abs)?;
        Ok(())
    })();
    if let Err(err) = publish {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    sync_dir_durable(parent)?;
    Ok(())
}

#[cfg(all(test, windows))]
mod win_tests {
    use std::os::windows::fs::OpenOptionsExt;
    use std::time::Duration;

    use super::*;

    #[test]
    fn verify_opened_regular_rejects_reparse_point_handle() {
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

        let tmp = tempfile::tempdir().expect("create temp dir");
        let target = tmp.path().join("target");
        std::fs::create_dir_all(&target).expect("create junction target dir");
        let link = tmp.path().join("junc");
        let system_root = std::env::var("SystemRoot").ok();
        let mut cmd = hardened_windows_cmd(system_root.as_deref());
        cmd.args(["/C", "mklink", "/J"]).arg(&link).arg(&target);
        let deadline = Instant::now() + Duration::from_secs(15);
        let out = run_git_bounded(cmd, None, deadline, MAX_META_STDOUT_BYTES)
            .expect("run mklink junction command");
        assert!(out.status.success(), "mklink /J must create junction");

        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&link)
            .expect("open junction handle");
        assert!(matches!(
            verify_opened_regular(file, "junc"),
            Err(CheckpointError::SymlinkOrSpecialFile(_))
        ));
    }
}

#[cfg(test)]
#[path = "env_guard_tests.rs"]
mod env_guard_tests;
