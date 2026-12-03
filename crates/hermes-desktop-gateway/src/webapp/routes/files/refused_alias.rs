//! Aliases of refused trees that pathname and folder-identity checks miss: a hard link of a file
//! inside a refused folder, and (on Linux) a mount of part of one.

use std::ffi::{CStr, OsStr};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, Dir, FileType, OFlags};

use super::fs::{fd_real_path, open_dir_walk, openat, stat_id};
use super::git_validate::{path_overlaps_refused_mount, MountSnapshot};
use super::roots::{DevIno, RefusedEntry};

/// The most entries a walk of the refused trees inspects, and how deep it goes, before it fails.
const MAX_REFUSED_TREE_ENTRIES: usize = 100_000;
const MAX_REFUSED_TREE_DEPTH: usize = 64;
/// How long one direct read may spend walking the refused trees.
const DIRECT_WALK_BUDGET: Duration = Duration::from_secs(2);

struct TreeWalk {
    ids: Vec<DevIno>,
    visited: usize,
    deadline: Instant,
}

impl TreeWalk {
    fn dir(&mut self, fd: BorrowedFd<'_>, depth: usize) -> Option<()> {
        let stream = openat(fd, OsStr::new("."), OFlags::RDONLY | OFlags::DIRECTORY).ok()?;
        for entry in Dir::new(stream).ok()? {
            self.entry(fd, entry.ok()?.file_name(), depth)?;
        }
        Some(())
    }

    fn entry(&mut self, dir: BorrowedFd<'_>, name: &CStr, depth: usize) -> Option<()> {
        if matches!(name.to_bytes(), b"." | b"..") {
            return Some(());
        }
        self.visited += 1;
        let within = self.visited <= MAX_REFUSED_TREE_ENTRIES && depth < MAX_REFUSED_TREE_DEPTH;
        (within && Instant::now() < self.deadline).then_some(())?;
        let st = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        match FileType::from_raw_mode(st.st_mode) {
            FileType::Directory => {
                let flags = OFlags::RDONLY | OFlags::DIRECTORY;
                let sub = openat(dir, OsStr::from_bytes(name.to_bytes()), flags).ok()?;
                self.dir(sub.as_fd(), depth + 1)
            }
            FileType::RegularFile if st.st_nlink > 1 => {
                self.ids.push(stat_id(&st));
                Some(())
            }
            _ => Some(()),
        }
    }
}

/// The identities of the multiply-linked regular files under the refused folders, walked without
/// following links: a hard link to one shows refused bytes under another name, and a file with 1
/// link has no other name. Every device is walked, as overlayfs reports a file's and its folder's
/// devices differently. `None` when a walk fails or passes its limits or `deadline`, so callers
/// refuse.
pub(crate) fn linked_refused_tree_ids(
    refused: &[RefusedEntry],
    deadline: Instant,
) -> Option<Vec<DevIno>> {
    let mut walk = TreeWalk {
        ids: Vec::new(),
        visited: 0,
        deadline,
    };
    let dirs = refused.iter().filter(|r| !r.is_file);
    for (path, id) in dirs.filter_map(|r| Some((&r.path, r.dev_ino?))) {
        let fd = open_dir_walk(path).ok()?;
        (stat_id(&rustix::fs::fstat(&fd).ok()?) == id).then_some(())?;
        walk.dir(fd.as_fd(), 0)?;
    }
    Some(walk.ids)
}

/// Whether an opened folder or file aliases a refused tree: it sits in a mount of part of one, or
/// it is the multiply-linked regular file `linked` whose identity is in one or cannot be ruled out
/// of one. A folder is checked as itself only: a listing shows its own entries, and each is
/// checked again when opened.
pub(crate) fn opened_alias_refused(
    fd: BorrowedFd<'_>,
    linked: Option<DevIno>,
    refused: &[RefusedEntry],
    mounts: &MountSnapshot,
) -> bool {
    fd_real_path(fd).is_none_or(|real| path_overlaps_refused_mount(&real, false, refused, mounts))
        || linked.is_some_and(|id| {
            linked_refused_tree_ids(refused, Instant::now() + DIRECT_WALK_BUDGET)
                .is_none_or(|ids| ids.contains(&id))
        })
}
