// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Read-only, handle-pinned, no-follow directory inspection.
//!
//! Opens existing directories without creating them or changing permissions,
//! and opens child directories, `.lock` files, and candidate regular files
//! strictly relative to the pinned directory handle so pathname swaps cannot
//! redirect inspection.

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::time::SystemTime;

/// Entry kind observed without following symlinks or reparse points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedEntryKind {
    RegularFile,
    Directory,
    Other,
}

/// One entry listed from a [`PinnedDir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDirEntry {
    pub name: OsString,
    pub kind: PinnedEntryKind,
}

/// Entry metadata observed without following symlinks or reparse points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedEntryStat {
    pub name: OsString,
    pub kind: PinnedEntryKind,
    pub is_link: bool,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// Result of opening a directory without following symlinks or reparse points.
pub enum PinnedDirOpen {
    Opened(PinnedDir),
    Missing,
    Link,
    Other(io::Error),
}

fn validate_single_os_name(name: &OsStr) -> io::Result<()> {
    let bytes = name.as_encoded_bytes();
    let invalid = bytes.is_empty()
        || bytes == b"."
        || bytes == b".."
        || bytes.iter().any(|&b| matches!(b, b'/' | 0))
        || (cfg!(windows) && bytes.contains(&b'\\'));
    if invalid {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned child name must be a single path component",
        ));
    }
    Ok(())
}

/// Whether a listed entry is a link. In a tree opened by [`PinnedDir::open_tree`] that is only a
/// reparse point that names another file, as a OneDrive folder is a reparse point too.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_reparse_link(attributes: u32, reparse_tag: u32, tree: bool) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        && (!tree || crate::file_identity::is_name_surrogate(reparse_tag))
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

pub use imp::PinnedDir;

impl PinnedDir {
    pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
        use std::io::Read;

        let mut bytes = Vec::new();
        self.open_regular_file(OsStr::new(name))?
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Open the root of a tree to index, such as a workspace. The root and the folders opened
    /// from it may not be links, but the folders above it need not be listable. Reparse points
    /// that name no other file can be read, and a listing leaves out entries it cannot inspect.
    pub fn open_tree(path: &std::path::Path) -> io::Result<Option<Self>> {
        // A trailing separator would make the open follow a link at the root.
        Self::open_root(path.components().as_path(), true)
    }

    /// Pin each component of the configured home. A no-follow open of the
    /// complete path would still follow a symlink or junction in its ancestors.
    pub fn open_existing_checked(path: &std::path::Path) -> PinnedDirOpen {
        use std::path::Path;

        if path.as_os_str().is_empty() {
            return PinnedDirOpen::Missing;
        }
        // Keep the drive or UNC root on Windows. Relative paths start at the cwd.
        let anchor = path
            .ancestors()
            .last()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        Self::open_from_anchor(anchor, path.components())
    }

