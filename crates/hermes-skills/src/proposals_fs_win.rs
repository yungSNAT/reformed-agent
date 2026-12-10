//! Windows kernel handle-anchored (`NtCreateFile`) and explicit reparse-point-free primitives.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};

use super::{ensure_dir_durable, next_temp_name, SkillMutationLock, LOCKS_SUBDIR};
use crate::proposals::ProposalError;

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

const FILE_READ_DATA: u32 = 0x0000_0001;
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_SHARE_ALL: u32 = 0x0000_0007;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_REPARSE_POINT_NT: u32 = 0x0020_0000;

const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003A_u32 as i32;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: *mut c_void,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: i32,
    information: usize,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtOpenFile(
        file_handle: *mut *mut c_void,
        desired_access: u32,
        object_attributes: *const ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        share_access: u32,
        open_options: u32,
    ) -> i32;
}

fn open_root_dir_handle(path: &Path) -> Result<File, ProposalError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_dir() {
        return Err(ProposalError::UnsafeFile(format!(
            "root directory is a reparse point or non-directory: {}",
            path.display()
        )));
    }
    Ok(file)
}

fn reject_reparse_component(path: &Path) -> Result<(), ProposalError> {
    match fs::symlink_metadata(path) {
        Ok(meta)
            if meta.file_type().is_symlink()
                || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 =>
        {
            Err(ProposalError::UnsafeFile(format!(
                "reparse point rejected at {}",
                path.display()
            )))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ProposalError::Io(err.to_string())),
    }
}

fn open_relative_handle(
    parent: &File,
    name: &str,
    want_dir: bool,
) -> Result<Option<File>, ProposalError> {
    let utf16: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
    let byte_len = u16::try_from(utf16.len().saturating_mul(2))
        .map_err(|_| ProposalError::UnsafeFile("entry name too long".into()))?;
    let ustr = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: utf16.as_ptr(),
    };
    let oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &ustr,
        attributes: 0,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    let mut handle: *mut c_void = std::ptr::null_mut();
    let kind_flag = if want_dir {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let options = FILE_OPEN_REPARSE_POINT_NT | FILE_SYNCHRONOUS_IO_NONALERT | kind_flag;
    // SAFETY: all pointers reference valid stack values for the duration of NtOpenFile.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &oa,
            &mut iosb,
            FILE_SHARE_ALL,
            options,
        )
    };
    if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status < 0 || handle.is_null() {
        return Err(ProposalError::UnsafeFile(format!(
            "cannot open relative handle '{name}' (NTSTATUS 0x{:08x})",
            status as u32
        )));
    }
    // SAFETY: handle is a valid kernel handle newly opened by NtCreateFile.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let file = unsafe { File::from_raw_handle(handle as RawHandle) };
    let meta = file.metadata()?;
    let is_reparse = (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
    let type_ok = if want_dir {
        meta.file_type().is_dir()
    } else {
        meta.file_type().is_file()
    };
    if is_reparse || !type_ok {
        return Err(ProposalError::UnsafeFile(format!(
            "reparse point or unexpected type rejected: {name}"
        )));
    }
    Ok(Some(file))
}

pub(super) fn verify_dir_no_symlink(dir: &Path) -> Result<PathBuf, ProposalError> {
    let _handle = open_root_dir_handle(dir)?;
    fs::canonicalize(dir).map_err(|e| ProposalError::Io(e.to_string()))
}

pub(super) fn acquire_skill_mutation_lock(
    skills_root: &Path,
    skill_id: &str,
) -> Result<SkillMutationLock, ProposalError> {
    let canon_root = verify_dir_no_symlink(skills_root)?;
    let locks_dir = canon_root.join(LOCKS_SUBDIR);
    reject_reparse_component(&locks_dir)?;
    ensure_dir_durable(Some(&locks_dir))?;
    let _locks_handle = open_root_dir_handle(&locks_dir)?;
    let lock_path = locks_dir.join(format!("{skill_id}.lock"));
    reject_reparse_component(&lock_path)?;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&lock_path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "lock path is a reparse point or non-regular file: {}",
            lock_path.display()
        )));
    }
    file.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => ProposalError::LockBusy(lock_path),
        std::fs::TryLockError::Error(io) => ProposalError::Io(io.to_string()),
    })?;
    Ok(SkillMutationLock::from_locked_file(file))
}

pub(super) fn open_regular_nofollow_contained(
    root: &Path,
    rel_components: &[&str],
) -> Result<Option<File>, ProposalError> {
    if rel_components.is_empty() {
        return Err(ProposalError::UnsafeFile("empty relative path".into()));
    }
    let mut cur = open_root_dir_handle(root)?;
    for comp in &rel_components[..rel_components.len() - 1] {
        let Some(next) = open_relative_handle(&cur, comp, true)? else {
            return Ok(None);
        };
        cur = next;
    }
    open_relative_handle(&cur, rel_components[rel_components.len() - 1], false)
}

fn resolve_contained_target_dir(
    root: &Path,
    rel_dir: Option<&str>,
) -> Result<PathBuf, ProposalError> {
    let canon_root = verify_dir_no_symlink(root)?;
    match rel_dir {
        Some(sub) => {
            let sub_path = canon_root.join(sub);
            reject_reparse_component(&sub_path)?;
            ensure_dir_durable(Some(&sub_path))?;
            let canon_sub = verify_dir_no_symlink(&sub_path)?;
            if !canon_sub.starts_with(&canon_root) {
                return Err(ProposalError::UnsafeFile(format!(
                    "target directory escapes root: {}",
                    sub_path.display()
                )));
            }
            Ok(canon_sub)
        }
        None => Ok(canon_root),
    }
}

pub(super) fn write_atomic_no_replace(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    already_exists_id: &str,
    bytes: &[u8],
) -> Result<(), ProposalError> {
    let target_dir = resolve_contained_target_dir(root, rel_dir)?;
    let dest = target_dir.join(file_name);
    reject_reparse_component(&dest)?;
    let tmp = target_dir.join(next_temp_name());
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Err(err) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(ProposalError::Io(err.to_string()));
    }
    drop(f);
    let link_res = fs::hard_link(&tmp, &dest);
    let _ = fs::remove_file(&tmp);
    match link_res {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(ProposalError::AlreadyExists(already_exists_id.to_owned()))
        }
        Err(err) => Err(ProposalError::Io(err.to_string())),
    }
}

pub(super) fn write_atomic_replace_contained(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, ProposalError> {
    let target_dir = resolve_contained_target_dir(root, rel_dir)?;
    let dest = target_dir.join(file_name);
    reject_reparse_component(&dest)?;
    let tmp = target_dir.join(next_temp_name());
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Err(err) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(ProposalError::Io(err.to_string()));
    }
    drop(f);
    reject_reparse_component(&dest)?;
    let mut last_err = None;
    for attempt in 0..8 {
        match fs::rename(&tmp, &dest) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && attempt < 7 => {
                last_err = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp);
                return Err(ProposalError::Io(err.to_string()));
            }
        }
    }
    if let Some(err) = last_err {
        let _ = fs::remove_file(&tmp);
        return Err(ProposalError::Io(err.to_string()));
    }
    Ok(dest)
}

pub(super) fn sync_parent_dir(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}
