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

/// Opens `path` without following reparse points, validates persistent ACLs,
/// trusted owner (SYSTEM/Administrators) and non-writable DACL on the opened
/// handle, and reads up to `max_bytes`.
pub(super) fn verify_and_read_windows(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    if !path.is_absolute() {
        return Err(ManagedPolicyError::UntrustedLocation(
            "managed policy path must be absolute".into(),
        ));
    }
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
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_file() {
        return Err(ManagedPolicyError::UnsafeFileType(
            "managed policy must be a regular non-reparse file".into(),
        ));
    }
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
    if vol_ok == 0 || (flags & FILE_PERSISTENT_ACLS) == 0 {
        return Err(ManagedPolicyError::UntrustedLocation(
            "volume does not support persistent ACLs".into(),
        ));
    }
    verify_owner_and_dacl(handle)
}

fn sid_to_string(sid: PSID) -> Option<String> {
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
        let slice = std::slice::from_raw_parts(wide, len);
        let out = String::from_utf16_lossy(slice);
        LocalFree(wide as _);
        Some(out)
    }
}

fn verify_owner_and_dacl(handle: HANDLE) -> Result<(), ManagedPolicyError> {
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
    if !sd.is_null() {
        // SAFETY: `sd` was allocated by `GetSecurityInfo`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            LocalFree(sd);
        }
    }
    result
}

fn check_owner_and_aces(owner: PSID, dacl: *mut ACL) -> Result<(), ManagedPolicyError> {
    let owner_sid = sid_to_string(owner).ok_or_else(|| {
        ManagedPolicyError::UntrustedLocation("unable to resolve policy file owner SID".into())
    })?;
    if !TRUSTED_SIDS.contains(&owner_sid.as_str()) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "policy file owner SID {owner_sid} is not SYSTEM or Built-in Administrators"
        )));
    }
    if dacl.is_null() {
        return Err(ManagedPolicyError::UntrustedLocation(
            "policy file has a null DACL (world-writable)".into(),
        ));
    }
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
    if ok == 0 {
        return Err(ManagedPolicyError::UntrustedLocation(
            "unable to inspect policy file DACL".into(),
        ));
    }
    for idx in 0..info.AceCount {
        check_ace_entry(dacl, idx)?;
    }
    Ok(())
}

fn check_ace_entry(dacl: *mut ACL, idx: u32) -> Result<(), ManagedPolicyError> {
    let mut ace_slot = std::mem::MaybeUninit::<*mut core::ffi::c_void>::uninit();
    // SAFETY: `idx < info.AceCount` within `dacl`; `GetAce` initializes `ace_slot` on non-zero return.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { GetAce(dacl, idx, ace_slot.as_mut_ptr()) } == 0 {
        return Err(ManagedPolicyError::UntrustedLocation(
            "failed to inspect DACL ACE".into(),
        ));
    }
    // SAFETY: `GetAce` succeeded and initialized `ace_slot`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let Some(ace_nn) = std::ptr::NonNull::new(unsafe { ace_slot.assume_init() }) else {
        return Err(ManagedPolicyError::UntrustedLocation(
            "failed to inspect DACL ACE".into(),
        ));
    };
    // SAFETY: `ace_nn` points to a valid `ACE_HEADER` inside `dacl`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let header = unsafe { std::ptr::read_unaligned(ace_nn.as_ptr().cast::<ACE_HEADER>()) };
    if header.AceType as u32 == ACCESS_ALLOWED_ACE_TYPE
        && usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>()
    {
        // SAFETY: `ACCESS_ALLOWED_ACE_TYPE` and `AceSize` guarantee `ACCESS_ALLOWED_ACE` layout.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let allow =
            unsafe { std::ptr::read_unaligned(ace_nn.as_ptr().cast::<ACCESS_ALLOWED_ACE>()) };
        if (allow.Mask & WRITE_ACCESS_MASK) != 0 {
            // SAFETY: `SidStart` lies within `ACCESS_ALLOWED_ACE` inside `dacl`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let trustee = unsafe {
                ace_nn
                    .as_ptr()
                    .cast::<u8>()
                    .add(std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart))
                    .cast::<core::ffi::c_void>()
            };
            let sid = sid_to_string(trustee).unwrap_or_default();
            if !TRUSTED_SIDS.contains(&sid.as_str()) {
                return Err(ManagedPolicyError::UntrustedLocation(format!(
                    "policy file DACL grants write access to untrusted SID {sid}"
                )));
            }
        }
    }
    Ok(())
}
