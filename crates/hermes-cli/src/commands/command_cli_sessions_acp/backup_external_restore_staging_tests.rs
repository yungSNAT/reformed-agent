use super::confined_fs::{ConfinedFsError, RestoredFileId, RestoredFileMeta};
#[cfg(unix)]
use super::hardening_tests::write_tar_gz_with_meta;
#[cfg(any(unix, windows))]
use super::tests::open_tar_gz;
#[cfg(any(target_os = "linux", windows))]
use super::tests::write_tar_gz;
use super::*;
use std::collections::HashSet;
use tempfile::tempdir;

#[test]
fn s13_i3_mtime_overflow_fails_without_residue_and_128bit_upper_bits_stay_distinct() {
    let tmp = tempdir().unwrap();
    let hermes = tmp.path().join("home/.hermes");
    std::fs::create_dir_all(&hermes).unwrap();
    let hermes_canon = hermes.canonicalize().unwrap();

    let overflow_meta = RestoredFileMeta {
        mtime: Some(u64::MAX),
        ..RestoredFileMeta::default()
    };
    let err = write_confined_file(
        &hermes_canon,
        Path::new("overflow.txt"),
        &mut &b"data"[..],
        overflow_meta,
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)));
    assert!(!hermes.join("overflow.txt").exists());
    let residue: Vec<_> = std::fs::read_dir(&hermes)
        .unwrap()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.contains(".hermes-restore-") || name.contains(".hermes-stage-")
        })
        .collect();
    assert!(residue.is_empty(), "temp residue leaked: {residue:?}");

    let lower_same_a = RestoredFileId {
        volume: 7,
        file_id: (1_u128 << 64) | 0x0000_0000_0000_002a_u128,
    };
    let lower_same_b = RestoredFileId {
        volume: 7,
        file_id: (2_u128 << 64) | 0x0000_0000_0000_002a_u128,
    };
    assert_ne!(lower_same_a, lower_same_b);
    let ids = HashSet::from([lower_same_a, lower_same_b]);
    assert_eq!(ids.len(), 2);
}

#[cfg(unix)]
fn spawn_stage_tamper_worker(
    dir: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<()> {
    use std::sync::atomic::Ordering;
    std::thread::spawn(move || {
        let mut sweeps = 0usize;
        while sweeps == 0 || !stop.load(Ordering::Relaxed) {
            sweeps += 1;
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                if entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".hermes-stage-")
                {
                    let p = entry.path().join("payload");
                    if std::fs::remove_file(&p).is_ok() {
                        let _ = std::fs::write(&p, b"rogue");
                    }
                }
            }
            std::thread::yield_now();
        }
    })
}

