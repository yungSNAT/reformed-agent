//! Windows handle-relative (`NtCreateFile`) managed policy trust verification.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;

use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    GetVolumeInformationByHandleW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    READ_CONTROL, SYNCHRONIZE, VOLUME_NAME_GUID,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath};

use super::schema::ManagedPolicyError;
use super::windows_acl::{
    verify_owner_and_dacl, DIR_WRITE_MASK, FILE_WRITE_MASK, PROGRAM_DATA_MASK, ROOT_SHARED_MASK,
};

const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const FILE_OPEN: u32 = 0x0000_0001;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;
const STATUS_OBJECT_PATH_NOT_FOUND: i32 = 0xC000_003A_u32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103_u32 as i32;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *mut u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: HANDLE,
    object_name: *mut UnicodeString,
    attributes: u32,
    security_descriptor: *mut core::ffi::c_void,
    security_quality_of_service: *mut core::ffi::c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status_or_ptr: usize,
    information: usize,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        file_handle: *mut HANDLE,
        desired_access: u32,
        object_attributes: *mut ObjectAttributes,
        io_status_block: *mut IoStatusBlock,
        allocation_size: *mut i64,
        file_attributes: u32,
        share_access: u32,
        create_disposition: u32,
        create_options: u32,
        ea_buffer: *mut core::ffi::c_void,
        ea_length: u32,
    ) -> i32;
}

/// Resolves the authoritative machine `ProgramData` directory via the Windows
/// Known Folder API (`SHGetKnownFolderPath`), ignoring process environment variables.
pub(super) fn resolve_program_data_dir() -> Result<PathBuf, ManagedPolicyError> {
    let mut wide: PWSTR = null_mut();
    // SAFETY: `FOLDERID_ProgramData` is a valid KNOWNFOLDERID; `wide` is freed via `CoTaskMemFree`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let hr = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, null_mut(), &mut wide) };
    if hr < 0 || wide.is_null() {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "SHGetKnownFolderPath(FOLDERID_ProgramData) failed (HRESULT=0x{:08x})",
            hr as u32
        )));
    }
    let path = {
        let mut len = 0usize;
        // SAFETY: `SHGetKnownFolderPath` returns a NUL-terminated UTF-16 string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            while *wide.add(len) != 0 {
                len += 1;
            }
            let os = OsString::from_wide(std::slice::from_raw_parts(wide, len));
            CoTaskMemFree(wide.cast());
            PathBuf::from(os)
        }
    };
    require_trusted(
        !path.as_os_str().is_empty() && path.is_absolute(),
        "resolved ProgramData known folder is not an absolute path",
    )?;
    Ok(path)
}

pub(super) fn require_trusted(cond: bool, msg: &str) -> Result<(), ManagedPolicyError> {
    if !cond {
        return Err(ManagedPolicyError::UntrustedLocation(msg.to_owned()));
    }
    Ok(())
}

pub(super) fn check_regular_non_reparse(
    attrs: u32,
    is_file: bool,
) -> Result<(), ManagedPolicyError> {
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !is_file {
        return Err(ManagedPolicyError::UnsafeFileType(
            "managed policy must be a regular non-reparse file".into(),
        ));
    }
    Ok(())
}

pub(super) fn check_dir_non_reparse(attrs: u32, is_dir: bool) -> Result<(), ManagedPolicyError> {
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !is_dir {
        return Err(ManagedPolicyError::UnsafeFileType(
            "managed policy ancestor must be a non-reparse directory".into(),
        ));
    }
    Ok(())
}

