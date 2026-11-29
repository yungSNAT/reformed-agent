//! Owner-only files and folders. On Unix that is mode 0600 or 0700; on
//! Windows, where those modes mean nothing, it is a protected DACL that lets
//! in only the current user, SYSTEM and Administrators (both can take any
//! file whatever its DACL says, and the user profile's default ACL holds
//! both), with the current user as owner: an elevated run would otherwise
//! make Administrators the owner.

use std::io;
use std::path::Path;

/// Create `dir` and any missing parents, then make `dir` itself owner-only.
///
/// On Windows a new folder is created with the owner-only DACL already set,
/// inherited by what it will hold; an existing folder has its DACL narrowed
/// to the same, which Windows passes down to what it already holds. A link or
/// junction at `dir` is refused, never followed, as is a volume that keeps no
/// ACLs (FAT, exFAT). Any failure to protect the folder is an error.
pub fn create_dir_owner_only(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        windows::dir_as(dir, &windows::current_user()?)
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::fs::create_dir_all(dir)
    }
}

#[cfg(windows)]
pub use windows::create_new;

#[cfg(windows)]
mod windows {
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GENERIC_WRITE, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, GetVolumeInformationByHandleW, CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, READ_CONTROL, WRITE_DAC,
    };
    use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// The SDDL of an owner-only object owned by `owner` (a SID string); a
    /// folder's entries are inherited by the files and folders it holds.
    pub(super) fn sddl(owner: &str, folder: bool) -> String {
        let inherit = if folder { "OICI" } else { "" };
        format!("O:{owner}D:P(A;{inherit};FA;;;{owner})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)")
    }

    /// A security descriptor parsed from SDDL, freed on drop.
    struct Descriptor(PSECURITY_DESCRIPTOR);

    impl Descriptor {
        fn parse(sddl: &str) -> io::Result<Self> {
            let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            // SAFETY: `text` is NUL-terminated and outlives the call; the
            // descriptor it allocates is freed by `Drop`.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    text.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(descriptor))
        }

        fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0,
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: the descriptor was allocated with LocalAlloc by the parse.
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    /// The SID string of the user this process runs as.
    pub(super) fn current_user() -> io::Result<String> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the pseudo-handle needs no closing; `token` is a valid out pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // TOKEN_USER (16 bytes) and its SID (at most 68 bytes), 8-byte aligned
        // for the pointer it holds.
        let mut buf = [0u64; 16];
        let mut len = 0u32;
        // SAFETY: `token` was opened above with TOKEN_QUERY; `buf` has the stated size.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut len,
            )
        };
        let error = io::Error::last_os_error();
        // SAFETY: `token` was opened above and is closed once here.
        unsafe { CloseHandle(token) };
        if ok == 0 {
            return Err(error);
        }
        let mut text: PWSTR = null_mut();
        // SAFETY: on success `buf` starts with a TOKEN_USER whose SID lies in
        // `buf`; the string it allocates is freed below.
        let ok = unsafe {
            ConvertSidToStringSidW((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `text` is the NUL-terminated string just allocated.
        let sid = unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
        };
        // SAFETY: allocated with LocalAlloc by ConvertSidToStringSidW.
        unsafe { LocalFree(text.cast()) };
        Ok(sid)
    }

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        name.push(0);
        Ok(name)
    }

    pub(super) fn keeps_acls(volume_flags: u32) -> io::Result<()> {
        if volume_flags & FILE_PERSISTENT_ACLS == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the volume keeps no file permissions, so the file cannot be kept private",
            ));
        }
        Ok(())
    }

    /// A volume without ACLs accepts a descriptor and ignores it.
    fn require_acls(file: &File) -> io::Result<()> {
        let mut flags = 0;
        // SAFETY: the handle and the flags buffer remain valid for the call.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                &mut flags,
                null_mut(),
                0,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        keeps_acls(flags)
    }

    /// A new owner-only file open for writing, as
    /// `OpenOptions::new().write(true).create_new(true)`; a link at `path` is
    /// never followed.
    pub fn create_new(path: &Path) -> io::Result<File> {
        create_new_as(path, &current_user()?)
    }

    pub(super) fn create_new_as(path: &Path, owner: &str) -> io::Result<File> {
        let name = wide(path)?;
        let descriptor = Descriptor::parse(&sddl(owner, false))?;
        let attributes = descriptor.attributes();
        // SAFETY: `name` is NUL-terminated; `attributes` and its descriptor
        // outlive the synchronous call. CREATE_NEW fails if anything is at
        // `path`, and FILE_FLAG_OPEN_REPARSE_POINT keeps a link from being followed.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new, valid and owned by nothing else.
        let file = unsafe { File::from_raw_handle(handle) };
        if let Err(err) = require_acls(&file) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(err);
        }
        Ok(file)
    }

    pub(super) fn dir_as(dir: &Path, owner: &str) -> io::Result<()> {
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let name = wide(dir)?;
        let descriptor = Descriptor::parse(&sddl(owner, true))?;
        let attributes = descriptor.attributes();
        // SAFETY: `name` is NUL-terminated; `attributes` and its descriptor
        // outlive the synchronous call.
        let created = unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } != 0;
        if !created {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
                return Err(err);
            }
        }
        // The folder itself: a link or junction swapped in is opened, not followed.
        let folder = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)?;
        let meta = folder.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is a link, junction or file, not a folder; refusing to follow it",
                    dir.display()
                ),
            ));
        }
        if let Err(err) = require_acls(&folder) {
            drop(folder);
            if created {
                let _ = std::fs::remove_dir(dir);
            }
            return Err(err);
        }
        if created {
            return Ok(());
        }
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl: *mut ACL = null_mut();
        // SAFETY: the descriptor is valid; the out pointers are valid, and
        // `dacl` points into the descriptor, which outlives its use below.
        let ok = unsafe {
            GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted)
        };
        if ok == 0 || present == 0 || dacl.is_null() {
            return Err(io::Error::other("the owner-only DACL could not be built"));
        }
        // SAFETY: the handle is open with WRITE_DAC; `dacl` points into the
        // live descriptor.
        let status = unsafe {
            SetSecurityInfo(
                folder.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }
}