    fn open_from_anchor(
        anchor: &std::path::Path,
        components: std::path::Components<'_>,
    ) -> PinnedDirOpen {
        use std::path::Component;

        let mut dir = match Self::open_existing(anchor) {
            Ok(Some(dir)) => dir,
            Ok(None) => return PinnedDirOpen::Missing,
            Err(err) => return PinnedDirOpen::Other(err),
        };
        for component in components {
            match component {
                Component::Prefix(_) | Component::RootDir | Component::CurDir => continue,
                Component::Normal(name) => match dir.open_child_dir_checked(name) {
                    PinnedDirOpen::Opened(child) => dir = child,
                    failed => return failed,
                },
                Component::ParentDir => {
                    return PinnedDirOpen::Other(io::Error::new(
                        ErrorKind::InvalidInput,
                        "expected a home path without parent components",
                    ))
                }
            }
        }
        PinnedDirOpen::Opened(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_dir_inspects_existing_entries_without_creating_or_following_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert!(PinnedDir::open_existing(&missing).unwrap().is_none());
        assert!(!missing.exists());

        let file_path = tmp.path().join("not-a-dir");
        std::fs::write(&file_path, b"hi").unwrap();
        assert!(PinnedDir::open_existing(&file_path).is_err());

        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.open_child_dir("missing").unwrap().is_none());
        assert!(root.open_child_dir("../escape").is_err());
        assert!(root.open_child_dir("not-a-dir").is_err());
        assert!(root.lock_existing_regular_file(".lock").unwrap().is_none());
        assert!(!tmp.path().join(".lock").exists());

        std::fs::write(tmp.path().join(".lock"), b"").unwrap();
        let lock = root.lock_existing_regular_file(".lock").unwrap().unwrap();
        drop(lock);

        let child_dir = tmp.path().join("sub");
        std::fs::create_dir(&child_dir).unwrap();
        assert!(root.lock_existing_regular_file("sub").is_err());
        assert!(root.read_regular_file("sub").is_err());
        assert!(root.read_regular_file("missing").is_err());
        assert_eq!(root.read_regular_file("not-a-dir").unwrap(), b"hi");
        assert!(root.open_child_dir("sub").unwrap().is_some());

        let (e1, e2) = std::thread::scope(|s| {
            let t1 = s.spawn(|| root.list_entries().unwrap());
            let t2 = s.spawn(|| root.list_entries().unwrap());
            (t1.join().unwrap(), t2.join().unwrap())
        });
        for entries in [e1, e2] {
            assert!(entries
                .iter()
                .any(|e| e.name == "sub" && e.kind == PinnedEntryKind::Directory));
            assert!(entries
                .iter()
                .any(|e| e.name == "not-a-dir" && e.kind == PinnedEntryKind::RegularFile));
        }
    }

    #[test]
    fn checked_open_handles_relative_and_invalid_roots() {
        use std::path::Path;
        let tmp = tempfile::tempdir().unwrap();
        let anchor = tmp.path().join("anchor");
        let components = Path::new("child").components();
        assert!(matches!(
            PinnedDir::open_from_anchor(&anchor, components.clone()),
            PinnedDirOpen::Missing
        ));
        std::fs::write(&anchor, b"file").unwrap();
        assert!(matches!(
            PinnedDir::open_from_anchor(&anchor, components),
            PinnedDirOpen::Other(_)
        ));
        assert!(matches!(
            PinnedDir::open_existing_checked(Path::new("")),
            PinnedDirOpen::Missing
        ));
        assert!(matches!(
            PinnedDir::open_existing_checked(Path::new(".")),
            PinnedDirOpen::Opened(_)
        ));
        assert!(matches!(PinnedDir::open_existing_checked(Path::new("..")),
            PinnedDirOpen::Other(err) if err.kind() == ErrorKind::InvalidInput));
    }

