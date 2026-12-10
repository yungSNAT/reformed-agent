//! Windows kernel handle-anchored (`NtCreateFile` + `NtSetInformationFile` + `SetFileInformationByHandle`) primitives.

use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FileLinkInformation, FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_CREATE,
    FILE_DIRECTORY_FILE, FILE_LINK_INFORMATION, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
    FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    HANDLE, STATUS_ACCESS_DENIED, STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_OBJECT_PATH_NOT_FOUND, STATUS_SHARING_VIOLATION, UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_DATA,
    SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use super::{next_temp_name, SkillMutationLock, LOCKS_SUBDIR};
use crate::proposals::ProposalError;

const FILE_SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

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

fn nt_create_relative(
    parent: &File,
    name: &str,
    desired_access: u32,
    disposition: u32,
    want_dir: bool,
) -> Result<Option<File>, ProposalError> {
    let utf16: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
    let byte_len = u16::try_from(utf16.len().saturating_mul(2))
        .map_err(|_| ProposalError::UnsafeFile("entry name too long".into()))?;
    let mut ustr = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: utf16.as_ptr() as *mut u16,
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle() as HANDLE,
        ObjectName: &mut ustr,
        Attributes: 0,
        SecurityDescriptor: null(),
        SecurityQualityOfService: null(),
    };
    // SAFETY: zeroed IO_STATUS_BLOCK is populated by NtCreateFile before reading.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    let mut handle: HANDLE = null_mut();
    let kind_flag = if want_dir {
        FILE_DIRECTORY_FILE
    } else {
        FILE_NON_DIRECTORY_FILE
    };
    let options = FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | kind_flag;
    // SAFETY: all pointers reference valid stack values for the duration of NtCreateFile.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            desired_access,
            &oa,
            &mut iosb,
            null(),
            FILE_ATTRIBUTE_NORMAL,
            FILE_SHARE_ALL,
            disposition,
            options,
            null(),
            0,
        )
    };
    if disposition == FILE_OPEN
        && (status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND)
    {
        return Ok(None);
    }
    if disposition == FILE_CREATE && status == STATUS_OBJECT_NAME_COLLISION {
        return Err(ProposalError::AlreadyExists(name.to_owned()));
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

fn mark_handle_for_delete(file: &File) {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: file is an open handle with DELETE access; info is a valid stack struct.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let _ = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast::<c_void>(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
}

fn set_relative_link_no_replace(tmp: &File, target_dir: &File, dest_name: &str) -> Result<(), i32> {
    let utf16: Vec<u16> = std::ffi::OsStr::new(dest_name).encode_wide().collect();
    let name_bytes = utf16.len().saturating_mul(2);
    let header_offset = offset_of!(FILE_LINK_INFORMATION, FileName);
    let total_size = header_offset + name_bytes + 2;
    let mut words = vec![0u64; total_size.div_ceil(8)];
    // SAFETY: words is 8-byte aligned and sized for FILE_LINK_INFORMATION + trailing UTF-16 name.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let hdr = unsafe { &mut *(words.as_mut_ptr().cast::<FILE_LINK_INFORMATION>()) };
    hdr.Anonymous.ReplaceIfExists = false;
    hdr.RootDirectory = target_dir.as_raw_handle() as HANDLE;
    hdr.FileNameLength = name_bytes as u32;
    let ptr = words.as_mut_ptr().cast::<u8>();
    // SAFETY: words has at least header_offset + name_bytes bytes allocated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let bytes = unsafe { std::slice::from_raw_parts_mut(ptr, total_size) };
    for (i, unit) in utf16.iter().enumerate() {
        let pos = header_offset + i * 2;
        bytes[pos..pos + 2].copy_from_slice(&unit.to_le_bytes());
    }
    // SAFETY: zeroed IO_STATUS_BLOCK is populated by NtSetInformationFile.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: tmp and target_dir are open handles; words is valid for total_size bytes.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtSetInformationFile(
            tmp.as_raw_handle() as HANDLE,
            &mut iosb,
            words.as_ptr().cast::<c_void>(),
            total_size as u32,
            FileLinkInformation,
        )
    };
    if status >= 0 {
        Ok(())
    } else {
        Err(status)
    }
}

fn set_relative_rename_replace(tmp: &File, target_dir: &File, dest_name: &str) -> Result<(), i32> {
    let utf16: Vec<u16> = std::ffi::OsStr::new(dest_name).encode_wide().collect();
    let name_bytes = utf16.len().saturating_mul(2);
    let header_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let total_size = header_offset + name_bytes + 2;
    let mut words = vec![0u64; total_size.div_ceil(8)];
    // SAFETY: words is 8-byte aligned and sized for FILE_RENAME_INFORMATION + trailing UTF-16 name.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let hdr = unsafe { &mut *(words.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>()) };
    hdr.Anonymous.ReplaceIfExists = true;
    hdr.RootDirectory = target_dir.as_raw_handle() as HANDLE;
    hdr.FileNameLength = name_bytes as u32;
    let ptr = words.as_mut_ptr().cast::<u8>();
    // SAFETY: words has at least header_offset + name_bytes bytes allocated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let bytes = unsafe { std::slice::from_raw_parts_mut(ptr, total_size) };
    for (i, unit) in utf16.iter().enumerate() {
        let pos = header_offset + i * 2;
        bytes[pos..pos + 2].copy_from_slice(&unit.to_le_bytes());
    }
    // SAFETY: zeroed IO_STATUS_BLOCK is populated by NtSetInformationFile.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut iosb: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: tmp and target_dir are open handles; words is valid for total_size bytes.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtSetInformationFile(
            tmp.as_raw_handle() as HANDLE,
            &mut iosb,
            words.as_ptr().cast::<c_void>(),
            total_size as u32,
            FileRenameInformation,
        )
    };
    if status >= 0 {
        Ok(())
    } else {
        Err(status)
    }
}

