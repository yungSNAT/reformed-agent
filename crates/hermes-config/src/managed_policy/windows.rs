//! Windows handle-bound managed policy trust verification using `windows-sys`.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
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
    ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetVolumeInformationByHandleW, DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, WRITE_DAC,
    WRITE_OWNER,
};
use windows_sys::Win32::System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, FILE_PERSISTENT_ACLS};

use super::schema::ManagedPolicyError;

/// Trusted Windows machine-policy owner/writer SIDs: SYSTEM and Built-in Administrators.
const TRUSTED_SIDS: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];

/// File/ACL mutation bits only (deliberately excludes `FILE_GENERIC_WRITE`, which
/// includes `READ_CONTROL` and `SYNCHRONIZE` and would false-positive on read-only ACEs).
const WRITE_ACCESS_MASK: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | GENERIC_WRITE
    | GENERIC_ALL;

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

pub(super) fn check_owner_sid(owner_sid: Option<&str>) -> Result<(), ManagedPolicyError> {
    let sid = owner_sid.ok_or_else(|| {
        ManagedPolicyError::UntrustedLocation("unable to resolve policy file owner SID".into())
    })?;
    if !TRUSTED_SIDS.contains(&sid) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "policy file owner SID {sid} is not SYSTEM or Built-in Administrators"
        )));
    }
    Ok(())
}

pub(super) fn check_write_ace_trust(mask: u32, sid: &str) -> Result<(), ManagedPolicyError> {
    if (mask & WRITE_ACCESS_MASK) != 0 && !TRUSTED_SIDS.contains(&sid) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "policy file DACL grants write access to untrusted SID {sid}"
        )));
    }
    Ok(())
}

/// Opens `path` without following reparse points, validates persistent ACLs,
/// trusted owner (SYSTEM/Administrators) and non-writable DACL on the opened
/// handle, and reads up to `max_bytes`.
pub(super) fn verify_and_read_windows(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    require_trusted(path.is_absolute(), "managed policy path must be absolute")?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ManagedPolicyError::Unreadable(e.to_string())),
    };
    verify_handle_security(&file)?;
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

fn verify_handle_security(file: &File) -> Result<(), ManagedPolicyError> {
    let meta = file
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    check_regular_non_reparse(meta.file_attributes(), meta.file_type().is_file())?;
    let handle = file.as_raw_handle() as HANDLE;
    let mut flags: u32 = 0;
    // SAFETY: `handle` is an open file handle; null pointers request only volume flags.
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
    require_trusted(has_acls, "volume lacks persistent ACLs")?;
    verify_owner_and_dacl(handle)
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

pub(super) fn verify_owner_and_dacl(handle: HANDLE) -> Result<(), ManagedPolicyError> {
    let mut owner: PSID = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: `handle` is an open file handle; `sd` is freed with `LocalFree` before return.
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
    let result = check_owner_and_aces(owner, dacl);
    // SAFETY: `sd` was allocated by `GetSecurityInfo`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { LocalFree(sd) };
    result
}

fn check_owner_and_aces(owner: PSID, dacl: *mut ACL) -> Result<(), ManagedPolicyError> {
    let owner_sid = sid_to_string(owner);
    check_owner_sid(owner_sid.as_deref())?;
    require_trusted(!dacl.is_null(), "policy file has a null DACL")?;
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
    require_trusted(ok != 0, "unable to inspect policy file DACL")?;
    for idx in 0..info.AceCount {
        check_ace_entry(dacl, idx)?;
    }
    Ok(())
}

fn check_ace_entry(dacl: *mut ACL, idx: u32) -> Result<(), ManagedPolicyError> {
    let mut ace_slot = std::mem::MaybeUninit::<*mut core::ffi::c_void>::uninit();
    // SAFETY: `idx < info.AceCount` within `dacl`; `GetAce` initializes `ace_slot` on non-zero return.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let got_ace = unsafe { GetAce(dacl, idx, ace_slot.as_mut_ptr()) } != 0;
    require_trusted(got_ace, "failed to inspect DACL ACE")?;
    // SAFETY: `GetAce` succeeded and initialized `ace_slot`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ace_ptr = unsafe { ace_slot.assume_init() };
    require_trusted(!ace_ptr.is_null(), "failed to inspect DACL ACE")?;
    check_ace_ptr(ace_ptr)
}

pub(super) fn check_ace_ptr(ace_ptr: *mut core::ffi::c_void) -> Result<(), ManagedPolicyError> {
    // SAFETY: `ace_ptr` points to a valid `ACE_HEADER`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let header = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
    if header.AceType as u32 != ACCESS_ALLOWED_ACE_TYPE
        || usize::from(header.AceSize) < size_of::<ACCESS_ALLOWED_ACE>()
    {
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
    let sid = sid_to_string(trustee).unwrap_or_default();
    check_write_ace_trust(allow.Mask, &sid)
}
