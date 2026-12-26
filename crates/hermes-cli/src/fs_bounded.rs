// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bounded reads of regular files that never follow a leaf symlink or junction.

use std::path::Path;

/// Return `true` when `path` is a symlink or junction (including dangling links).
pub fn is_leaf_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

#[cfg(unix)]
fn no_follow(flags: i32) -> i32 {
    flags | libc::O_NOFOLLOW
}

#[cfg(any(windows, test))]
fn open_reparse_point(flags: u32) -> u32 {
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    flags | FILE_FLAG_OPEN_REPARSE_POINT
}

#[cfg(any(windows, test))]
fn is_reparse_point(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn open_regular_file_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(no_follow(libc::O_NONBLOCK));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
        opts.custom_flags(open_reparse_point(FILE_FLAG_BACKUP_SEMANTICS));
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    #[cfg(windows)]
    let reparse = {
        use std::os::windows::fs::MetadataExt;
        is_reparse_point(meta.file_attributes())
    };
    #[cfg(not(windows))]
    let reparse = false;
    if reparse || !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refusing non-regular file or symlink: {}", path.display()),
        ));
    }
    Ok(file)
}

/// Read a regular file without following symlinks, failing if its size exceeds `max_bytes`.
pub fn read_regular_file_bounded(path: &Path, max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = open_regular_file_no_follow(path)?;
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    file.take(limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} exceeds maximum size of {} bytes",
                path.display(),
                max_bytes
            ),
        ));
    }
    Ok(buf)
}

/// Read a UTF-8 regular file without following symlinks, failing if its size exceeds `max_bytes`.
pub fn read_regular_file_bounded_utf8(path: &Path, max_bytes: usize) -> std::io::Result<String> {
    let bytes = read_regular_file_bounded(path, max_bytes)?;
    String::from_utf8(bytes).map_err(|err| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not valid UTF-8: {err}", path.display()),
        )
    })
}

#[cfg(test)]
#[path = "fs_bounded_tests.rs"]
pub(crate) mod tests;
