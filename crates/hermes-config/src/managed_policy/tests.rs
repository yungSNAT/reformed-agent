use std::path::{Path, PathBuf};

use hermes_core::authority::{
    ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
    PermissionEnvelope, PermissionMode, PrincipalId, PrincipalKind, ProfileId,
};

use super::*;

struct MockPolicyFs {
    result: Result<Option<Vec<u8>>, ManagedPolicyError>,
}

impl PolicyFs for MockPolicyFs {
    fn verify_and_read(
        &self,
        _path: &Path,
        _max_bytes: u64,
    ) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
        self.result.clone()
    }
}

#[test]
fn parses_valid_v1_policy_and_normalizes_fields() {
    let raw = r#"{
        "schema_version": 1,
        "organization": "  Example Engineering  ",
        "support_url": " https://security.example.com/help ",
        "limits": {
            "max_permission_mode": "auto_accept_edits",
            "allowed_providers": ["Ollama", "anthropic", "ollama"],
            "allow_remote_access": false,
            "telemetry": false
        }
    }"#;
    let p = parse_managed_policy_json(raw).expect("valid policy");
    assert_eq!(p.schema_version, 1);
    assert_eq!(p.organization, "Example Engineering");
    assert_eq!(
        p.support_url.as_deref(),
        Some("https://security.example.com/help")
    );
    assert_eq!(
        p.limits.max_permission_mode,
        Some(PermissionMode::AutoAcceptEdits)
    );
    assert_eq!(
        p.limits.allowed_providers.as_deref(),
        Some(&["anthropic".to_owned(), "ollama".to_owned()][..])
    );
    assert_eq!(p.limits.allow_remote_access, Some(false));
    assert_eq!(p.limits.telemetry, Some(false));
}

