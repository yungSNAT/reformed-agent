use std::path::Path;

use super::*;

#[cfg(windows)]
#[test]
fn windows_discovery_ancestry_and_acl_hardening() {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_READ_DATA, READ_CONTROL, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::SystemServices::{
        ACCESS_ALLOWED_ACE_TYPE, ACCESS_ALLOWED_CALLBACK_ACE_TYPE, ACCESS_DENIED_ACE_TYPE,
    };

    // Environment changes to ProgramData must NOT redirect Known Folder discovery.
    let _guard = crate::managed_gateway::test_lock::lock();
    let baseline = default_managed_policy_path().expect("baseline path");
    let orig = std::env::var_os("ProgramData");
    let tmp = tempfile::tempdir().expect("tempdir");
    // SAFETY: serialized via `managed_gateway::test_lock::lock()` and restored immediately below.
    unsafe { std::env::set_var("ProgramData", tmp.path()) };
    let after_env = default_managed_policy_path().expect("known folder path");
    match orig {
        Some(v) => unsafe { std::env::set_var("ProgramData", v) },
        None => unsafe { std::env::remove_var("ProgramData") },
    }
    assert_eq!(baseline, after_env);
    assert!(!after_env.starts_with(tmp.path()));

    // Trusted absence under a trusted Windows system directory returns Ok(None).
    let trusted_absent = Path::new(r"C:\Windows\System32\drivers\etc\reformed-agent-absent.json");
    assert_eq!(
        SystemPolicyFs.verify_and_read(trusted_absent, MAX_POLICY_BYTES),
        Ok(None)
    );
    let trusted_absent_dir =
        Path::new(r"C:\Windows\System32\drivers\etc\reformed-agent-absent-dir\policy.json");
    assert_eq!(
        SystemPolicyFs.verify_and_read(trusted_absent_dir, MAX_POLICY_BYTES),
        Ok(None)
    );
    assert!(matches!(
        SystemPolicyFs.verify_and_read(
            Path::new(r"C:\Windows\..\Windows\policy.json"),
            MAX_POLICY_BYTES
        ),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    assert!(matches!(
        SystemPolicyFs.verify_and_read(Path::new(r"C:\"), MAX_POLICY_BYTES),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));

    let services = Path::new(r"C:\Windows\System32\drivers\etc\services");
    if services.exists() {
        assert!(SystemPolicyFs
            .verify_and_read(services, MAX_POLICY_BYTES)
            .expect("read trusted Windows services")
            .is_some());
        assert!(matches!(
            SystemPolicyFs.verify_and_read(services, 1),
            Err(ManagedPolicyError::TooLarge { .. })
        ));
    }

    // Read-only ACE covering READ_CONTROL | SYNCHRONIZE | FILE_READ_DATA is accepted.
    assert!(super::windows::check_write_ace_trust(
        READ_CONTROL | SYNCHRONIZE | FILE_READ_DATA,
        "S-1-5-32-545",
        super::windows::DIR_WRITE_MASK
    )
    .is_ok());
    // FILE_DELETE_CHILD on a directory is rejected for untrusted SIDs.
    assert!(matches!(
        super::windows::check_write_ace_trust(
            FILE_DELETE_CHILD,
            "S-1-5-32-545",
            super::windows::DIR_WRITE_MASK
        ),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    assert!(matches!(
        super::windows::check_regular_non_reparse(FILE_ATTRIBUTE_REPARSE_POINT, true),
        Err(ManagedPolicyError::UnsafeFileType(_))
    ));
    assert!(matches!(
        super::windows::check_dir_non_reparse(FILE_ATTRIBUTE_REPARSE_POINT, true),
        Err(ManagedPolicyError::UnsafeFileType(_))
    ));
    assert!(matches!(
        super::windows::check_owner_sid(None),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    assert!(matches!(
        super::windows::check_owner_sid(Some("S-1-5-32-545")),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    assert!(super::windows::check_owner_sid(Some(
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464"
    ))
    .is_ok());
    assert!(super::windows::sid_to_string(std::ptr::null_mut()).is_none());
    let mut bogus_sid = [0u8; 8];
    assert!(super::windows::sid_to_string(bogus_sid.as_mut_ptr().cast()).is_none());
    assert!(matches!(
        super::windows::verify_owner_and_dacl(
            std::ptr::null_mut(),
            super::windows::FILE_WRITE_MASK
        ),
        Err(ManagedPolicyError::Unreadable(_))
    ));

    // ACE type and size enforcement: deny allowed, undersized/malformed/callback allow rejected.
    let mut deny_ace = [ACCESS_DENIED_ACE_TYPE as u8, 0, 4, 0];
    assert!(super::windows::check_ace_ptr(
        deny_ace.as_mut_ptr().cast(),
        super::windows::FILE_WRITE_MASK
    )
    .is_ok());
    let mut malformed_hdr = [ACCESS_DENIED_ACE_TYPE as u8, 0, 2, 0];
    assert!(matches!(
        super::windows::check_ace_ptr(
            malformed_hdr.as_mut_ptr().cast(),
            super::windows::FILE_WRITE_MASK
        ),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    let mut undersized_allow = [ACCESS_ALLOWED_ACE_TYPE as u8, 0, 4, 0];
    assert!(matches!(
        super::windows::check_ace_ptr(
            undersized_allow.as_mut_ptr().cast(),
            super::windows::FILE_WRITE_MASK
        ),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    let mut callback_allow = [
        ACCESS_ALLOWED_CALLBACK_ACE_TYPE as u8,
        0,
        12,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    assert!(matches!(
        super::windows::check_ace_ptr(
            callback_allow.as_mut_ptr().cast(),
            super::windows::FILE_WRITE_MASK
        ),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
    let mut inherit_only_allow = [
        ACCESS_ALLOWED_ACE_TYPE as u8,
        0x08,
        12,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ];
    assert!(super::windows::check_ace_ptr(
        inherit_only_allow.as_mut_ptr().cast(),
        super::windows::DIR_WRITE_MASK
    )
    .is_ok());
    let mut undersized_inherit_only = [ACCESS_ALLOWED_ACE_TYPE as u8, 0x08, 4, 0];
    assert!(matches!(
        super::windows::check_ace_ptr(
            undersized_inherit_only.as_mut_ptr().cast(),
            super::windows::DIR_WRITE_MASK
        ),
        Err(ManagedPolicyError::UntrustedLocation(_))
    ));
}

#[test]
fn system_fs_unix_openat_and_schema_expecting_paths() {
    #[cfg(unix)]
    {
        #[cfg(target_os = "macos")]
        const TRUSTED_ETC: &str = "/private/etc";
        #[cfg(not(target_os = "macos"))]
        const TRUSTED_ETC: &str = "/etc";

        // macOS ACL tag classifier: deny tolerated, allow and unknown rejected.
        assert!(
            super::unix::check_macos_acl_tag(super::unix::MACOS_ACL_EXTENDED_DENY, "dir").is_ok()
        );
        assert!(matches!(
            super::unix::check_macos_acl_tag(super::unix::MACOS_ACL_EXTENDED_ALLOW, "dir"),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert!(matches!(
            super::unix::check_macos_acl_tag(99, "dir"),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));

        #[cfg(target_os = "macos")]
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/etc/hosts"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UnsafeFileType(_))
        ));

        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert_eq!(
            SystemPolicyFs.verify_and_read(
                &Path::new(TRUSTED_ETC).join("reformed-agent-nonexistent-test-dir/policy.json"),
                MAX_POLICY_BYTES
            ),
            Ok(None)
        );
        assert_eq!(
            SystemPolicyFs.verify_and_read(
                &Path::new(TRUSTED_ETC).join("reformed-agent-nonexistent-policy.json"),
                MAX_POLICY_BYTES
            ),
            Ok(None)
        );
        assert!(matches!(
            SystemPolicyFs.verify_and_read(
                &Path::new(TRUSTED_ETC).join("../etc/policy.json"),
                MAX_POLICY_BYTES
            ),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert!(matches!(
            SystemPolicyFs.verify_and_read(
                &Path::new(TRUSTED_ETC).join("bad\0dir/policy.json"),
                MAX_POLICY_BYTES
            ),
            Err(ManagedPolicyError::Unreadable(_))
        ));
        assert!(matches!(
            SystemPolicyFs.verify_and_read(
                &Path::new(TRUSTED_ETC).join("hosts/policy.json"),
                MAX_POLICY_BYTES
            ),
            Err(ManagedPolicyError::UnsafeFileType(_))
        ));
        assert!(SystemPolicyFs
            .verify_and_read(&Path::new(TRUSTED_ETC).join("hosts"), MAX_POLICY_BYTES)
            .expect("read trusted hosts")
            .is_some());
        assert!(matches!(
            SystemPolicyFs.verify_and_read(&Path::new(TRUSTED_ETC).join("hosts"), 1),
            Err(ManagedPolicyError::TooLarge { .. })
        ));
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new(TRUSTED_ETC), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UnsafeFileType(_))
        ));
        if std::fs::symlink_metadata("/etc/mtab").is_ok_and(|m| m.file_type().is_symlink()) {
            assert!(matches!(
                SystemPolicyFs.verify_and_read(Path::new("/etc/mtab"), MAX_POLICY_BYTES),
                Err(ManagedPolicyError::UnsafeFileType(_))
            ));
        }
    }
    assert!(
        <super::schema::NoDupJson as serde::Deserialize>::deserialize(
            serde::de::value::BytesDeserializer::<serde::de::value::Error>::new(b"x")
        )
        .is_err()
    );
}
