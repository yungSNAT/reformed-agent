//! The Windows walk for [`super::resolve`]: every component after the volume root is opened
//! inside the handle of the folder before it.

use std::path::{Component, Path, PathBuf};

use super::{check_safe_path, has_dir_suffix, Refused, MAX_SYMLINK_DEPTH};

fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn open_dir_pinned(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    // Omit `FILE_SHARE_DELETE` so NTFS blocks rename/replacement whilst ancestor handles stay open.
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

/// Opens `name`, one path component, inside the directory `dir` refers to, as `openat` does on
/// Unix: the name is looked up in that directory object, whatever its path now leads to, and a
/// link at `name` is opened itself (`FILE_OPEN_REPARSE_POINT`), not followed. It is not shared
/// for delete, so whilst held it cannot be renamed away, and the folder holding it is not empty
/// and so cannot become a reparse point.
fn open_windows_child(dir: &std::fs::File, name: &std::ffi::OsStr) -> Option<std::fs::File> {
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        NtCreateFile, FILE_OPEN, FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows_sys::Win32::Foundation::{OBJ_CASE_INSENSITIVE, UNICODE_STRING};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    let mut wide: Vec<u16> = name.encode_wide().collect();
    let bytes = u16::try_from(wide.len() * 2).ok()?;
    let object_name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: u32::try_from(std::mem::size_of::<OBJECT_ATTRIBUTES>()).ok()?,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &object_name,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..OBJECT_ATTRIBUTES::default()
    };
    let mut handle = std::ptr::null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer refers to a local that outlives the call, and `dir` stays open.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            FILE_GENERIC_READ,
            &attributes,
            &mut status,
            std::ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if result < 0 {
        return None;
    }
    // SAFETY: a success status means `handle` is a new open handle that nothing else owns.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

fn expand_windows_link(
    cur: &mut PathBuf,
    raw: &str,
    hops: &mut usize,
    tail: &Path,
) -> Result<Option<PathBuf>, Refused> {
    let Ok(target) = std::fs::read_link(cur.as_path()) else {
        return Ok(None);
    };
    if tail.as_os_str().is_empty() && has_dir_suffix(&target) {
        return Ok(None);
    }
    *hops += 1;
    if *hops > MAX_SYMLINK_DEPTH {
        return Ok(None);
    }
    check_safe_path(&target, raw)?;
    cur.pop();
    let next = cur.join(target);
    Ok(Some(if tail.as_os_str().is_empty() {
        next
    } else {
        next.join(tail)
    }))
}

/// Walks `path` component by component on Windows. Only the volume root is opened by its path;
/// every other component is opened inside the handle of the directory before it
/// ([`open_windows_child`]), so turning a checked directory into a junction or symlink, or
/// replacing it, cannot redirect the walk: the next lookup still happens in the directory object
/// already checked (a directory must be empty to become a junction, so the lookup then finds
/// nothing). A link the walk meets is read by its full path whilst it and its ancestors stay
/// held: none can be renamed away, and each folder holds a held entry, so none can become a
/// reparse point; that path therefore leads through the folders checked. Names Win32 would
/// rewrite (a trailing `.` or space) are refused before the walk ([`check_safe_path`]), so the
/// path names what the walk opened. Every target is checked and walked afresh from its root.
pub(super) fn open_target(path: &Path, raw: &str) -> Result<Option<std::fs::File>, Refused> {
    let mut work = path.to_path_buf();
    let mut hops = 0usize;
    'walk: loop {
        if has_dir_suffix(&work) {
            return Ok(None);
        }
        let mut cur = PathBuf::new();
        let mut pinned: Vec<std::fs::File> = Vec::new();
        let mut parts = work.components().peekable();
        while let Some(part) = parts.next() {
            match part {
                Component::ParentDir => {
                    cur.pop();
                    if pinned.len() > 1 {
                        pinned.pop();
                    }
                }
                Component::Normal(name) => {
                    if pinned.is_empty() {
                        let Ok(root) = open_dir_pinned(&cur) else {
                            return Ok(None);
                        };
                        pinned.push(root);
                    }
                    cur.push(name);
                    let is_leaf = parts.peek().is_none();
                    let parent = pinned.last().expect("the root is pinned");
                    let Some(handle) = open_windows_child(parent, name) else {
                        return Ok(None);
                    };
                    let Ok(meta) = handle.metadata() else {
                        return Ok(None);
                    };
                    if is_reparse_point(&meta) {
                        let tail: PathBuf = parts.collect();
                        // The ancestors stay pinned whilst the link is read by its full path.
                        let next = expand_windows_link(&mut cur, raw, &mut hops, &tail);
                        drop((handle, pinned));
                        let Some(next) = next? else {
                            return Ok(None);
                        };
                        work = next;
                        continue 'walk;
                    }
                    if is_leaf {
                        return Ok(meta.is_file().then_some(handle));
                    }
                    if !meta.is_dir() {
                        return Ok(None);
                    }
                    pinned.push(handle);
                }
                other => cur.push(other.as_os_str()),
            }
        }
        return Ok(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder the walk holds, then moved away with a junction to another folder put in its place,
    /// does not redirect the walk: the next component is looked up in the folder already opened,
    /// not where its path now leads. Turning a held, emptied folder into a junction in place is the
    /// same case: the lookup stays in the original folder, which is then empty.
    #[test]
    fn a_junction_swapped_in_for_a_walked_folder_does_not_redirect_the_walk() {
        use std::ffi::OsStr;
        use std::io::Read as _;
        use std::os::windows::fs::OpenOptionsExt as _;
        let folder = tempfile::tempdir().unwrap();
        let checked = folder.path().join("checked");
        let other = folder.path().join("other");
        std::fs::create_dir(&checked).unwrap();
        std::fs::create_dir(&other).unwrap();
        std::fs::write(checked.join("shot.png"), b"checked").unwrap();
        std::fs::write(other.join("shot.png"), b"other").unwrap();
        // Held as the walk holds a folder, but shared for delete so the test can move it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS)
            .open(&checked)
            .unwrap();
        std::fs::rename(&checked, folder.path().join("moved")).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&checked)
            .arg(&other)
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed");
        assert_eq!(std::fs::read(checked.join("shot.png")).unwrap(), b"other");

        let mut leaf = open_windows_child(&held, OsStr::new("shot.png")).unwrap();
        let mut bytes = Vec::new();
        leaf.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"checked");
        assert!(open_windows_child(&held, OsStr::new("absent.png")).is_none());
    }

    /// A held entry, file or folder, cannot be renamed away, so the folder holding it stays
    /// non-empty and cannot be turned into a junction whilst a link is read by its path.
    #[test]
    fn a_held_entry_cannot_be_renamed_away() {
        use std::ffi::OsStr;
        use std::os::windows::fs::OpenOptionsExt as _;
        let folder = tempfile::tempdir().unwrap();
        let parent = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder.path())
            .unwrap();
        std::fs::create_dir(folder.path().join("inner")).unwrap();
        std::fs::write(folder.path().join("shot.png"), b"shot").unwrap();
        let away = tempfile::tempdir().unwrap();
        for name in ["shot.png", "inner"] {
            let held = open_windows_child(&parent, OsStr::new(name)).unwrap();
            assert!(
                std::fs::rename(folder.path().join(name), away.path().join(name)).is_err(),
                "{name}"
            );
            drop(held);
            std::fs::rename(folder.path().join(name), away.path().join(name)).unwrap();
        }
    }
}