#[cfg(unix)]
fn assert_verify_entry_identity_rejects_mismatch(dir: &Path) {
    use rustix::fs::{Mode, OFlags, CWD};
    use std::ffi::OsStr;
    use std::os::unix::fs::MetadataExt;

    std::fs::write(dir.join("a"), b"one").unwrap();
    std::fs::write(dir.join("b"), b"two").unwrap();
    let meta_b = std::fs::metadata(dir.join("b")).unwrap();
    let dir_fd = rustix::fs::openat(
        CWD,
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();
    let mismatch = super::confined_fs::verify_entry_identity(
        &dir_fd,
        OsStr::new("a"),
        &RestoredFileId {
            volume: meta_b.dev(),
            file_id: u128::from(meta_b.ino()),
        },
    );
    assert!(matches!(mismatch, Err(ConfinedFsError::Extract(_))));
}

#[cfg(unix)]
#[test]
fn s11_unix_staged_publish_matches_current_id_under_concurrency_and_rejects_mismatch() {
    use std::os::unix::fs::MetadataExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("stage-test");
    let probe = dir.join(".hermes-stage-probe");
    std::fs::create_dir_all(&probe).unwrap();
    std::fs::write(probe.join("payload"), b"seed").unwrap();
    assert_verify_entry_identity_rejects_mismatch(&dir);

    let stop = Arc::new(AtomicBool::new(false));
    let attacker = spawn_stage_tamper_worker(dir.clone(), stop.clone());
    let mut succeeded = 0usize;
    for idx in 0..25u32 {
        let body = format!("valid-{idx}");
        if let Ok(outcome) = write_confined_file(
            &dir,
            Path::new("target.txt"),
            &mut body.as_bytes(),
            RestoredFileMeta::default(),
        ) {
            succeeded += 1;
            let live = std::fs::metadata(dir.join("target.txt")).unwrap();
            assert_eq!(u128::from(live.ino()), outcome.current_id.file_id);
            assert_ne!(
                std::fs::read_to_string(dir.join("target.txt")).unwrap(),
                "rogue"
            );
        }
    }
    stop.store(true, Ordering::Relaxed);
    attacker.join().unwrap();
    assert!(succeeded > 0);
    std::fs::remove_dir_all(&probe).unwrap();
    assert!(std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .all(|e| !e.file_name().to_string_lossy().starts_with(".hermes-stage-")));
}

#[cfg(unix)]
#[test]
fn s14_unix_explicit_mode_000_is_preserved_for_non_secret_while_secret_uses_0600() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("mode000.tar.gz");
    write_tar_gz_with_meta(
        &archive_path,
        &[
            ("hermes/locked.txt", 0o000, 1_700_000_000, b"locked"),
            ("external/.openviking/auth.json", 0o000, 1_700_000_000, b"{}"),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (2, 1));
    assert_eq!(
        std::fs::metadata(hermes.join("locked.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o000
    );
    assert_eq!(
        std::fs::metadata(home.join(".openviking/auth.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[cfg(target_os = "linux")]
#[test]
fn s15_linux_restores_beneath_search_only_ancestor_directory() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = tempdir().unwrap();
    let gate = tmp.path().join("gate");
    let home = gate.join("home");
    let hermes = home.join(".hermes");
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("search_only.tar.gz");
    write_tar_gz(
        &archive_path,
        &[("hermes/ok.txt", tar::EntryType::Regular, b"traversed")],
    );

    std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o111)).unwrap();
    let _restore = RestorePerm(gate);

    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 1);
    assert_eq!(std::fs::read_to_string(hermes.join("ok.txt")).unwrap(), "traversed");
}

#[cfg(windows)]
mod win_acl_helpers {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    fn wide_ptr_to_string_and_free(ptr: *mut u16) -> String {
        assert!(!ptr.is_null());
        let mut len = 0usize;
        // SAFETY: Win32 SDDL/SID helper returned a NUL-terminated UTF-16 buffer allocated with LocalAlloc.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            LocalFree(ptr as HLOCAL);
            s
        }
    }

    pub(super) fn read_dacl_and_owner_sddl(path: &Path) -> (String, String) {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap();
        let mut owner_sid: PSID = std::ptr::null_mut::<c_void>() as PSID;
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `file` is open and out-pointers are valid writable slots.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let err = unsafe {
            GetSecurityInfo(
                file.as_raw_handle() as _,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner_sid,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(err, 0);
        let (mut sid_ptr, mut dacl_ptr) = (std::ptr::null_mut::<u16>(), std::ptr::null_mut::<u16>());
        // SAFETY: `owner_sid` and `sd` are valid outputs from `GetSecurityInfo`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_ne!(unsafe { ConvertSidToStringSidW(owner_sid, &mut sid_ptr) }, 0);
        // SAFETY: `sd` is valid until `LocalFree(sd)` below.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok_dacl = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut dacl_ptr,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok_dacl, 0);
        let res = (wide_ptr_to_string_and_free(sid_ptr), wide_ptr_to_string_and_free(dacl_ptr));
        // SAFETY: `sd` was allocated by `GetSecurityInfo`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        res
    }

    pub(super) fn apply_sddl_protected_dacl(path: &Path, sddl: &str) {
        const READ_CONTROL: u32 = 0x0002_0000;
        const WRITE_DAC: u32 = 0x0004_0000;
        let wide: Vec<u16> = OsStr::new(sddl).encode_wide().chain([0]).collect();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16 SDDL.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0);
        let (mut present, mut defaulted, mut dacl) = (0i32, 0i32, std::ptr::null_mut::<ACL>());
        // SAFETY: `sd` is a valid security descriptor from `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_ne!(unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) }, 0);
        let file = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .open(path)
            .unwrap();
        // SAFETY: `file` has `WRITE_DAC` and `dacl` lives inside `sd`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let err = unsafe {
            SetSecurityInfo(
                file.as_raw_handle() as _,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: `sd` must be freed via `LocalFree`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        assert_eq!(err, 0);
    }
}

#[cfg(windows)]
#[test]
fn s12_windows_replacement_preserves_narrower_existing_acl() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let ov = home.join(".openviking");
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&ov).unwrap();
    let target = ov.join("auth.json");
    std::fs::write(&target, b"old-secret").unwrap();

    let (owner_sid, parent_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&ov);
    let narrow_sddl = format!("D:P(A;;FA;;;{owner_sid})");
    win_acl_helpers::apply_sddl_protected_dacl(&target, &narrow_sddl);
    let (_, before_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&target);
    assert_ne!(before_dacl, parent_dacl);
    assert!(before_dacl.starts_with("D:P"), "expected protected DACL, got {before_dacl}");
    assert!(!before_dacl.contains(";ID;"), "expected no inherited ACEs, got {before_dacl}");

    let archive_path = tmp.path().join("acl.tar.gz");
    write_tar_gz(
        &archive_path,
        &[("external/.openviking/auth.json", tar::EntryType::Regular, b"new-secret")],
    );
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, [ov]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new-secret");

    let (_, after_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&target);
    assert_eq!(after_dacl, before_dacl);
}