    #[test]
    fn pinned_dir_checked_open_and_stats_cover_all_outcomes() {
        let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        assert!(matches!(
            PinnedDir::open_existing_checked(&tmp.path().join("missing")),
            PinnedDirOpen::Missing
        ));
        let file_path = tmp.path().join("file.txt");
        std::fs::write(&file_path, b"hi").unwrap();
        let subsecond = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(500);
        std::fs::File::create(tmp.path().join("subsecond"))
            .unwrap()
            .set_modified(subsecond)
            .unwrap();
        let modified = SystemTime::UNIX_EPOCH - std::time::Duration::from_millis(1500);
        std::fs::File::options()
            .write(true)
            .open(&file_path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::create_dir(tmp.path().join("sub")).unwrap();

        for path in [file_path.as_path(), tmp.path()] {
            let opened = PinnedDir::open_existing_checked(path);
            let PinnedDirOpen::Opened(root) = opened else {
                assert_eq!(path, file_path);
                assert!(matches!(opened, PinnedDirOpen::Other(_)));
                continue;
            };
            assert_eq!(path, tmp.path());
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("missing")),
                PinnedDirOpen::Missing
            ));
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("bad\0name")),
                PinnedDirOpen::Other(_)
            ));
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("file.txt")),
                PinnedDirOpen::Other(_)
            ));
            assert!(matches!(
                root.open_child_dir_checked(OsStr::new("sub")),
                PinnedDirOpen::Opened(_)
            ));
            let stats = root.list_entries_with_stats().unwrap();
            assert!(stats
                .iter()
                .any(|e| e.name == "subsecond" && e.modified == Some(subsecond)));
            assert!(stats.iter().any(|e| {
                e.name == "file.txt" && e.len == 2 && !e.is_link && e.modified == Some(modified)
            }));
        }
    }

    #[test]
    fn validate_single_os_name_rejects_empty_dots_separators_and_nul() {
        assert_eq!(
            validate_single_os_name(OsStr::new("a\\b")).is_err(),
            cfg!(windows)
        );
        for bad in ["", ".", "..", "a/b", "bad\0name"] {
            let err = validate_single_os_name(OsStr::new(bad)).expect_err(bad);
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
        }
        assert!(validate_single_os_name(OsStr::new("valid-file.txt")).is_ok());
    }

    #[test]
    fn only_name_surrogates_are_links_in_a_tree() {
        const REPARSE: u32 = 0x400;
        const DIRECTORY: u32 = 0x10;
        // IO_REPARSE_TAG_SYMLINK and _MOUNT_POINT (junctions).
        for tag in [0xA000_000C, 0xA000_0003] {
            assert!(is_reparse_link(DIRECTORY | REPARSE, tag, true));
            assert!(is_reparse_link(DIRECTORY | REPARSE, tag, false));
            // Without the attribute the field holds a size, not a tag.
            assert!(!is_reparse_link(DIRECTORY, tag, true));
            assert!(!is_reparse_link(DIRECTORY, tag, false));
        }
        // IO_REPARSE_TAG_CLOUD_6 (OneDrive) and _DEDUP.
        for tag in [0x9000_601A, 0x8000_0013] {
            assert!(!is_reparse_link(DIRECTORY | REPARSE, tag, true));
            assert!(is_reparse_link(DIRECTORY | REPARSE, tag, false));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tree_opens_below_an_unlistable_folder_but_not_through_a_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        symlink(&root, tmp.path().join("link")).unwrap();
        symlink(tmp.path(), root.join("up")).unwrap();
        let mode = |bits| {
            let permissions = std::fs::Permissions::from_mode(bits);
            std::fs::set_permissions(tmp.path(), permissions).unwrap();
        };
        mode(0o311);
        let opened = PinnedDir::open_tree(&root);
        let links = ["link", "link/", "link/."].map(|n| PinnedDir::open_tree(&tmp.path().join(n)));
        let missing = PinnedDir::open_tree(&tmp.path().join("missing"));
        mode(0o700);
        let tree = opened.unwrap().unwrap();
        assert!(links.iter().all(Result::is_err));
        assert!(missing.unwrap().is_none());
        assert!(matches!(
            tree.open_child_dir_checked(OsStr::new("up")),
            PinnedDirOpen::Link
        ));
    }

    #[cfg(unix)]
    #[test]
    fn pinned_dir_unix_rejects_symlinks_and_covers_fdopendir_and_readdir_errors() {
        use std::os::unix::io::IntoRawFd;

        let tmp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let child = PinnedDir::open_existing(&outside).unwrap().unwrap();
        for invalid in [link.as_os_str(), OsStr::new("../link")] {
            assert!(matches!(child.open_child_dir_checked(invalid),
                PinnedDirOpen::Other(err) if err.kind() == ErrorKind::InvalidInput));
        }
        assert!(PinnedDir::open_existing(&link).is_err());
        assert!(matches!(
            PinnedDir::open_existing_checked(&link),
            PinnedDirOpen::Link
        ));
        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.open_child_dir("link").is_err());
        assert!(matches!(
            root.open_child_dir_checked(OsStr::new("link")),
            PinnedDirOpen::Link
        ));
        assert!(root.read_regular_file("link").is_err());
        assert!(root.lock_existing_regular_file("link").is_err());
        let file = outside.join("file");
        std::fs::write(&file, b"outside").unwrap();
        std::os::unix::fs::symlink(file, tmp.path().join("file-link")).unwrap();
        assert!(root.open_regular_file(OsStr::new("file-link")).is_err());
        let entries = root.list_entries_with_stats().unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "link" && e.kind == PinnedEntryKind::Other && e.is_link));

        let raw_fd = std::fs::File::open(tmp.path()).unwrap().into_raw_fd();
        assert!(unix::RawDirGuard::from_raw(raw_fd, std::ptr::null_mut()).is_err());
        assert!(unix::finish_readdir(Vec::<PinnedEntryStat>::new(), libc::EIO).is_err());
    }
}
