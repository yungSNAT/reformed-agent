//! Owner-only files and folders. On Unix that is mode 0600 or 0700; on
//! Windows, where those modes mean nothing, it is a protected DACL that lets
//! in only the current user, SYSTEM and Administrators (both can take any
//! file whatever its DACL says, and the user profile's default ACL holds
//! both), with the current user as owner: an elevated run would otherwise
//! make Administrators the owner, and any owner can rewrite the DACL.

use std::io;
use std::path::Path;

/// Create `dir` and any missing parents, then make `dir` itself owner-only.
///
/// On Windows a new folder is created with the owner-only DACL already set,
/// inherited by what it will hold. An existing folder that is not already
/// owner-only is taken from any other owner and narrowed, and so is each file
/// and folder it holds: Windows lets anyone open a file by its full path
/// whatever its folder's DACL, so a held file's own grants would survive.
/// Each folder is listed through its open handle and each entry opened by its
/// file id, never by path, so a folder swapped for a junction mid-walk is not
/// followed. The walk goes at most 16 folders deep and through at most
/// 100,000 entries, counted before anything is changed; a larger tree is an
/// error. A walk that fails part way leaves the entries it narrowed narrowed
/// and the folder itself as it was, so the next call walks it again. Links
/// and junctions inside are neither followed nor changed, an entry gone
/// before it is opened is passed over, and a file inside that another hard
/// link names is an error, as `atomic_write_owner_only` refuses one. A link
/// or junction at `dir` is refused, as is a volume that keeps no ACLs (FAT,
/// exFAT). An owner the process may not replace is an error naming the path
/// and that owner's SID. Missing parents are created as `create_dir_all`
/// makes them, following links. Any failure is an error.
///
/// On Unix a folder that is not 0700 is chmodded to it, through a link at
/// `dir` too; a volume that refuses chmod then fails the call.
pub fn create_dir_owner_only(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir)?;
        if std::fs::metadata(dir)?.permissions().mode() & 0o777 == 0o700 {
            return Ok(());
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        windows::dir_as(dir, &windows::current_user()?, windows::WALK)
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
    use std::ffi::OsString;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::ptr::null_mut;

    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND,
        ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
        GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        AclSizeInformation, EqualSid, GetAclInformation, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, TokenUser, ACL,
        ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
        SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
        FileIdType, GetFileInformationByHandleEx, GetVolumeInformationByHandleW, OpenFileById,
        CREATE_NEW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO,
        FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    };
    use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// How far a narrowed folder's walk goes: folders deep, and entries in all.
    #[derive(Clone, Copy)]
    pub(super) struct Walk {
        pub(super) depth: usize,
        pub(super) entries: usize,
    }

    pub(super) const WALK: Walk = Walk {
        depth: 16,
        entries: 100_000,
    };

    /// The SDDL of an owner-only object owned by `owner` (a SID string); a
    /// folder's entries are inherited by the files and folders it holds.
    pub(super) fn sddl(owner: &str, folder: bool) -> String {
        let inherit = if folder { "OICI" } else { "" };
        format!("O:{owner}D:P(A;{inherit};FA;;;{owner})(A;{inherit};FA;;;SY)(A;{inherit};FA;;;BA)")
    }

    /// A security descriptor parsed from SDDL, freed on drop.
    pub(super) struct Descriptor(PSECURITY_DESCRIPTOR);

    impl Descriptor {
        pub(super) fn parse(sddl: &str) -> io::Result<Self> {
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

        /// Its owner and DACL, both pointing into it.
        fn parts(&self) -> io::Result<(PSID, *mut ACL)> {
            let (mut owner, mut dacl) = (null_mut(), null_mut());
            let (mut present, mut defaulted) = (0, 0);
            // SAFETY: the descriptor is valid and the out pointers are live
            // locals; what they receive points into the descriptor.
            let ok = unsafe {
                GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted) != 0
                    && GetSecurityDescriptorDacl(self.0, &mut present, &mut dacl, &mut defaulted)
                        != 0
            };
            if !ok || owner.is_null() || present == 0 || dacl.is_null() {
                return Err(io::Error::other("the owner-only DACL could not be built"));
            }
            Ok((owner, dacl))
        }
    }

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: the descriptor was allocated with LocalAlloc by the parse.
            unsafe { LocalFree(self.0.cast()) };
        }
    }

    /// The owner and DACL an open file or folder has now, freed on drop.
    pub(super) struct Current {
        descriptor: PSECURITY_DESCRIPTOR,
        owner: PSID,
        dacl: *mut ACL,
    }

    impl Current {
        /// `file` must be open with READ_CONTROL.
        pub(super) fn read(file: &File) -> io::Result<Self> {
            let mut current = Self {
                descriptor: null_mut(),
                owner: null_mut(),
                dacl: null_mut(),
            };
            // SAFETY: the handle is open; the out pointers are live fields, and
            // the owner and DACL point into the descriptor, which `Drop` frees.
            let status = unsafe {
                GetSecurityInfo(
                    file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                    &mut current.owner,
                    null_mut(),
                    &mut current.dacl,
                    null_mut(),
                    &mut current.descriptor,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(status as i32));
            }
            Ok(current)
        }

        /// Whether this is `ours` already: the same owner, a protected DACL
        /// and the same entries in the same order.
        pub(super) fn matches(&self, ours: &Descriptor) -> io::Result<bool> {
            let (owner, dacl) = ours.parts()?;
            let (mut control, mut revision) = (0, 0);
            // An ACL's size field can count slack, so compare the entries:
            // the bytes in use after the 8-byte header.
            let entries = |acl: *const ACL| -> Option<Vec<u8>> {
                let mut size = ACL_SIZE_INFORMATION::default();
                // SAFETY: `acl` is a valid ACL owned by a live descriptor and
                // `size` a live buffer of the size passed.
                let ok = unsafe {
                    GetAclInformation(
                        acl,
                        (&raw mut size).cast(),
                        size_of::<ACL_SIZE_INFORMATION>() as u32,
                        AclSizeInformation,
                    )
                } != 0;
                let used = (size.AclBytesInUse as usize).checked_sub(size_of::<ACL>())?;
                // SAFETY: the ACL's first AclBytesInUse bytes lie within it.
                ok.then(|| unsafe {
                    std::slice::from_raw_parts(acl.cast::<u8>().add(size_of::<ACL>()), used)
                        .to_vec()
                })
            };
            // SAFETY: both descriptors, and the SIDs and ACLs in them, are live.
            let control_read = unsafe {
                GetSecurityDescriptorControl(self.descriptor, &mut control, &mut revision)
            } != 0;
            // SAFETY: as above; neither SID is null.
            let same_owner = !self.owner.is_null() && unsafe { EqualSid(self.owner, owner) } != 0;
            Ok(control_read
                && control & SE_DACL_PROTECTED != 0
                && same_owner
                && !self.dacl.is_null()
                && entries(self.dacl).is_some_and(|held| Some(held) == entries(dacl)))
        }
    }

    impl Drop for Current {
        fn drop(&mut self) {
            // SAFETY: allocated with LocalAlloc by GetSecurityInfo, or null,
            // which LocalFree accepts.
            unsafe { LocalFree(self.descriptor.cast()) };
        }
    }

    /// A SID as a string such as `S-1-5-32-544`.
    fn sid_string(sid: PSID) -> io::Result<String> {
        let mut text: PWSTR = null_mut();
        // SAFETY: `sid` is a valid SID; the string it allocates is freed below.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `text` is the NUL-terminated string just allocated with
        // LocalAlloc, read and then freed once.
        let sid = unsafe {
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            sid
        };
        Ok(sid)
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
        // SAFETY: on success `buf` starts with a TOKEN_USER whose SID lies in `buf`.
        sid_string(unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid })
    }

    /// `path` made absolute and NUL-terminated for a wide Win32 call, with the
    /// `\\?\` prefix that lifts the 260-character limit, as `std::fs` adds it.
    pub(super) fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let full: Vec<u16> = std::path::absolute(path)?
            .as_os_str()
            .encode_wide()
            .collect();
        let starts = |prefix: &str| full.starts_with(&prefix.encode_utf16().collect::<Vec<_>>());
        let (prefix, rest) = if starts(r"\\?\") || starts(r"\\.\") {
            ("", &full[..])
        } else if starts(r"\\") {
            (r"\\?\UNC\", &full[2..])
        } else {
            (r"\\?\", &full[..])
        };
        let mut name: Vec<u16> = prefix.encode_utf16().chain(rest.iter().copied()).collect();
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

    /// `path` opened with `access`; a link or junction there is opened, not
    /// followed.
    pub(super) fn open(path: &Path, access: u32) -> io::Result<File> {
        std::fs::OpenOptions::new()
            .access_mode(access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    fn at(path: &Path, err: io::Error) -> io::Error {
        io::Error::new(err.kind(), format!("{}: {err}", path.display()))
    }

    /// A file or folder open to be made owner-only, with WRITE_OWNER as well
    /// when another account owns it.
    struct Narrowing<'a> {
        path: &'a Path,
        file: File,
        owner: String,
        take: bool,
    }

    impl<'a> Narrowing<'a> {
        /// `opened` is `path` opened with READ_CONTROL; `reopen` opens the
        /// same entry again with the access it is given.
        fn start(
            path: &'a Path,
            opened: &File,
            user: &str,
            reopen: impl FnOnce(u32) -> io::Result<File>,
        ) -> io::Result<Self> {
            let owner = sid_string(Current::read(opened).map_err(|err| at(path, err))?.owner)?;
            let take = owner != user;
            let mut access = READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES;
            if take {
                access |= WRITE_OWNER;
            }
            let refuse = |err| refusal(path, &owner, err);
            let file = reopen(access).map_err(refuse)?;
            let same = match (
                crate::file_identity_from_file(opened),
                crate::file_identity_from_file(&file),
            ) {
                (Some(a), Some(b)) => a.same_file(&b),
                _ => false,
            };
            if !same {
                return Err(refuse(io::Error::other("it was replaced whilst opened")));
            }
            Ok(Self {
                path,
                file,
                owner,
                take,
            })
        }

        fn finish(self, ours: &Descriptor) -> io::Result<()> {
            let (owner, dacl) = ours.parts()?;
            let mut what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            if self.take {
                what |= OWNER_SECURITY_INFORMATION;
            }
            // SAFETY: the handle is open with WRITE_DAC, and with WRITE_OWNER
            // when the owner is set; `owner` and `dacl` point into the live
            // descriptor.
            let status = unsafe {
                SetSecurityInfo(
                    self.file.as_raw_handle(),
                    SE_FILE_OBJECT,
                    what,
                    if self.take { owner } else { null_mut() },
                    null_mut(),
                    dacl,
                    null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                let err = io::Error::from_raw_os_error(status as i32);
                return Err(refusal(self.path, &self.owner, err));
            }
            Ok(())
        }
    }

    fn refusal(path: &Path, owner: &str, err: io::Error) -> io::Error {
        io::Error::new(
            err.kind(),
            format!(
                "{} cannot be made owner-only whilst {owner} owns it: {err}",
                path.display()
            ),
        )
    }

    fn too_big(dir: &Path, walk: Walk) -> io::Error {
        io::Error::other(format!(
            "{} lies in a tree deeper than {} folders or larger than {} entries; \
             refusing to leave any of it open",
            dir.display(),
            walk.depth,
            walk.entries
        ))
    }

    /// Counts one entry `depth` folders below the walk's start against `walk`.
    fn take_one(
        dir: &Path,
        folder: bool,
        depth: usize,
        walk: Walk,
        left: &mut usize,
    ) -> io::Result<()> {
        if *left == 0 || (folder && depth > walk.depth) {
            return Err(too_big(dir, walk));
        }
        *left -= 1;
        Ok(())
    }

    /// One entry of a folder listing.
    struct Entry {
        name: OsString,
        id: i64,
        /// A folder that is no reparse point, as the listing saw it.
        folder: bool,
    }

    /// What the folder `dir` is open on holds, read through that handle, so a
    /// folder moved away or replaced by a junction since it was opened is
    /// never listed by its path.
    fn list(dir: &File) -> io::Result<Vec<Entry>> {
        // 8-byte aligned, as FILE_ID_BOTH_DIR_INFO must be.
        let mut buf = vec![0u64; 8192];
        let size = size_of_val(buf.as_slice());
        let name_at = std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
        let overrun = || io::Error::other("a folder listing ran past its buffer");
        let mut class = FileIdBothDirectoryRestartInfo;
        let mut entries = Vec::new();
        loop {
            // SAFETY: the handle is open on a folder for the synchronous call,
            // and `buf` is writable for the size passed.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    dir.as_raw_handle(),
                    class,
                    buf.as_mut_ptr().cast(),
                    size as u32,
                )
            } != 0;
            if !ok {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                    return Ok(entries);
                }
                return Err(err);
            }
            // Later calls go on from the last entry returned.
            class = FileIdBothDirectoryInfo;
            let bytes = buf.as_ptr().cast::<u8>();
            let mut at = 0;
            loop {
                if at + name_at > size {
                    return Err(overrun());
                }
                // SAFETY: the record's fixed part lies within `buf`, checked
                // above; it is copied out, so its alignment does not matter.
                let info = unsafe {
                    bytes
                        .add(at)
                        .cast::<FILE_ID_BOTH_DIR_INFO>()
                        .read_unaligned()
                };
                let len = info.FileNameLength as usize / 2;
                if at + name_at + len * 2 > size {
                    return Err(overrun());
                }
                let name: Vec<u16> = (0..len)
                    // SAFETY: the name's FileNameLength bytes lie within
                    // `buf`, checked above; each unit is copied out.
                    .map(|i| unsafe {
                        bytes
                            .add(at + name_at)
                            .cast::<u16>()
                            .add(i)
                            .read_unaligned()
                    })
                    .collect();
                if name != [0x2e] && name != [0x2e, 0x2e] {
                    entries.push(Entry {
                        name: OsString::from_wide(&name),
                        id: info.FileId,
                        folder: info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
                            && info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    });
                }
                match info.NextEntryOffset {
                    0 => break,
                    next => at += next as usize,
                }
            }
        }
    }

    /// The file or folder `id` names on `dir`'s volume, opened without
    /// following a reparse point and without any path.
    pub(super) fn open_by_id(dir: &File, id: i64, access: u32) -> io::Result<File> {
        let descriptor = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id },
        };
        // SAFETY: `dir` is an open handle on the volume and `descriptor` a
        // live FILE_ID_DESCRIPTOR of the size it states; the security
        // attributes parameter is reserved and passed null.
        let handle = unsafe {
            OpenFileById(
                dir.as_raw_handle(),
                &descriptor,
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is new, valid and owned by nothing else.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// Whether `err`, from opening entry `id` of `dir`, means the entry went
    /// after the listing. A file deleted whilst still open refuses every
    /// open with access denied, where one merely denied to this account
    /// still opens asking no access; a deleted id is checked against a new
    /// listing, so an id the volume cannot open is never taken as gone.
    pub(super) fn vanished(dir: &File, id: i64, err: &io::Error) -> io::Result<bool> {
        Ok(match err.raw_os_error().map(|code| code as u32) {
            Some(ERROR_ACCESS_DENIED) => open_by_id(dir, id, 0).is_err(),
            Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_PARAMETER) => {
                !list(dir)?.iter().any(|entry| entry.id == id)
            }
            _ => false,
        })
    }

    /// Counts what `dir` holds against `walk` before anything is changed. A
    /// folder this account cannot list yet is counted but not entered; the
    /// narrowing pass still stops at the bound.
    fn count(
        dir: &File,
        shown: &Path,
        depth: usize,
        walk: Walk,
        left: &mut usize,
    ) -> io::Result<()> {
        for entry in list(dir).map_err(|err| at(shown, err))? {
            take_one(shown, entry.folder, depth, walk, left)?;
            if entry.folder {
                if let Ok(inner) = open_by_id(dir, entry.id, FILE_LIST_DIRECTORY) {
                    count(&inner, &shown.join(&entry.name), depth + 1, walk, left)?;
                }
            }
        }
        Ok(())
    }

    /// Narrows what the folder `dir` is open on holds, deepest first, each
    /// entry opened by its id through `dir`; `shown` names `dir` in errors
    /// and `depth` is how deep its entries lie below the walk's start.
    fn narrow_within(
        dir: &File,
        shown: &Path,
        user: &str,
        ours: (&Descriptor, &Descriptor),
        depth: usize,
        walk: Walk,
        left: &mut usize,
    ) -> io::Result<()> {
        for entry in list(dir).map_err(|err| at(shown, err))? {
            let path = shown.join(&entry.name);
            let opened = match open_by_id(dir, entry.id, READ_CONTROL | FILE_READ_ATTRIBUTES) {
                Ok(opened) => opened,
                Err(err) if vanished(dir, entry.id, &err).map_err(|e| at(shown, e))? => continue,
                Err(err) => return Err(at(&path, err)),
            };
            let kind = opened.metadata().map_err(|err| at(&path, err))?.file_type();
            if kind.is_symlink() {
                continue;
            }
            take_one(shown, kind.is_dir(), depth, walk, left)?;
            let identity = crate::file_identity_from_file(&opened)
                .ok_or_else(|| at(&path, io::Error::other("its file id could not be read")))?;
            if identity.file != entry.id as u64 {
                return Err(at(
                    &path,
                    io::Error::other("it changed whilst its folder was walked"),
                ));
            }
            if !kind.is_dir() && identity.links > 1 {
                return Err(at(
                    &path,
                    io::Error::other(format!(
                        "{} hard links name it; refusing to change a file shared with another name",
                        identity.links
                    )),
                ));
            }
            let list_too = if kind.is_dir() {
                FILE_LIST_DIRECTORY
            } else {
                0
            };
            let narrowing = Narrowing::start(&path, &opened, user, |access| {
                open_by_id(dir, entry.id, access | list_too)
            })?;
            if kind.is_dir() {
                narrow_within(&narrowing.file, &path, user, ours, depth + 1, walk, left)?;
            }
            narrowing.finish(if kind.is_dir() { ours.1 } else { ours.0 })?;
        }
        Ok(())
    }

    /// Narrows what the folder `dir` is open on holds, not the folder itself,
    /// once a read-only pass has found the tree within `walk`; `shown` names
    /// it in errors. `dir` must be open with FILE_LIST_DIRECTORY.
    pub(super) fn narrow_held(dir: &File, shown: &Path, user: &str, walk: Walk) -> io::Result<()> {
        let mut left = walk.entries;
        count(dir, shown, 1, walk, &mut left)?;
        let file = Descriptor::parse(&sddl(user, false))?;
        let folder = Descriptor::parse(&sddl(user, true))?;
        let mut left = walk.entries;
        narrow_within(dir, shown, user, (&file, &folder), 1, walk, &mut left)
    }

    pub(super) fn dir_as(dir: &Path, user: &str, walk: Walk) -> io::Result<()> {
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let name = wide(dir)?;
        let folder = Descriptor::parse(&sddl(user, true))?;
        let attributes = folder.attributes();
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
        let opened = open(dir, READ_CONTROL | FILE_READ_ATTRIBUTES)?;
        let meta = opened.metadata()?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is a link, junction or file, not a folder; refusing to follow it",
                    dir.display()
                ),
            ));
        }
        if let Err(err) = require_acls(&opened) {
            drop(opened);
            if created {
                let _ = std::fs::remove_dir(dir);
            }
            return Err(err);
        }
        if created || Current::read(&opened)?.matches(&folder)? {
            return Ok(());
        }
        // The folder is narrowed last, so a walk that fails leaves it to be
        // walked again by the next call; its entries are walked through the
        // handle checked to be the folder just opened.
        let narrowing = Narrowing::start(dir, &opened, user, |access| {
            open(dir, access | FILE_LIST_DIRECTORY)
        })?;
        narrow_held(&narrowing.file, dir, user, walk)?;
        narrowing.finish(&folder)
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
        // SIDs, not SDDL, which writes some accounts as aliases (`LA`).
        let user = windows::current_user().unwrap();
        let acl = get_acl(
            path,
            "$sid = [Security.Principal.SecurityIdentifier]; 'owner ' + $acl.GetOwner($sid).Value; 'protected ' + $acl.AreAccessRulesProtected; foreach ($rule in $acl.GetAccessRules($true, $true, $sid)) { 'entry ' + $rule.IdentityReference.Value }",
        );
        let shown = format!("{}: {acl}", path.display());
        assert!(
            acl.lines()
                .any(|line| line.trim() == format!("owner {user}")),
            "not owned by {user}: {shown}"
        );
        assert!(acl.contains("protected True"), "inherits: {shown}");
        let entries: Vec<&str> = acl
            .lines()
            .filter_map(|l| l.strip_prefix("entry "))
            .collect();
        assert!(!entries.is_empty(), "no entries: {shown}");
        for entry in entries {
            assert!(
                [user.as_str(), "S-1-5-18", "S-1-5-32-544"].contains(&entry.trim()),
                "lets in {entry}: {shown}"
            );
        }
    }
}

