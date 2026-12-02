use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, FileType, CWD};

use super::fs::stat_id;
use super::roots::{
    has_refused_ancestor_id, is_refused_dev_ino, same_root_prefix, DevIno, RefusedEntry,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MountInfo {
    pub(crate) dev: u64,
    pub(crate) root: PathBuf,
    pub(crate) mount_point: PathBuf,
}

fn unescape_mount_field(raw: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        if raw[i] == b'\\'
            && i + 3 < raw.len()
            && raw[i + 1..i + 4].iter().all(|b| matches!(b, b'0'..=b'7'))
        {
            let v = (raw[i + 1] - b'0') * 64 + (raw[i + 2] - b'0') * 8 + (raw[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    PathBuf::from(OsString::from_vec(out))
}

pub(crate) fn parse_mountinfo(bytes: &[u8]) -> Option<Vec<MountInfo>> {
    let mut out = Vec::new();
    for line in bytes.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let mut cols = line.split(|&b| b == b' ');
        let (_, _, dev_raw, root_raw, mp_raw) = (
            cols.next()?,
            cols.next()?,
            cols.next()?,
            cols.next()?,
            cols.next()?,
        );
        if !cols.any(|f| f == b"-") {
            return None;
        }
        let dev_str = std::str::from_utf8(dev_raw).ok()?;
        let (maj_s, min_s) = dev_str.split_once(':')?;
        let dev = rustix::fs::makedev(maj_s.parse().ok()?, min_s.parse().ok()?);
        out.push(MountInfo {
            dev,
            root: unescape_mount_field(root_raw),
            mount_point: unescape_mount_field(mp_raw),
        });
    }
    Some(out)
}

pub(crate) fn read_self_mountinfo() -> Option<Vec<MountInfo>> {
    std::fs::read("/proc/self/mountinfo")
        .ok()
        .and_then(|bytes| parse_mountinfo(&bytes))
}

fn longest_covering_mount<'a>(
    path: &Path,
    mounts: &'a [MountInfo],
    icase: bool,
) -> Option<&'a MountInfo> {
    mounts
        .iter()
        .filter(|m| same_root_prefix(path, &m.mount_point, icase))
        .max_by_key(|m| m.mount_point.as_os_str().len())
}

fn fs_internal_path(path: &Path, mount: &MountInfo) -> PathBuf {
    let skip = mount.mount_point.components().count();
    let mut out = mount.root.clone();
    for part in path.components().skip(skip) {
        if let Component::Normal(seg) = part {
            out.push(seg);
        }
    }
    out
}

fn fs_subtree_overlaps(
    dev: u64,
    fs_path: &Path,
    is_dir: bool,
    refused: &[RefusedEntry],
    mounts: &[MountInfo],
) -> bool {
    let dev_i = i128::from(dev);
    refused.iter().any(|r| {
        let Some(rm) = longest_covering_mount(&r.path, mounts, r.case_insensitive) else {
            return true;
        };
        if r.dev_ino.is_some_and(|(d, _)| d == dev_i && rm.dev != dev) {
            return true;
        }
        rm.dev == dev && {
            let r_fs = fs_internal_path(&r.path, rm);
            same_root_prefix(fs_path, &r_fs, r.case_insensitive)
                || (is_dir && same_root_prefix(&r_fs, fs_path, r.case_insensitive))
        }
    })
}

fn submount_overlaps_refused(
    sub: &MountInfo,
    refused: &[RefusedEntry],
    refused_ids: &[DevIno],
    mounts: &[MountInfo],
) -> bool {
    if refused.iter().any(|r| {
        same_root_prefix(&sub.mount_point, &r.path, r.case_insensitive)
            || same_root_prefix(&r.path, &sub.mount_point, r.case_insensitive)
    }) {
        return true;
    }
    let Ok(st) = rustix::fs::statat(CWD, &sub.mount_point, AtFlags::SYMLINK_NOFOLLOW) else {
        return true;
    };
    is_refused_dev_ino(stat_id(&st), refused_ids)
        || has_refused_ancestor_id(&sub.mount_point, None, refused_ids)
        || fs_subtree_overlaps(
            sub.dev,
            &sub.root,
            FileType::from_raw_mode(st.st_mode) == FileType::Directory,
            refused,
            mounts,
        )
}

/// Checks `/proc/self/mountinfo` so a Landlock-granted directory or file cannot expose a refused
/// path or filesystem subtree via bind mounts or mount aliases. Fails closed if `mountinfo` is
/// unavailable when `refused` is non-empty.
pub(crate) fn mount_overlaps_refused(
    granted: &Path,
    is_dir: bool,
    refused: &[RefusedEntry],
    mountinfo: Option<&[MountInfo]>,
) -> bool {
    if refused.is_empty() {
        return false;
    }
    let Some(mounts) = mountinfo else {
        return true;
    };
    let Some(active) = longest_covering_mount(granted, mounts, false) else {
        return true;
    };
    let granted_fs = fs_internal_path(granted, active);
    if fs_subtree_overlaps(active.dev, &granted_fs, is_dir, refused, mounts) {
        return true;
    }
    let refused_ids: Vec<DevIno> = refused.iter().filter_map(|r| r.dev_ino).collect();
    is_dir
        && mounts.iter().any(|sub| {
            sub.mount_point != granted
                && same_root_prefix(&sub.mount_point, granted, false)
                && submount_overlaps_refused(sub, refused, &refused_ids, mounts)
        })
}
