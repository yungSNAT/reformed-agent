//! Windows handle-bound managed policy trust verification using `windows-sys`.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, HANDLE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, GetAce, GetAclInformation, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFinalPathNameByHandleW, GetVolumeInformationByHandleW, DELETE, FILE_APPEND_DATA,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
    FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, ACCESS_DENIED_CALLBACK_ACE_TYPE,
    ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE, ACCESS_DENIED_OBJECT_ACE_TYPE, FILE_PERSISTENT_ACLS,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath};

use super::schema::ManagedPolicyError;

/// Trusted Windows machine-policy owner/writer SIDs: SYSTEM, Built-in Administrators,
/// and TrustedInstaller (built-in OS owner of `C:\`, `C:\Windows`, `System32`).
const TRUSTED_SIDS: [&str; 3] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// File/ACL mutation bits (deliberately excludes `FILE_GENERIC_WRITE`, which
/// includes `READ_CONTROL` and `SYNCHRONIZE` and would false-positive on read-only ACEs).
pub(super) const FILE_WRITE_MASK: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | GENERIC_WRITE
    | GENERIC_ALL;

/// Directory mutation bits for the leaf's immediate parent directory: file mutation bits
/// plus `FILE_DELETE_CHILD`.
pub(super) const DIR_WRITE_MASK: u32 = FILE_WRITE_MASK | FILE_DELETE_CHILD;

/// Tamper/deletion bits forbidden on non-immediate system ancestor directories
/// (e.g. `C:\` and `C:\ProgramData`, where Windows grants standard users non-destructive
/// folder-creation rights while preventing deletion or replacement of existing admin directories).
pub(super) const ANCESTOR_TAMPER_MASK: u32 =
    DELETE | FILE_DELETE_CHILD | WRITE_DAC | WRITE_OWNER | GENERIC_WRITE | GENERIC_ALL;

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

pub(super) fn check_owner_sid(owner_sid: Option<&str>) -> Result<(), ManagedPolicyError> {
    let sid = owner_sid.ok_or_else(|| {
        ManagedPolicyError::UntrustedLocation("unable to resolve owner SID".into())
    })?;
    if !TRUSTED_SIDS.contains(&sid) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "owner SID {sid} is not SYSTEM or Built-in Administrators"
        )));
    }
    Ok(())
}

pub(super) fn check_write_ace_trust(
    mask: u32,
    sid: &str,
    write_mask: u32,
) -> Result<(), ManagedPolicyError> {
    if (mask & write_mask) != 0 && !TRUSTED_SIDS.contains(&sid) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "DACL grants write access to untrusted SID {sid}"
        )));
    }
    Ok(())
}

/// Verifies every ancestor directory handle (root down to parent) for non-reparse
/// directory status, persistent ACLs, trusted owner and non-writable DACL
/// (including `FILE_DELETE_CHILD`), then opens `path` without following reparse
/// points, binds its final handle path to the verified parent handle, verifies
/// file handle security, and reads up to `max_bytes`.
///
/// Returns `Ok(None)` only when every existing ancestor above the missing path
/// component has been verified trusted.
pub(super) fn verify_and_read_windows(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    let (ancestors, leaf) = split_windows_ancestors(path)?;
    let mut held_dirs: Vec<File> = Vec::with_capacity(ancestors.len());

    for (idx, dir_path) in ancestors.iter().enumerate() {
        let dir = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir_path)
        {
            Ok(d) => d,
            Err(e) if e.kind() == ErrorKind::NotFound && !held_dirs.is_empty() => return Ok(None),
            Err(e) => return Err(ManagedPolicyError::Unreadable(e.to_string())),
        };
        let write_mask = if idx + 1 == ancestors.len() {
            DIR_WRITE_MASK
        } else {
            ANCESTOR_TAMPER_MASK
        };
        verify_dir_handle_security(&dir, write_mask)?;
        held_dirs.push(dir);
    }

    let parent_handle = held_dirs.last().ok_or_else(|| {
        ManagedPolicyError::UntrustedLocation("managed policy path has no parent directory".into())
    })?;

    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ManagedPolicyError::Unreadable(e.to_string())),
    };
    verify_file_handle_security(&file, parent_handle, &leaf)?;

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