#[test]
fn rejects_duplicate_keys_unknown_fields_bad_versions_and_bad_values() {
    // Top-level and nested duplicate keys must fail closed.
    let dup_top = r#"{"schema_version":1,"organization":"A","organization":"B"}"#;
    assert!(matches!(
        parse_managed_policy_json(dup_top),
        Err(ManagedPolicyError::InvalidJson(_))
    ));
    let dup_nested =
        r#"{"schema_version":1,"organization":"A","limits":{"telemetry":false,"telemetry":true}}"#;
    assert!(matches!(
        parse_managed_policy_json(dup_nested),
        Err(ManagedPolicyError::InvalidJson(_))
    ));

    // Unknown top-level and nested fields must fail closed.
    let unk_top = r#"{"schema_version":1,"organization":"A","extra":true}"#;
    assert!(matches!(
        parse_managed_policy_json(unk_top),
        Err(ManagedPolicyError::InvalidJson(_))
    ));
    let unk_nested = r#"{"schema_version":1,"organization":"A","limits":{"unknown_key":1}}"#;
    assert!(matches!(
        parse_managed_policy_json(unk_nested),
        Err(ManagedPolicyError::InvalidJson(_))
    ));

    // Unsupported schema version & extra JSON scalar types (null, negative, float).
    let bad_ver = r#"{"schema_version":2,"organization":"A","support_url":null}"#;
    assert_eq!(
        parse_managed_policy_json(bad_ver),
        Err(ManagedPolicyError::UnsupportedVersion(2))
    );
    assert!(matches!(
        parse_managed_policy_json(r#"{"schema_version":-1,"organization":"A"}"#),
        Err(ManagedPolicyError::InvalidJson(_))
    ));
    assert!(matches!(
        parse_managed_policy_json(r#"{"schema_version":1.5,"organization":"A"}"#),
        Err(ManagedPolicyError::InvalidJson(_))
    ));

    // Invalid organization, support_url scheme, and provider names.
    assert!(matches!(
        parse_managed_policy_json(r#"{"schema_version":1,"organization":"   "}"#),
        Err(ManagedPolicyError::InvalidValue(_))
    ));
    assert!(matches!(
        parse_managed_policy_json(
            r#"{"schema_version":1,"organization":"A","support_url":"javascript:alert(1)"}"#
        ),
        Err(ManagedPolicyError::InvalidValue(_))
    ));
    assert!(matches!(
        parse_managed_policy_json(
            r#"{"schema_version":1,"organization":"A","support_url":"not a url"}"#
        ),
        Err(ManagedPolicyError::InvalidValue(_))
    ));
    assert!(matches!(
        parse_managed_policy_json(
            r#"{"schema_version":1,"organization":"A","limits":{"allowed_providers":["bad provider!"]}}"#
        ),
        Err(ManagedPolicyError::InvalidValue(_))
    ));
}

#[test]
fn effective_policy_intersects_monotonically_and_never_widens() {
    let policy = parse_managed_policy_json(
        r#"{
            "schema_version": 1,
            "organization": "Acme",
            "limits": {
                "max_permission_mode": "auto_accept_edits",
                "allowed_providers": ["anthropic"],
                "allow_remote_access": false,
                "telemetry": false
            }
        }"#,
    )
    .expect("policy");

    // FullAccess is narrowed down to AutoAcceptEdits and git hooks disabled.
    let make_auth = |mode: PermissionMode| {
        ExecutionAuthority::try_new_with_permissions(
            ExecutionOrigin::Cli,
            PrincipalId::opaque(PrincipalKind::Cli, "op"),
            ProfileId::default_profile(),
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Strict,
            NetworkPolicy::Full,
            PermissionEnvelope::from_mode(mode),
        )
        .expect("authority")
    };
    let full = make_auth(PermissionMode::FullAccess);
    let narrowed = apply_managed_policy(&full, &policy);
    assert_eq!(
        narrowed.permission_envelope().effective_mode(),
        PermissionMode::AutoAcceptEdits
    );
    assert!(!narrowed
        .permission_envelope()
        .allow_git_hooks_without_prompt());

    // Supervised stays Supervised (policy NEVER widens authority).
    let supervised = make_auth(PermissionMode::Supervised);
    let still_supervised = apply_managed_policy(&supervised, &policy);
    assert_eq!(
        still_supervised.permission_envelope().effective_mode(),
        PermissionMode::Supervised
    );

    // Policy without max_permission_mode leaves authority unchanged.
    let no_cap =
        parse_managed_policy_json(r#"{"schema_version":1,"organization":"Acme"}"#).expect("no cap");
    assert_eq!(apply_managed_policy(&full, &no_cap), full);

    assert!(is_provider_allowed(Some(&policy), "ANTHROPIC"));
    assert!(!is_provider_allowed(Some(&policy), "openai"));
    assert!(is_provider_allowed(None, "openai"));
    assert!(!remote_access_allowed(Some(&policy), true));
    assert!(remote_access_allowed(None, true));
    assert!(!telemetry_allowed(Some(&policy), true));
    assert!(telemetry_allowed(None, true));
}

#[test]
fn loader_handles_absent_oversized_non_utf8_errors_and_system_fs() {
    let absent = MockPolicyFs { result: Ok(None) };
    assert_eq!(
        load_managed_policy_with(Path::new("/etc/reformed-agent/policy.json"), &absent),
        Ok(None)
    );

    let too_big = MockPolicyFs {
        result: Ok(Some(vec![b' '; (MAX_POLICY_BYTES + 1) as usize])),
    };
    assert!(matches!(
        load_managed_policy_with(Path::new("/etc/reformed-agent/policy.json"), &too_big),
        Err(ManagedPolicyError::TooLarge { .. })
    ));

    let bad_utf8 = MockPolicyFs {
        result: Ok(Some(vec![0xff, 0xfe])),
    };
    assert!(matches!(
        load_managed_policy_with(Path::new("/etc/reformed-agent/policy.json"), &bad_utf8),
        Err(ManagedPolicyError::InvalidJson(_))
    ));

    let untrusted = MockPolicyFs {
        result: Err(ManagedPolicyError::UntrustedLocation("bad owner".into())),
    };
    let err = load_managed_policy_with(Path::new("/etc/reformed-agent/policy.json"), &untrusted)
        .unwrap_err();
    assert!(err.to_string().contains("untrusted"));

    // Display coverage for every error variant.
    for e in [
        ManagedPolicyError::UnsafeFileType("sym".into()),
        ManagedPolicyError::Unreadable("io".into()),
        ManagedPolicyError::TooLarge { bytes: 2, limit: 1 },
        ManagedPolicyError::InvalidJson("bad".into()),
        ManagedPolicyError::UnsupportedVersion(9),
        ManagedPolicyError::InvalidValue("v".into()),
    ] {
        assert!(!e.to_string().is_empty());
    }

    // SystemPolicyFs rejects relative paths and returns Ok(None) for absent file in temp dir.
    let rel_err = SystemPolicyFs
        .verify_and_read(Path::new("relative/policy.json"), MAX_POLICY_BYTES)
        .unwrap_err();
    assert!(matches!(rel_err, ManagedPolicyError::UntrustedLocation(_)));
    assert!(default_managed_policy_path().is_absolute());
    let _ = load_managed_policy();

    let tmp = tempfile::tempdir().expect("tempdir");
    #[cfg(windows)]
    {
        let absent_path = tmp.path().join("absent_policy.json");
        assert_eq!(
            SystemPolicyFs.verify_and_read(&absent_path, MAX_POLICY_BYTES),
            Ok(None)
        );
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
        let hosts = Path::new(r"C:\Windows\System32\drivers\etc\hosts");
        if hosts.exists() {
            let _ = SystemPolicyFs.verify_and_read(hosts, MAX_POLICY_BYTES);
        }
        // Exercise Windows error & trust-helper branches for 100% Windows coverage.
        assert!(matches!(
            SystemPolicyFs.verify_and_read(tmp.path(), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::Unreadable(_))
        ));
        assert!(matches!(
            super::windows::require_trusted(false, "bad"),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert!(matches!(
            super::windows::check_regular_non_reparse(0, false),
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
        assert!(matches!(
            super::windows::check_write_ace_trust(0x4000_0000, "S-1-5-32-545"),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert!(super::windows::sid_to_string(std::ptr::null_mut()).is_none());
        let mut bogus_sid = [0u8; 8];
        assert!(super::windows::sid_to_string(bogus_sid.as_mut_ptr().cast()).is_none());
        assert!(matches!(
            super::windows::verify_owner_and_dacl(std::ptr::null_mut()),
            Err(ManagedPolicyError::Unreadable(_))
        ));
        let mut non_allow_ace = [1u8, 0, 4, 0];
        assert!(super::windows::check_ace_ptr(non_allow_ace.as_mut_ptr().cast()).is_ok());
    }
    // User-owned file in temp dir must be rejected as untrusted on both Unix and Windows.
    let untrusted_file = tmp.path().join("policy.json");
    std::fs::write(
        &untrusted_file,
        r#"{"schema_version":1,"organization":"T"}"#,
    )
    .expect("write");
    let res = SystemPolicyFs.verify_and_read(&untrusted_file, MAX_POLICY_BYTES);
    assert!(res.is_err());

    // Valid policy loaded through mock seam.
    let ok_fs = MockPolicyFs {
        result: Ok(Some(
            br#"{"schema_version":1,"organization":"Ok","limits":{"telemetry":false}}"#.to_vec(),
        )),
    };
    let loaded = load_managed_policy_with(&PathBuf::from("/p.json"), &ok_fs)
        .expect("ok")
        .expect("some");
    assert_eq!(loaded.organization, "Ok");
}

#[test]
fn system_fs_unix_trust_and_schema_expecting_paths() {
    #[cfg(unix)]
    {
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert_eq!(
            SystemPolicyFs.verify_and_read(
                Path::new("/etc/reformed-agent-nonexistent-test-dir/policy.json"),
                MAX_POLICY_BYTES
            ),
            Ok(None)
        );
        assert_eq!(
            SystemPolicyFs.verify_and_read(
                Path::new("/etc/reformed-agent-nonexistent-policy.json"),
                MAX_POLICY_BYTES
            ),
            Ok(None)
        );
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/etc/../etc/policy.json"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UntrustedLocation(_))
        ));
        assert!(matches!(
            SystemPolicyFs
                .verify_and_read(Path::new("/etc/bad\0dir/policy.json"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::Unreadable(_))
        ));
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/etc/hosts/policy.json"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UnsafeFileType(_))
        ));
        assert!(SystemPolicyFs
            .verify_and_read(Path::new("/etc/hosts"), MAX_POLICY_BYTES)
            .expect("read /etc/hosts")
            .is_some());
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/etc/hosts"), 1),
            Err(ManagedPolicyError::TooLarge { .. })
        ));
        assert!(matches!(
            SystemPolicyFs.verify_and_read(Path::new("/etc/ssl"), MAX_POLICY_BYTES),
            Err(ManagedPolicyError::UnsafeFileType(_))
        ));
        if std::fs::symlink_metadata("/etc/mtab").is_ok_and(|m| m.file_type().is_symlink()) {
            assert!(matches!(
                SystemPolicyFs.verify_and_read(Path::new("/etc/mtab"), MAX_POLICY_BYTES),
                Err(ManagedPolicyError::UnsafeFileType(_))
            ));
        }
        if Path::new("/etc/shadow").exists() {
            let _ = SystemPolicyFs.verify_and_read(Path::new("/etc/shadow"), MAX_POLICY_BYTES);
        }
    }
    assert!(
        <super::schema::NoDupJson as serde::Deserialize>::deserialize(
            serde::de::value::BytesDeserializer::<serde::de::value::Error>::new(b"x")
        )
        .is_err()
    );
}