/// Traverses every ancestor directory of `path` using handle-relative `NtCreateFile`
/// (`RootDirectory = parent_handle`, `FILE_OPEN_REPARSE_POINT`), verifying each opened
/// handle for non-reparse directory status, persistent ACLs, trusted owner and
/// non-writable DACL before stepping to the next component. Opens the leaf relative
/// to its verified parent handle and reads bounded to `max_bytes`.
pub(super) fn verify_and_read_windows(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    let (root_path, parent_segs, leaf) = split_windows_segments(path)?;
    let program_data_id = resolve_program_data_dir()
        .ok()
        .and_then(|p| open_dir_for_identity(&p));

    let mut cur_dir = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&root_path)
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    verify_local_volume_root_handle(&cur_dir)?;
    verify_dir_handle_security(&cur_dir, ROOT_SHARED_MASK)?;

    for seg in &parent_segs {
        let Some(next_dir) = nt_open_relative(&cur_dir, seg, true)? else {
            return Ok(None);
        };
        let is_program_data =
            program_data_id.is_some_and(|pd_id| handle_file_identity(&next_dir) == Some(pd_id));
        let mask = if is_program_data {
            PROGRAM_DATA_MASK
        } else {
            DIR_WRITE_MASK
        };
        verify_dir_handle_security(&next_dir, mask)?;
        cur_dir = next_dir;
    }

    let Some(file) = nt_open_relative(&cur_dir, &leaf, false)? else {
        return Ok(None);
    };
    let meta = file
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    check_regular_non_reparse(meta.file_attributes(), meta.file_type().is_file())?;
    let handle = file.as_raw_handle() as HANDLE;
    verify_volume_acls(handle)?;
    verify_owner_and_dacl(handle, FILE_WRITE_MASK)?;

    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(ManagedPolicyError::TooLarge {
            bytes: buf.len() as u64,
            limit: max_bytes,
        });
    }
    Ok(Some(buf))
}

fn split_windows_segments(
    path: &Path,
) -> Result<(PathBuf, Vec<OsString>, OsString), ManagedPolicyError> {
    require_trusted(path.is_absolute(), "managed policy path must be absolute")?;
    let mut root = PathBuf::new();
    let mut saw_disk_prefix = false;
    let mut saw_root = false;
    let mut normals: Vec<OsString> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                if !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
                    return Err(ManagedPolicyError::UntrustedLocation(
                        "managed policy path must reside on a local disk volume".into(),
                    ));
                }
                saw_disk_prefix = true;
                root.push(p.as_os_str());
            }
            Component::RootDir => {
                saw_root = true;
                root.push(comp.as_os_str());
            }
            Component::Normal(seg) => normals.push(seg.to_os_string()),
            Component::CurDir | Component::ParentDir => {
                return Err(ManagedPolicyError::UntrustedLocation(
                    "managed policy path contains traversal components".into(),
                ));
            }
        }
    }
    require_trusted(
        saw_disk_prefix && saw_root,
        "managed policy path must start at a local disk volume root",
    )?;
    let Some((leaf, parents)) = normals.split_last() else {
        return Err(ManagedPolicyError::UntrustedLocation(
            "managed policy path has no filename".into(),
        ));
    };
    Ok((root, parents.to_vec(), leaf.clone()))
}

pub(super) fn nt_open_relative(
    parent: &File,
    segment: &OsStr,
    is_dir: bool,
) -> Result<Option<File>, ManagedPolicyError> {
    let mut wide: Vec<u16> = segment.encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(ManagedPolicyError::Unreadable(
            "invalid path segment for handle-relative open".into(),
        ));
    }
    let byte_len = u16::try_from(wide.len().saturating_mul(2)).map_err(|_| {
        ManagedPolicyError::Unreadable("path segment exceeds UNICODE_STRING".into())
    })?;
    let mut uname = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: wide.as_mut_ptr(),
    };
    let mut oa = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle() as HANDLE,
        object_name: &mut uname,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: null_mut(),
        security_quality_of_service: null_mut(),
    };
    let mut iosb = IoStatusBlock {
        status_or_ptr: 0,
        information: 0,
    };
    let desired_access = if is_dir {
        FILE_READ_ATTRIBUTES | FILE_TRAVERSE | READ_CONTROL | SYNCHRONIZE
    } else {
        FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE
    };
    let options = if is_dir {
        FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT
    } else {
        FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT
    };
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let mut out_handle: HANDLE = null_mut();
    // SAFETY: `oa` points to valid `uname` backed by `wide` and an open `parent` handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtCreateFile(
            &mut out_handle,
            desired_access,
            &mut oa,
            &mut iosb,
            null_mut(),
            0,
            share,
            FILE_OPEN,
            options,
            null_mut(),
            0,
        )
    };
    if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status == STATUS_NOT_A_DIRECTORY {
        return Err(ManagedPolicyError::UnsafeFileType(
            "managed policy ancestor is not a directory".into(),
        ));
    }
    if status < 0 || out_handle.is_null() {
        return Err(ManagedPolicyError::Unreadable(format!(
            "NtCreateFile failed (NTSTATUS=0x{:08x})",
            status as u32
        )));
    }
    // SAFETY: `NtCreateFile` returned success (`status >= 0`) with a valid owned handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let owned = unsafe { OwnedHandle::from_raw_handle(out_handle.cast()) };
    Ok(Some(File::from(owned)))
}