/// Test support: panics unless `path` is owner-only as this module makes it.
/// On Windows that is a protected DACL whose entries all name the current
/// user, SYSTEM or Administrators, and the current user as owner.
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)]
pub fn assert_owner_only(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let want = if path.is_dir() { 0o700 } else { 0o600 };
        assert_eq!(mode, want, "{} has mode {mode:o}", path.display());
    }
    #[cfg(windows)]
    {
        let user = windows::current_user().unwrap();
        let sddl = sddl_of(path);
        assert!(
            sddl.starts_with(&format!("O:{user}")),
            "{} is not owned by {user}: {sddl}",
            path.display()
        );
        let dacl = sddl.split_once("D:").map(|(_, d)| d).unwrap_or_default();
        assert!(dacl.starts_with('P'), "{} inherits: {sddl}", path.display());
        let trustees: Vec<&str> = dacl
            .split('(')
            .skip(1)
            .map(|ace| ace.trim_end_matches(')').rsplit(';').next().unwrap_or(""))
            .collect();
        assert!(
            !trustees.is_empty(),
            "{} has no entries: {sddl}",
            path.display()
        );
        for trustee in trustees {
            assert!(
                trustee == user || trustee == "SY" || trustee == "BA",
                "{} lets in {trustee}: {sddl}",
                path.display()
            );
        }
    }
}

/// Test support: the owner and DACL of `path` as SDDL, read by PowerShell.
#[cfg(all(windows, any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub fn sddl_of(path: &Path) -> String {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-Acl -LiteralPath $env:HERMES_ACL_PATH).GetSecurityDescriptorSddlForm('Owner,Access')",
        ])
        .env("HERMES_ACL_PATH", path)
        // PowerShell 7's module path, as CI sets it, stops Windows PowerShell
        // loading Get-Acl.
        .env_remove("PSModulePath")
        .output()
        .unwrap();
    assert!(out.status.success(), "Get-Acl {}: {out:?}", path.display());
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn icacls(path: &Path, args: &[&str]) {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(args)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "icacls {args:?}");
    }

    #[test]
    fn a_new_file_is_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token.json");

        drop(create_new(&path).unwrap());

        assert_owner_only(&path);
    }

    #[test]
    fn a_file_whose_protection_is_refused_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token.json");

        // An owner the process may not assign makes CreateFileW refuse the descriptor.
        let refused = windows::create_new_as(&path, "S-1-5-21-1-2-3-500");

        assert!(refused.is_err(), "the file was created");
        assert!(!path.exists(), "a file was left at the path");
    }

    #[test]
    fn a_volume_without_acls_is_refused() {
        use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
        let refused = windows::keeps_acls(0).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
        assert!(windows::keeps_acls(FILE_PERSISTENT_ACLS).is_ok());
    }

    #[test]
    fn a_new_folder_is_owner_only_and_passes_it_on() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sessions").join("logs");

        create_dir_owner_only(&folder).unwrap();
        std::fs::write(folder.join("log.md"), "x").unwrap();

        assert_owner_only(&folder);
        let child = sddl_of(&folder.join("log.md"));
        assert!(
            !child.contains(";;;BU)") && !child.contains(";;;AU)"),
            "{child}"
        );
    }

    #[test]
    fn an_existing_open_folder_is_narrowed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("subagents");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("old.json"), "{}").unwrap();
        // Builtin Guests, by SID, inherited by what the folder holds.
        icacls(&folder, &["/grant", "*S-1-5-32-546:(OI)(CI)(R)"]);
        assert!(sddl_of(&folder.join("old.json")).contains(";;;BG)"));

        create_dir_owner_only(&folder).unwrap();

        assert_owner_only(&folder);
        let child = sddl_of(&folder.join("old.json"));
        assert!(
            !child.contains(";;;BG)"),
            "the held file kept the grant: {child}"
        );
    }

    #[test]
    fn a_junction_is_refused_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("sessions");
        let made = std::process::Command::new("cmd")
            .arg("/c")
            .arg("mklink")
            .arg("/J")
            .arg(&link)
            .arg(&target)
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(made.success(), "mklink /J");
        let before = sddl_of(&target);

        assert!(create_dir_owner_only(&link).is_err());

        assert_eq!(
            sddl_of(&target),
            before,
            "the junction's target was changed"
        );
    }
}
