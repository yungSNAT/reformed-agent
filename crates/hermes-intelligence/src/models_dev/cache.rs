// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Disk cache for the models.dev registry.
//!
//! Mirrors `_load_disk_cache` / `_save_disk_cache` in `agent/models_dev.py`
//! plus the `atomic_json_write` helper from `agent/utils.py`. Atomicity is
//! achieved by writing to a sibling temp file then renaming — the standard
//! POSIX `rename(2)` is atomic on the same filesystem, and the `tempfile`
//! crate's `NamedTempFile::persist` performs the rename.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use tracing::debug;

/// Maximum accepted cache file size (32 MiB) to guard against OOM on corrupt files.
const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;

/// Default disk cache path: `models_dev_cache.json` in
/// `hermes_config::hermes_home`.
pub fn default_cache_path() -> PathBuf {
    hermes_config::hermes_home().join("models_dev_cache.json")
}

#[cfg(unix)]
fn unix_no_follow_nonblock_flags() -> i32 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        #[cfg(any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        ))]
        {
            0o10_0000 | 0o4000
        }
        #[cfg(not(any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )))]
        {
            0o40_0000 | 0o4000
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        // macOS, iOS, and BSDs share O_NOFOLLOW = 0x0100 and O_NONBLOCK = 0x0004.
        0x0100 | 0x0004
    }
}

fn open_cache_file(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(unix_no_follow_nonblock_flags());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.open(path)
}

fn validate_cache_file_info(is_file: bool, len: u64, max_bytes: u64) -> std::io::Result<()> {
    if !is_file {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "models.dev disk cache is not a regular file",
        ));
    }
    if len > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "models.dev disk cache exceeds maximum size",
        ));
    }
    Ok(())
}

fn read_cache_reader(reader: impl Read, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "models.dev disk cache grew past maximum size",
        ));
    }
    Ok(buf)
}

fn read_bounded_cache(path: &Path, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let file = open_cache_file(path)?;
    let meta = file.metadata()?;
    validate_cache_file_info(meta.is_file(), meta.len(), max_bytes)?;
    read_cache_reader(file, max_bytes)
}

fn parse_cache_object(path: &Path, bytes: &[u8]) -> Option<Value> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) if v.is_object() => Some(v),
        Ok(_) => {
            debug!(?path, "models.dev disk cache is not an object; ignoring");
            None
        }
        Err(e) => {
            debug!(?path, "Failed to parse models.dev disk cache: {e}");
            None
        }
    }
}

/// Load a registry snapshot from disk; returns `None` on any failure.
///
/// "Failure" is broad on purpose to match the Python try/except that
/// silently returns `{}`: missing file, symlinks, non-regular files,
/// oversized payloads, permission errors, malformed JSON, and I/O errors
/// are all treated as "no cache available".
pub fn load(path: &Path) -> Option<Value> {
    let bytes = match read_bounded_cache(path, MAX_CACHE_BYTES) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            debug!(?path, "Failed to read models.dev disk cache: {e}");
            return None;
        }
    };
    parse_cache_object(path, &bytes)
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<&Path> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            fs::create_dir_all(parent)?;
            Ok(parent)
        }
        _ => Ok(Path::new(".")),
    }
}