fn handle_file_identity(file: &File) -> Option<(u64, [u8; 16])> {
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: `file` is an open handle and `info` is writable `FILE_ID_INFO` storage.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as HANDLE,
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx(FileIdInfo)` succeeded and initialized `info`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let info = unsafe { info.assume_init() };
    Some((info.VolumeSerialNumber, info.FileId.Identifier))
}

fn open_dir_for_identity(path: &Path) -> Option<(u64, [u8; 16])> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_dir() {
        return None;
    }
    handle_file_identity(&f)
}

fn verify_volume_acls(handle: HANDLE) -> Result<(), ManagedPolicyError> {
    let mut flags: u32 = 0;
    // SAFETY: `handle` is an open file/directory handle; null pointers request only volume flags.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let vol_ok = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        )
    };
    let has_acls = vol_ok != 0 && (flags & FILE_PERSISTENT_ACLS) != 0;
    require_trusted(has_acls, "volume lacks persistent ACLs")
}

/// Returns true iff `guid_path` is an exact Windows volume GUID root (`\\?\Volume{...}\`)
/// with no trailing subdirectory path (excluding SUBST drives and UNC shares).
pub(super) fn is_volume_guid_root(guid_path: &str) -> bool {
    guid_path
        .strip_prefix(r"\\?\Volume{")
        .and_then(|rest| rest.split_once(r"}\"))
        .is_some_and(|(guid, tail)| !guid.is_empty() && tail.is_empty())
}

/// Proves that `dir` is an actual local fixed-disk volume root (`DRIVE_FIXED` + exact
/// `\\?\Volume{...}\` canonical path), rejecting SUBST drives and mapped network drives.
pub(super) fn verify_local_volume_root_handle(dir: &File) -> Result<(), ManagedPolicyError> {
    const DRIVE_FIXED: u32 = 3;
    let handle = dir.as_raw_handle() as HANDLE;
    let flags = FILE_NAME_NORMALIZED | VOLUME_NAME_GUID;
    // SAFETY: `handle` is open; zero-length call queries required UTF-16 buffer length.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let needed = unsafe { GetFinalPathNameByHandleW(handle, null_mut(), 0, flags) };
    if needed == 0 {
        return Err(ManagedPolicyError::UntrustedLocation(
            "root handle is not a local volume root".into(),
        ));
    }
    let mut wide = vec![0u16; needed as usize];
    // SAFETY: `wide` has `needed` UTF-16 elements.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let written = unsafe { GetFinalPathNameByHandleW(handle, wide.as_mut_ptr(), needed, flags) };
    if written == 0 || written >= needed {
        return Err(ManagedPolicyError::UntrustedLocation(
            "unable to resolve local volume GUID root".into(),
        ));
    }
    let guid_str = String::from_utf16_lossy(&wide[..written as usize]);
    require_trusted(
        is_volume_guid_root(&guid_str),
        "root handle is not an actual volume root (SUBST or subpath rejected)",
    )?;
    wide[written as usize] = 0;
    // SAFETY: `wide` is NUL-terminated UTF-16 volume GUID root path.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let drive_type = unsafe { GetDriveTypeW(wide.as_ptr()) };
    require_trusted(
        drive_type == DRIVE_FIXED,
        "managed policy volume must be a local fixed disk",
    )
}

pub(super) fn verify_dir_handle_security(
    dir: &File,
    write_mask: u32,
) -> Result<(), ManagedPolicyError> {
    let meta = dir
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    check_dir_non_reparse(meta.file_attributes(), meta.file_type().is_dir())?;
    let handle = dir.as_raw_handle() as HANDLE;
    verify_volume_acls(handle)?;
    verify_owner_and_dacl(handle, write_mask)
}
