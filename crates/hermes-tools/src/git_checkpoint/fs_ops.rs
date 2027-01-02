// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! No-follow filesystem operations, permission policy and streaming Git blob hashing (`T3C-1`).

use std::fs::{File, OpenOptions};
use std::io::{Cursor, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use super::limits::{
    check_deadline, hardened_git_cmd, run_git_bounded, run_git_checked, validate_hex_oid,
    validate_rel_path_with_excluded, CheckpointError, ExcludedDirs, MAX_META_STDOUT_BYTES,
};

/// Fixed stack buffer size for streaming Git blob hashing (32 KiB).
const BLOB_HASH_CHUNK_BYTES: usize = 32 * 1024;

/// Git repository object hash format detected from a validated hex OID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BlobHashAlg {
    Sha1,
    Sha256,
}

impl BlobHashAlg {
    pub(super) fn from_oid(oid: &str) -> Result<Self, CheckpointError> {
        Ok(if validate_hex_oid(oid)?.len() == 64 {
            Self::Sha256
        } else {
            Self::Sha1
        })
    }
}

struct StreamingSha1 {
    state: [u32; 5],
    block: [u8; 64],
    block_len: usize,
    total_bytes: u64,
}

impl StreamingSha1 {
    fn new() -> Self {
        let state = [
            0x6745_2301,
            0xefcd_ab89,
            0x98ba_dcfe,
            0x1032_5476,
            0xc3d2_e1f0,
        ];
        Self {
            state,
            block: [0u8; 64],
            block_len: 0,
            total_bytes: 0,
        }
    }

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (slot, &c) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(c);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e);
            let t = t.wrapping_add(k).wrapping_add(wi);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (s, delta) in state.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(delta);
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        let mut off = 0;
        while off < data.len() {
            let n = (64 - self.block_len).min(data.len() - off);
            self.block[self.block_len..self.block_len + n].copy_from_slice(&data[off..off + n]);
            self.block_len += n;
            off += n;
            if self.block_len == 64 {
                Self::compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            Self::compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        Self::compress(&mut self.state, &self.block);
        let mut out = [0u8; 20];
        for (slot, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *slot = word.to_be_bytes();
        }
        hex::encode(out)
    }
}

enum BlobHasher {
    Sha1(StreamingSha1),
    Sha256(Sha256),
}

impl BlobHasher {
    fn new(alg: BlobHashAlg, content_len: u64) -> Self {
        let mut hasher = match alg {
            BlobHashAlg::Sha1 => Self::Sha1(StreamingSha1::new()),
            BlobHashAlg::Sha256 => Self::Sha256(Sha256::new()),
        };
        let mut hdr = [0u8; 32];
        let mut cur = Cursor::new(&mut hdr[..]);
        let _ = write!(cur, "blob {content_len}\0");
        let hdr_len = cur.position() as usize;
        hasher.update(&hdr[..hdr_len]);
        hasher
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Self::Sha1(h) => h.update(bytes),
            Self::Sha256(h) => h.update(bytes),
        }
    }

    fn finalize_hex(self) -> String {
        match self {
            Self::Sha1(h) => h.finalize_hex(),
            Self::Sha256(h) => hex::encode(h.finalize()),
        }
    }
}

/// Streams `reader` into a Git blob hash (`"blob <expected_len>\0" || bytes`)
/// using fixed-size stack chunks without invoking Git filters or subprocesses.
///
/// Returns `Ok(None)` when actual bytes read differ from `expected_len` (such
/// as a concurrent append or truncation), avoiding a mismatched blob header.
pub(super) fn hash_reader_blob_oid<R: Read>(
    reader: &mut R,
    expected_len: u64,
    alg: BlobHashAlg,
    deadline: Instant,
) -> Result<Option<String>, CheckpointError> {
    check_deadline(deadline)?;
    let mut hasher = BlobHasher::new(alg, expected_len);
    let mut buf = [0u8; BLOB_HASH_CHUNK_BYTES];
    let mut total_read: u64 = 0;
    loop {
        check_deadline(deadline)?;
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total_read = total_read.saturating_add(n as u64);
                if total_read > expected_len {
                    return Ok(None);
                }
                hasher.update(&buf[..n]);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(CheckpointError::Io(e)),
        }
    }
    if total_read != expected_len {
        return Ok(None);
    }
    Ok(Some(hasher.finalize_hex()))
}

#[cfg(test)]
pub(super) fn hash_file_blob_oid(
    _top: &Path,
    _hooks_dir: &Path,
    mut file: File,
    deadline: Instant,
) -> Result<String, CheckpointError> {
    let len = file.metadata()?.len();
    Ok(hash_reader_blob_oid(&mut file, len, BlobHashAlg::Sha1, deadline)?.unwrap_or_default())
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
/// every path segment with `symlink_metadata` against pre-canonicalized `excluded`.
pub(super) fn ensure_parent_dirs_nofollow_with_excluded(
    worktree_root: &Path,
    rel: &str,
    excluded: &ExcludedDirs,
) -> Result<PathBuf, CheckpointError> {
    validate_rel_path_with_excluded(worktree_root, Path::new(rel), excluded)?;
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

/// Ensures parent directories for `rel` exist under `worktree_root`, verifying
/// every path segment with `symlink_metadata` and excluding Git metadata dirs.
#[cfg(test)]
pub(super) fn ensure_parent_dirs_nofollow(
    worktree_root: &Path,
    rel: &str,
    excluded_dirs: &[&Path],
) -> Result<PathBuf, CheckpointError> {
    let excluded = ExcludedDirs::for_worktree(worktree_root, excluded_dirs);
    ensure_parent_dirs_nofollow_with_excluded(worktree_root, rel, &excluded)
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

pub(super) fn extract_gitlink_paths(raw: &[u8]) -> Vec<String> {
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

pub(super) fn reject_gitlink_paths(
    gitlinks: &[String],
    paths: &[String],
) -> Result<(), CheckpointError> {
    for rel in paths {
        if let Some(gl) = gitlinks.iter().find(|g| path_matches_or_under(rel, g)) {
            return Err(CheckpointError::SubmoduleUnsupported(gl.clone()));
        }
    }
    Ok(())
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
    reject_gitlink_paths(&gitlinks, paths)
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

#[cfg(test)]
#[path = "env_guard_tests.rs"]
mod env_guard_tests;

#[cfg(test)]
#[path = "blob_hash_tests.rs"]
mod blob_hash_tests;