/// Test support: the owner and DACL of `path` as SDDL, read by PowerShell.
#[cfg(all(windows, any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub fn sddl_of(path: &Path) -> String {
    get_acl(path, "$acl.GetSecurityDescriptorSddlForm('Owner,Access')")
        .trim()
        .to_owned()
}

/// Runs `script` in Windows PowerShell with `$acl` set to `path`'s ACL.
#[cfg(all(windows, any(test, feature = "test-helpers")))]
fn get_acl(path: &Path, script: &str) -> String {
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!(
            "$acl = Get-Acl -LiteralPath $env:HERMES_ACL_PATH; {script}"
        ))
        .env("HERMES_ACL_PATH", path)
        // PowerShell 7's module path, as CI sets it, stops Windows PowerShell
        // loading Get-Acl.
        .env_remove("PSModulePath")
        .output()
        .unwrap();
    assert!(out.status.success(), "Get-Acl {}: {out:?}", path.display());
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[cfg(all(test, windows))]
mod tests;

#[cfg(all(test, unix))]
mod unix_tests {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    /// A volume that refuses chmod must still take a folder that is 0700
    /// already; any chmod, even to the same mode, moves the change time.
    #[test]
    fn a_folder_already_0700_is_not_changed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("sessions");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let changed = |path: &std::path::Path| {
            let meta = std::fs::metadata(path).unwrap();
            (meta.ctime(), meta.ctime_nsec())
        };
        let before = changed(&folder);
        std::thread::sleep(std::time::Duration::from_millis(50));

        super::create_dir_owner_only(&folder).unwrap();

        assert_eq!(changed(&folder), before, "the folder was chmodded again");
    }
}
