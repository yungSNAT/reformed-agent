// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Bounded reads of user files and stores: a regular file only, never more than a limit.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

#[cfg(unix)]
use rustix::fs::OFlags;

/// Open a private store without following links, waiting for FIFO writers or leaking the descriptor.
#[cfg(unix)]
pub(crate) const PRIVATE_OPEN_FLAGS: libc::c_int = OFlags::NOFOLLOW
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC)
    .bits()
    .cast_signed();

/// Up to `max_bytes` of `reader`; `InvalidData` when it holds more.
pub(crate) fn read_bounded(reader: impl Read, max_bytes: usize) -> io::Result<Vec<u8>> {
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let mut raw = Vec::new();
    reader.take(limit.saturating_add(1)).read_to_end(&mut raw)?;
    if raw.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "file exceeds size limit",
        ));
    }
    Ok(raw)
}

/// Opens `path` for reading, following a link as the rest of the product reads these files
/// (dotfile managers and home-manager link them), and refuses anything but a regular file. On
/// Unix the open does not wait for a writer, so a FIFO is refused rather than hanging the read.
fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

/// The UTF-8 text of the regular file at `path` (a link is followed), up to `max_bytes`.
pub(crate) fn read_bounded_string(path: &Path, max_bytes: usize) -> io::Result<String> {
    let raw = read_bounded(open_regular(path)?, max_bytes)?;
    String::from_utf8(raw).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_up_to_the_limit_and_refuses_more_non_utf8_and_folders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("file");
        std::fs::write(&path, "abcd").expect("write file");
        assert_eq!(
            read_bounded_string(&path, 4).expect("exactly the limit"),
            "abcd"
        );
        let err = read_bounded_string(&path, 3).expect_err("over the limit");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        std::fs::write(&path, [0xff, 0xfe]).expect("write invalid utf8");
        let err = read_bounded_string(&path, 64).expect_err("invalid utf8");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        assert!(read_bounded_string(dir.path(), 64).is_err());
        let err = read_bounded_string(&dir.path().join("missing"), 64).expect_err("missing");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn follows_a_link_to_a_regular_file_and_refuses_a_fifo_without_waiting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target");
        std::fs::write(&target, "linked").expect("write target");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert_eq!(
            read_bounded_string(&link, 64).expect("linked file"),
            "linked"
        );

        let fifo = dir.path().join("fifo");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("spawn mkfifo");
        assert!(status.success(), "mkfifo failed");
        assert!(read_bounded_string(&fifo, 64).is_err());
        std::os::unix::fs::symlink(&fifo, dir.path().join("fifo-link")).expect("symlink fifo");
        assert!(read_bounded_string(&dir.path().join("fifo-link"), 64).is_err());
    }
}