fn split_windows_ancestors(path: &Path) -> Result<(Vec<PathBuf>, OsString), ManagedPolicyError> {
    require_trusted(path.is_absolute(), "managed policy path must be absolute")?;
    let mut root = PathBuf::new();
    let mut normals: Vec<OsString> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => root.push(p.as_os_str()),
            Component::RootDir => root.push(comp.as_os_str()),
            Component::Normal(seg) => normals.push(seg.to_os_string()),
            Component::CurDir | Component::ParentDir => {
                return Err(ManagedPolicyError::UntrustedLocation(
                    "managed policy path contains traversal components".into(),
                ));
            }
        }
    }
    let Some((leaf, parent_segs)) = normals.split_last() else {
        return Err(ManagedPolicyError::UntrustedLocation(
            "managed policy path has no filename".into(),
        ));
    };
    let mut ancestors = Vec::with_capacity(parent_segs.len() + 1);
    let mut cursor = root;
    ancestors.push(cursor.clone());
    for seg in parent_segs {
        cursor.push(seg);
        ancestors.push(cursor.clone());
    }
    Ok((ancestors, leaf.clone()))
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

fn verify_dir_handle_security(dir: &File, write_mask: u32) -> Result<(), ManagedPolicyError> {
    let meta = dir
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    check_dir_non_reparse(meta.file_attributes(), meta.file_type().is_dir())?;
    let handle = dir.as_raw_handle() as HANDLE;
    verify_volume_acls(handle)?;
    verify_owner_and_dacl(handle, write_mask)
}

fn verify_file_handle_security(
    file: &File,
    parent: &File,
    expected_leaf: &OsString,
) -> Result<(), ManagedPolicyError> {
    let meta = file
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    check_regular_non_reparse(meta.file_attributes(), meta.file_type().is_file())?;
    let file_final = final_handle_path(file.as_raw_handle() as HANDLE)?;
    let parent_final = final_handle_path(parent.as_raw_handle() as HANDLE)?;
    let expected = parent_final.join(expected_leaf);
    let matches_parent = file_final
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected.to_string_lossy());
    require_trusted(
        matches_parent,
        "opened policy handle does not reside inside verified parent directory",
    )?;
    let handle = file.as_raw_handle() as HANDLE;
    verify_volume_acls(handle)?;
    verify_owner_and_dacl(handle, FILE_WRITE_MASK)
}

fn final_handle_path(handle: HANDLE) -> Result<PathBuf, ManagedPolicyError> {
    // SAFETY: `handle` is open; zero-length call returns required UTF-16 buffer length.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let needed = unsafe { GetFinalPathNameByHandleW(handle, null_mut(), 0, FILE_NAME_NORMALIZED) };
    if needed == 0 {
        return Err(ManagedPolicyError::Unreadable(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: `buf` has length `needed` elements.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let written = unsafe {
        GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), needed, FILE_NAME_NORMALIZED)
    };
    if written == 0 || written >= needed {
        return Err(ManagedPolicyError::Unreadable(
            "GetFinalPathNameByHandleW failed".into(),
        ));
    }
    Ok(PathBuf::from(OsString::from_wide(&buf[..written as usize])))
}

pub(super) fn sid_to_string(sid: PSID) -> Option<String> {
    if sid.is_null() {
        return None;
    }
    let mut wide: PWSTR = null_mut();
    // SAFETY: `sid` is a valid SID pointer owned by the security descriptor; `wide` is freed below.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { ConvertSidToStringSidW(sid, &mut wide) };
    if ok == 0 || wide.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: `ConvertSidToStringSidW` returns a NUL-terminated UTF-16 string.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        while *wide.add(len) != 0 {
            len += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(wide, len));
        LocalFree(wide as _);
        Some(out)
    }
}

