//! Manifest digest, size and SQLite header verification for snapshot backup/restore.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{private_dir, private_file};

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const SQLITE_HEADER_LEN: usize = 100;
const COPY_BUF_LEN: usize = 8192;
const SHA256_HEX_LEN: usize = 64;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Byte length and lowercase hex SHA-256 digest observed whilst streaming a file.
pub(super) struct StreamDigest {
    pub(super) size: u64,
    pub(super) sha256: String,
}

/// An opened regular snapshot file alongside its metadata byte length from the same handle.
pub(super) struct OpenedRegularFile {
    pub(super) file: File,
    pub(super) size: u64,
}

fn encode_sha256_hex(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(SHA256_HEX_LEN);
    for &byte in bytes {
        out.push(HEX_DIGITS[usize::from(byte >> 4)] as char);
        out.push(HEX_DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

/// Opens `path` read-only without following symlinks and verifies it is a regular file.
pub(super) fn open_regular_no_follow(path: &Path) -> io::Result<OpenedRegularFile> {
    #[cfg(not(unix))]
    {
        if fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "path is a symbolic link",
            ));
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a regular file",
        ));
    }
    Ok(OpenedRegularFile {
        file,
        size: meta.len(),
    })
}

/// Returns `true` when `digest` is a 64-character lowercase ASCII hexadecimal SHA-256 string.
pub(super) fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == SHA256_HEX_LEN
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Streams `src` into `dst` whilst accumulating total bytes written and the SHA-256 hex digest.
pub(super) fn copy_stream_with_sha256(
    src: &mut impl Read,
    dst: &mut impl Write,
) -> io::Result<StreamDigest> {
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; COPY_BUF_LEN];
    let mut size: u64 = 0;
    loop {
        let read = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        dst.write_all(&buf[..read])?;
        hasher.update(&buf[..read]);
        size += read as u64;
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(StreamDigest {
        size,
        sha256: encode_sha256_hex(&digest),
    })
}

/// Computes the byte size and lowercase hex SHA-256 digest of the regular file at `path`.
pub(super) fn sha256_file(path: &Path) -> io::Result<StreamDigest> {
    let mut opened = open_regular_no_follow(path)?;
    copy_stream_with_sha256(&mut opened.file, &mut io::sink())
}

/// Returns the manifest's expected SHA-256 digest for `key`.
///
/// Legacy snapshots with an empty `hashes` map return `Ok(None)` so size and SQLite header checks
/// still protect them without breaking older manifests. When `hashes` is populated, every listed
/// file must carry a valid 64-character lowercase hex digest.
pub(super) fn expected_hash_for<'a>(
    hashes: &'a BTreeMap<String, String>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    if hashes.is_empty() {
        return Ok(None);
    }
    let digest = hashes
        .get(key)
        .ok_or_else(|| "missing SHA-256 digest in manifest".to_string())?;
    if !is_valid_sha256_hex(digest) {
        return Err("invalid SHA-256 digest in manifest".to_string());
    }
    Ok(Some(digest.as_str()))
}

/// Verifies that the regular file at `path` matches `expected_size` and, when present,
/// `expected_hash` using a single non-following file handle.
pub(super) fn verify_file_integrity(
    path: &Path,
    expected_size: u64,
    expected_hash: Option<&str>,
) -> Result<(), String> {
    let mut opened =
        open_regular_no_follow(path).map_err(|err| format!("cannot open snapshot file: {err}"))?;
    verify_reader_integrity(&mut opened.file, opened.size, expected_size, expected_hash)
}

pub(super) fn verify_reader_integrity(
    reader: &mut impl Read,
    actual_size: u64,
    expected_size: u64,
    expected_hash: Option<&str>,
) -> Result<(), String> {
    if actual_size != expected_size {
        return Err(format!(
            "size mismatch: expected {expected_size} bytes, found {actual_size}"
        ));
    }
    if let Some(expected) = expected_hash {
        let streamed = copy_stream_with_sha256(reader, &mut io::sink())
            .map_err(|err| format!("cannot hash snapshot file: {err}"))?;
        if streamed.sha256 != expected {
            return Err("SHA-256 digest mismatch".to_string());
        }
    }
    Ok(())
}

/// Verifies that `path` contains at least a 100-byte SQLite header with the standard magic bytes.
///
/// SQLite's `PRAGMA quick_check` passes on an empty 0-byte file; checking the header rejects
/// truncated or empty database snapshots before invoking SQLite or restoring over a live store.
pub(super) fn verify_sqlite_file_header(path: &Path) -> Result<(), String> {
    let mut opened =
        open_regular_no_follow(path).map_err(|err| format!("cannot open database: {err}"))?;
    verify_sqlite_header_reader(&mut opened.file)
}

pub(super) fn verify_sqlite_header_reader(reader: &mut impl Read) -> Result<(), String> {
    let mut header = [0_u8; SQLITE_HEADER_LEN];
    if let Err(err) = reader.read_exact(&mut header) {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            return Err(format!(
                "file is empty or truncated (smaller than {SQLITE_HEADER_LEN}-byte SQLite header)"
            ));
        }
        return Err(format!("cannot read database header: {err}"));
    }
    if &header[..SQLITE_MAGIC.len()] != SQLITE_MAGIC {
        return Err("missing SQLite database header".to_string());
    }
    Ok(())
}

/// Copies `src` into a newly created owner-only file at `dst` whilst verifying that the copied
/// bytes match `expected_size` and `expected_hash`. Removes `dst` if copying or verification fails.
pub(super) fn copy_and_verify_staged(
    src: &Path,
    dst: &Path,
    expected_size: u64,
    expected_hash: Option<&str>,
) -> io::Result<()> {
    private_dir(dst.parent().unwrap_or(dst))?;
    let mut input = open_regular_no_follow(src)?;
    let mut output = private_file(dst)?;
    let copy_result = copy_stream_with_sha256(&mut input.file, &mut output);
    let verified = copy_result.and_then(|streamed| {
        if streamed.size != expected_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "size mismatch during staging: expected {expected_size}, got {}",
                    streamed.size
                ),
            ));
        }
        if let Some(expected) = expected_hash {
            if streamed.sha256 != expected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "SHA-256 digest mismatch during staging",
                ));
            }
        }
        Ok(())
    });
    if verified.is_err() {
        drop(output);
        let _ = fs::remove_file(dst);
    }
    verified
}