/// Atomically save a registry snapshot to disk.
///
/// Steps:
/// 1. Create parent directory if missing.
/// 2. Write to a `tempfile::NamedTempFile` in the same directory.
/// 3. Flush and `sync_all()` the temp file.
/// 4. `persist()` (rename) over the destination.
///
/// On any error returns `Err`; callers may choose to log and continue.
pub fn save(path: &Path, data: &Value) -> std::io::Result<()> {
    let dir = ensure_parent_dir(path)?;
    // Compact JSON, no separators trailing whitespace - matches Python's
    // `separators=(",", ":"), indent=None` for cache compactness.
    let bytes = serde_json::to_vec(data).map_err(std::io::Error::other)?;

    // Same parent dir so rename is on one filesystem and therefore atomic.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(std::io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_cache_path_is_in_the_own_home_not_upstreams() {
        let tmp = tempfile::tempdir().unwrap();
        let keys = ["HOME", "HERMES_HOME", "REFORMED_AGENT_HOME"];
        let saved: Vec<_> = keys.iter().map(std::env::var_os).collect();
        std::env::set_var("HOME", tmp.path());
        std::env::remove_var("HERMES_HOME");
        std::env::remove_var("REFORMED_AGENT_HOME");
        let path = default_cache_path();
        for (key, value) in keys.iter().zip(saved) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        assert_eq!(
            path,
            tmp.path()
                .join(".reformed-agent")
                .join("models_dev_cache.json")
        );
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.json");
        let data = json!({
            "anthropic": {
                "name": "Anthropic",
                "models": {"claude-sonnet-4-5": {"limit": {"context": 200000}}}
            }
        });
        save(&path, &data).unwrap();
        let loaded = load(&path).expect("cache should load");
        assert_eq!(loaded, data);
    }

    #[test]
    fn load_missing_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nope.json");
        assert!(load(&path).is_none());
    }

    #[test]
    fn load_invalid_json_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.json");
        std::fs::write(&path, b"not json{{{").unwrap();
        assert!(load(&path).is_none());
    }

    #[test]
    fn load_non_object_json_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("array.json");
        std::fs::write(&path, b"[1, 2, 3]").unwrap();
        assert!(load(&path).is_none());
    }

    #[test]
    fn load_directory_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).is_none());
    }

    #[test]
    fn save_creates_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/sub/dir/cache.json");
        let data = json!({"k": "v"});
        save(&path, &data).unwrap();
        assert!(path.exists());
        let loaded = load(&path).unwrap();
        assert_eq!(loaded, data);
    }

    #[test]
    fn save_rejects_empty_path_without_parent() {
        assert!(save(Path::new(""), &json!({"k": "v"})).is_err());
    }

    #[test]
    fn read_bounded_cache_rejects_oversized_file() {
        let dir = tempfile::tempdir().expect("tempdir should create");
        let path = dir.path().join("big.json");
        std::fs::write(&path, br#"{"payload":"0123456789abcdef"}"#).expect("write fixture");
        let err = read_bounded_cache(&path, 8).expect_err("oversized file should fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn validate_cache_file_info_rejects_non_regular_file() {
        let err = validate_cache_file_info(false, 4, 16).expect_err("non-file should fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_cache_reader_rejects_payload_exceeding_limit() {
        let err = read_cache_reader(&b"0123456789"[..], 4).expect_err("oversized stream fails");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[cfg(unix)]
    #[test]
    fn load_rejects_symlink() {
        let dir = tempfile::tempdir().expect("tempdir should create");
        let target = dir.path().join("real.json");
        let link = dir.path().join("link.json");
        std::fs::write(&target, br#"{"ok":true}"#).expect("write target");
        std::os::unix::fs::symlink(&target, &link).expect("create symlink");
        assert!(load(&link).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn unix_no_follow_nonblock_flags_sets_both_flags() {
        // O_NONBLOCK is 0o4000 on Linux and 0x0004 on macOS and the BSDs.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let nonblock = 0o4000;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let nonblock = 0x0004;
        let flags = unix_no_follow_nonblock_flags();
        assert_eq!(flags & nonblock, nonblock);
        assert_eq!(flags.count_ones(), 2, "O_NOFOLLOW must be set as well");
    }

    #[test]
    fn max_cache_bytes_is_32_mib() {
        assert_eq!(MAX_CACHE_BYTES, 33_554_432);
    }

    #[test]
    fn validate_cache_file_info_accepts_up_to_the_cap() {
        assert!(validate_cache_file_info(true, 15, 16).is_ok());
        assert!(validate_cache_file_info(true, 16, 16).is_ok());
        let err = validate_cache_file_info(true, 17, 16).expect_err("over the cap fails");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_cache_reader_accepts_payload_up_to_the_cap() {
        let under = read_cache_reader(&b"abc"[..], 4).expect("under the cap");
        assert_eq!(under, b"abc");
        let at = read_cache_reader(&b"abcd"[..], 4).expect("at the cap");
        assert_eq!(at, b"abcd");
        let err = read_cache_reader(&b"abcde"[..], 4).expect_err("over the cap fails");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn ensure_parent_dir_maps_empty_parent_to_current_dir() {
        // `Path::new("cache.json").parent()` is `Some("")`, which must become ".".
        let dir = ensure_parent_dir(Path::new("cache.json")).expect("bare name resolves");
        assert_eq!(dir, Path::new("."));
    }
}