fn open_or_create_target_dir(root: &Path, rel_dir: Option<&str>) -> Result<File, ProposalError> {
    let root_handle = open_root_dir_handle(root)?;
    match rel_dir {
        Some(sub) => nt_create_relative(
            &root_handle,
            sub,
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_OPEN_IF,
            true,
        )?
        .ok_or_else(|| ProposalError::Io("failed to open target subdir".into())),
        None => Ok(root_handle),
    }
}

fn create_and_sync_temp(target_dir: &File, bytes: &[u8]) -> Result<File, ProposalError> {
    let tmp_name = next_temp_name();
    let mut tmp = nt_create_relative(
        target_dir,
        &tmp_name,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE | SYNCHRONIZE,
        FILE_CREATE,
        false,
    )?
    .ok_or_else(|| ProposalError::Io("failed to create temp file".into()))?;
    if let Err(err) = tmp.write_all(bytes).and_then(|()| tmp.sync_all()) {
        mark_handle_for_delete(&tmp);
        return Err(ProposalError::Io(err.to_string()));
    }
    Ok(tmp)
}

pub(super) fn verify_dir_no_symlink(dir: &Path) -> Result<PathBuf, ProposalError> {
    let _handle = open_root_dir_handle(dir)?;
    fs::canonicalize(dir).map_err(|e| ProposalError::Io(e.to_string()))
}

pub(super) fn acquire_skill_mutation_lock(
    skills_root: &Path,
    skill_id: &str,
) -> Result<SkillMutationLock, ProposalError> {
    let locks_dir = open_or_create_target_dir(skills_root, Some(LOCKS_SUBDIR))?;
    let lock_name = format!("{skill_id}.lock");
    let file = nt_create_relative(
        &locks_dir,
        &lock_name,
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | SYNCHRONIZE,
        FILE_OPEN_IF,
        false,
    )?
    .ok_or_else(|| ProposalError::Io("failed to open lock file".into()))?;
    let lock_path = skills_root.join(LOCKS_SUBDIR).join(lock_name);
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
    let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    for comp in &rel_components[..rel_components.len() - 1] {
        let Some(next) = nt_create_relative(&cur, comp, access, FILE_OPEN, true)? else {
            return Ok(None);
        };
        cur = next;
    }
    nt_create_relative(
        &cur,
        rel_components[rel_components.len() - 1],
        access,
        FILE_OPEN,
        false,
    )
}

pub(super) fn write_atomic_no_replace(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    already_exists_id: &str,
    bytes: &[u8],
) -> Result<(), ProposalError> {
    let target_dir = open_or_create_target_dir(root, rel_dir)?;
    let tmp = create_and_sync_temp(&target_dir, bytes)?;
    let res = set_relative_link_no_replace(&tmp, &target_dir, file_name);
    mark_handle_for_delete(&tmp);
    match res {
        Ok(()) => Ok(()),
        Err(STATUS_OBJECT_NAME_COLLISION) => {
            Err(ProposalError::AlreadyExists(already_exists_id.to_owned()))
        }
        Err(status) => Err(ProposalError::Io(format!(
            "NtSetInformationFile(FileLinkInformation) failed (NTSTATUS 0x{:08x})",
            status as u32
        ))),
    }
}

pub(super) fn write_atomic_replace_contained(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, ProposalError> {
    let target_dir = open_or_create_target_dir(root, rel_dir)?;
    drop(nt_create_relative(
        &target_dir,
        file_name,
        FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        FILE_OPEN,
        false,
    )?);
    let tmp = create_and_sync_temp(&target_dir, bytes)?;
    let mut last_status = None;
    for attempt in 0..8 {
        match set_relative_rename_replace(&tmp, &target_dir, file_name) {
            Ok(()) => {
                last_status = None;
                break;
            }
            Err(status)
                if matches!(status, STATUS_ACCESS_DENIED | STATUS_SHARING_VIOLATION)
                    && attempt < 7 =>
            {
                last_status = Some(status);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(status) => {
                mark_handle_for_delete(&tmp);
                return Err(ProposalError::Io(format!(
                    "NtSetInformationFile(FileRenameInformation) failed (NTSTATUS 0x{:08x})",
                    status as u32
                )));
            }
        }
    }
    if let Some(status) = last_status {
        mark_handle_for_delete(&tmp);
        return Err(ProposalError::Io(format!(
            "NtSetInformationFile(FileRenameInformation) failed (NTSTATUS 0x{:08x})",
            status as u32
        )));
    }
    let canon_root = verify_dir_no_symlink(root)?;
    let dest = match rel_dir {
        Some(sub) => canon_root.join(sub).join(file_name),
        None => canon_root.join(file_name),
    };
    Ok(dest)
}

pub(super) fn sync_parent_dir(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}