pub(super) fn verify_owner_and_dacl(
    handle: HANDLE,
    write_mask: u32,
) -> Result<(), ManagedPolicyError> {
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `handle` is an open handle; `sd` is freed with `LocalFree` before return.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut sd,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(ManagedPolicyError::Unreadable(format!(
            "GetSecurityInfo failed with code {status}"
        )));
    }
    let result = check_owner_and_aces(owner, dacl, write_mask);
    // SAFETY: `sd` was allocated by `GetSecurityInfo`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { LocalFree(sd) };
    result
}

fn check_owner_and_aces(
    owner: PSID,
    dacl: *mut ACL,
    write_mask: u32,
) -> Result<(), ManagedPolicyError> {
    let owner_sid = sid_to_string(owner);
    check_owner_sid(owner_sid.as_deref())?;
    require_trusted(!dacl.is_null(), "object has a null DACL")?;
    let mut info = ACL_SIZE_INFORMATION::default();
    // SAFETY: `dacl` is a valid non-null ACL pointer from `GetSecurityInfo`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetAclInformation(
            dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    require_trusted(ok != 0, "unable to inspect DACL")?;
    for idx in 0..info.AceCount {
        check_ace_entry(dacl, idx, write_mask)?;
    }
    Ok(())
}

fn check_ace_entry(dacl: *mut ACL, idx: u32, write_mask: u32) -> Result<(), ManagedPolicyError> {
    let mut ace_slot = std::mem::MaybeUninit::<*mut core::ffi::c_void>::uninit();
    // SAFETY: `idx < info.AceCount` within `dacl`; `GetAce` initializes `ace_slot` on non-zero return.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let got_ace = unsafe { GetAce(dacl, idx, ace_slot.as_mut_ptr()) } != 0;
    require_trusted(got_ace, "failed to inspect DACL ACE")?;
    // SAFETY: `GetAce` succeeded and initialized `ace_slot`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ace_ptr = unsafe { ace_slot.assume_init() };
    require_trusted(!ace_ptr.is_null(), "failed to inspect DACL ACE")?;
    check_ace_ptr(ace_ptr, write_mask)
}

pub(super) fn check_ace_ptr(
    ace_ptr: *mut core::ffi::c_void,
    write_mask: u32,
) -> Result<(), ManagedPolicyError> {
    // SAFETY: `ace_ptr` points to a valid `ACE_HEADER`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let header = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
    if usize::from(header.AceSize) < size_of::<ACE_HEADER>() {
        return Err(ManagedPolicyError::UntrustedLocation(
            "malformed DACL ACE header".into(),
        ));
    }
    match u32::from(header.AceType) {
        ACCESS_ALLOWED_ACE_TYPE => {
            if usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>() {
                return Err(ManagedPolicyError::UntrustedLocation(
                    "undersized ACCESS_ALLOWED_ACE in DACL".into(),
                ));
            }
            if (header.AceFlags & INHERIT_ONLY_ACE as u8) != 0 {
                return Ok(());
            }
            // SAFETY: `ACCESS_ALLOWED_ACE_TYPE` and `AceSize` guarantee `ACCESS_ALLOWED_ACE` layout.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let allow = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACCESS_ALLOWED_ACE>()) };
            // SAFETY: `SidStart` lies within `ACCESS_ALLOWED_ACE` inside `dacl`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let trustee = unsafe {
                ace_ptr
                    .cast::<u8>()
                    .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                    .cast::<core::ffi::c_void>()
            };
            let sid = sid_to_string(trustee).ok_or_else(|| {
                ManagedPolicyError::UntrustedLocation(
                    "unresolvable trustee SID in ACCESS_ALLOWED_ACE".into(),
                )
            })?;
            check_write_ace_trust(allow.Mask, &sid, write_mask)
        }
        ACCESS_DENIED_ACE_TYPE
        | ACCESS_DENIED_OBJECT_ACE_TYPE
        | ACCESS_DENIED_CALLBACK_ACE_TYPE
        | ACCESS_DENIED_CALLBACK_OBJECT_ACE_TYPE => Ok(()),
        other => Err(ManagedPolicyError::UntrustedLocation(format!(
            "unsupported DACL ACE type {other}"
        ))),
    }
}
