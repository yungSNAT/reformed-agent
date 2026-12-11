use super::super::ConfinedFsError;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAce, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    InitializeAcl, ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION,
    INHERITED_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};

pub(super) struct OwnedSecurityDescriptor {
    pub(super) sd: PSECURITY_DESCRIPTOR,
    dacl: *mut ACL,
    dacl_protected: bool,
}

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            // SAFETY: `self.sd` was allocated by `GetSecurityInfo` and is freed with `LocalFree`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                LocalFree(self.sd as HLOCAL);
            }
        }
    }
}

pub(super) fn capture_existing_dacl(file: &File) -> Result<OwnedSecurityDescriptor, ConfinedFsError> {
    let (mut dacl, mut sd) = (std::ptr::null_mut::<ACL>(), std::ptr::null_mut::<c_void>());
    // SAFETY: `file` was opened with `READ_CONTROL` and out-pointers are valid writable slots.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let err = unsafe {
        GetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if err != 0 {
        return Err(ConfinedFsError::Extract(io::Error::from_raw_os_error(
            err as i32,
        )));
    }
    let mut owned = OwnedSecurityDescriptor {
        sd,
        dacl,
        dacl_protected: false,
    };
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `owned.sd` is a valid security descriptor allocated by `GetSecurityInfo`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { GetSecurityDescriptorControl(owned.sd, &mut control, &mut revision) };
    if ok == 0 {
        return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
    }
    owned.dacl_protected = (control & SE_DACL_PROTECTED) != 0;
    Ok(owned)
}

fn dacl_sddl(sd: PSECURITY_DESCRIPTOR) -> Result<String, ConfinedFsError> {
    let mut ptr = std::ptr::null_mut::<u16>();
    // SAFETY: `sd` is a live security descriptor from `GetSecurityInfo`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut ptr,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || ptr.is_null() {
        return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
    }
    let mut len = 0usize;
    // SAFETY: `ptr` is a NUL-terminated UTF-16 string allocated with `LocalAlloc`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        LocalFree(ptr as HLOCAL);
        Ok(sddl)
    }
}

fn dacl_aces_portion(sddl: &str) -> &str {
    sddl.find('(').map_or("", |idx| &sddl[idx..])
}

fn strip_inherited_aces(src_dacl: *mut ACL) -> Result<Vec<u32>, ConfinedFsError> {
    let mut info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `src_dacl` is a valid non-null ACL owned by a live security descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetAclInformation(
            src_dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast::<c_void>(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
    }
    let min_bytes = info.AclBytesInUse.max(std::mem::size_of::<ACL>() as u32);
    let mut words = vec![0u32; (min_bytes as usize).div_ceil(4)];
    let dst_acl = words.as_mut_ptr().cast::<ACL>();
    // SAFETY: `words` is 4-byte aligned and sized to hold up to `src_dacl`'s explicit ACEs.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { InitializeAcl(dst_acl, (words.len() * 4) as u32, ACL_REVISION) } == 0 {
        return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
    }
    copy_explicit_aces(src_dacl, dst_acl, info.AceCount)?;
    Ok(words)
}

fn copy_explicit_aces(src_dacl: *mut ACL, dst_acl: *mut ACL, count: u32) -> Result<(), ConfinedFsError> {
    for idx in 0..count {
        let mut ace_ptr = std::ptr::null_mut::<c_void>();
        // SAFETY: `idx < count` for valid `src_dacl`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { GetAce(src_dacl, idx, &mut ace_ptr) } == 0 {
            return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
        }
        // SAFETY: `GetAce` succeeded and returned a pointer starting with `ACE_HEADER`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let header = unsafe { *ace_ptr.cast::<ACE_HEADER>() };
        if (header.AceFlags & (INHERITED_ACE as u8)) == 0 {
            // SAFETY: `dst_acl` has sufficient capacity for a subset of `src_dacl`'s ACEs.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let added = unsafe {
                AddAce(dst_acl, ACL_REVISION, u32::MAX, ace_ptr, u32::from(header.AceSize))
            };
            if added == 0 {
                return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
            }
        }
    }
    Ok(())
}

fn verify_dacl_equivalence(
    file: &File,
    preserved: &OwnedSecurityDescriptor,
) -> Result<(), ConfinedFsError> {
    let actual = capture_existing_dacl(file)?;
    let expected_sddl = dacl_sddl(preserved.sd)?;
    let actual_sddl = dacl_sddl(actual.sd)?;
    if actual.dacl_protected != preserved.dacl_protected
        || dacl_aces_portion(&actual_sddl) != dacl_aces_portion(&expected_sddl)
    {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "replacement file DACL did not match existing file",
        )));
    }
    Ok(())
}

pub(super) fn apply_preserved_dacl(
    file: &File,
    preserved: &OwnedSecurityDescriptor,
) -> Result<(), ConfinedFsError> {
    let mut explicit_buf = None;
    let (flags, dacl_ptr) = if preserved.dacl_protected {
        (
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            preserved.dacl,
        )
    } else if preserved.dacl.is_null() {
        (
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
        )
    } else {
        let buf = explicit_buf.insert(strip_inherited_aces(preserved.dacl)?);
        (
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            buf.as_mut_ptr().cast::<ACL>(),
        )
    };
    // SAFETY: `file` has `READ_CONTROL | WRITE_DAC` and `dacl_ptr` lives in `preserved` or `explicit_buf`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let err = unsafe {
        SetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl_ptr,
            std::ptr::null_mut(),
        )
    };
    if err != 0 {
        return Err(ConfinedFsError::Extract(io::Error::from_raw_os_error(
            err as i32,
        )));
    }
    verify_dacl_equivalence(file, preserved)
}
