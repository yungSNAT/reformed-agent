//! No-follow filesystem operations, permission policy and streaming Git blob hashing (`T3C-1`).

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sha2::{Digest, Sha256};

use super::limits::{
    hardened_git_cmd, run_git_bounded, run_git_checked, validate_hex_oid,
    validate_rel_path_excluding, CheckpointError, MAX_META_STDOUT_BYTES,
};

struct Sha1 {
    state: [u32; 5],
    buf: [u8; 64],
    buf_len: usize,
    total_bytes: u64,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bytes: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.update(&[0x80]);
        let pad_len = if self.buf_len <= 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let zeros = [0u8; 64];
        let mut rem = pad_len;
        while rem > 0 {
            let n = rem.min(64);
            self.update(&zeros[..n]);
            rem -= n;
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 20];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        hex::encode(out)
    }
}

/// Computes the exact Git blob OID (`"blob <len>\0" + raw bytes`) by streaming
/// `file` directly in Rust without invoking any Git subprocess or clean filter.
pub(super) fn git_blob_oid_from_file(
    file: &mut File,
    byte_len: u64,
    oid_hex_len: usize,
) -> std::io::Result<String> {
    let header = format!("blob {byte_len}\0");
    let mut chunk = [0u8; 16 * 1024];
    if oid_hex_len == 64 {
        let mut hasher = Sha256::new();
        hasher.update(header.as_bytes());
        loop {
            let n = file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            hasher.update(&chunk[..n]);
        }
        Ok(hex::encode(hasher.finalize()))
    } else {
        let mut hasher = Sha1::new();
        hasher.update(header.as_bytes());
        loop {
            let n = file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            hasher.update(&chunk[..n]);
        }
        Ok(hasher.finalize_hex())
    }
}

/// Opens `path` as a regular file without following symlinks/reparse points.
/// Returns `Ok(None)` when the path does not exist, and `Err(SymlinkOrSpecialFile)`
/// when the leaf is a symlink, reparse point, directory, FIFO, socket or device.
pub(super) fn open_regular_nofollow(
    path: &Path,
    rel: &str,
) -> Result<Option<File>, CheckpointError> {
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
        opts.custom_flags(libc::O_NOFOLLOW);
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
    Ok(Some(file))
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
    if segments.len() <= 1 {
        return Ok(cursor);
    }
    for seg in &segments[..segments.len() - 1] {
        cursor.push(seg);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
                }
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                std::fs::create_dir(&cursor)?;
            }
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
