use std::path::Path;

use hermes_config::managed_policy::{ManagedPolicyError, PolicyFs, MAX_POLICY_BYTES};
use hermes_core::authority::PermissionMode;

use super::*;

struct FakePolicyFs {
    result: Result<Option<Vec<u8>>, ManagedPolicyError>,
}

impl FakePolicyFs {
    fn absent() -> Self {
        Self { result: Ok(None) }
    }

    fn json(raw: &str) -> Self {
        Self {
            result: Ok(Some(raw.as_bytes().to_vec())),
        }
    }

    fn err(err: ManagedPolicyError) -> Self {
        Self { result: Err(err) }
    }
}

impl PolicyFs for FakePolicyFs {
    fn verify_and_read(
        &self,
        _path: &Path,
        _max_bytes: u64,
    ) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
        self.result.clone()
    }
}

const RESTRICTIVE_POLICY: &str = r#"{
  "schema_version": 1,
  "organization": "Example Corp",
  "limits": {
    "max_permission_mode": "supervised",
    "allowed_providers": ["anthropic", "openai"],
    "allow_remote_access": false,
    "telemetry": false
  }
}"#;

#[test]
fn status_reports_absent_active_and_fails_closed_on_error() {
    let default_path = Path::new("/etc/reformed-agent/policy.json");

    let absent_text = render_policy_cli(
        &PolicyCliOptions::default(),
        default_path,
        &FakePolicyFs::absent(),
    )
    .expect("absent status succeeds");
    assert!(absent_text.contains("Managed policy: absent"));

    let active_json = render_policy_cli(
        &PolicyCliOptions {
            action: Some("status".into()),
            json: true,
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::json(RESTRICTIVE_POLICY),
    )
    .expect("active status succeeds");
    let parsed: serde_json::Value = serde_json::from_str(&active_json).expect("valid json");
    assert_eq!(parsed["active"], true);
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["max_permission_mode"], "supervised");
    assert_eq!(parsed["remote_access_allowed"], false);
    assert_eq!(parsed["telemetry_allowed"], false);

    let err = render_policy_cli(
        &PolicyCliOptions::default(),
        default_path,
        &FakePolicyFs::err(ManagedPolicyError::UntrustedLocation(
            "world-writable".into(),
        )),
    )
    .expect_err("untrusted location must fail closed");
    assert!(err.contains("world-writable"));
}

#[test]
fn effective_intersects_mode_provider_remote_and_telemetry() {
    let default_path = Path::new("/etc/reformed-agent/policy.json");

    let no_policy = evaluate_policy_cli(
        &PolicyCliOptions {
            action: Some("effective".into()),
            provider: Some("anthropic".into()),
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::absent(),
    )
    .expect("effective without policy");
    assert!(!no_policy.active);
    assert_eq!(
        no_policy.effective_permission_mode,
        Some(PermissionMode::FullAccess)
    );
    assert_eq!(no_policy.provider_allowed, Some(true));
    assert_eq!(no_policy.remote_access_allowed, Some(true));
    assert_eq!(no_policy.telemetry_allowed, Some(true));

    let clamped_text = render_policy_cli(
        &PolicyCliOptions {
            action: Some("effective".into()),
            mode: Some("full_access".into()),
            provider: Some("openrouter".into()),
            json: false,
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::json(RESTRICTIVE_POLICY),
    )
    .expect("effective with restrictive policy");
    assert!(clamped_text.contains("Effective permission mode: Supervised"));
    assert!(clamped_text.contains("Allowed providers: anthropic, openai"));
    assert!(clamped_text.contains("Provider 'openrouter': denied"));
    assert!(clamped_text.contains("Remote access allowed: false"));
    assert!(clamped_text.contains("Telemetry allowed: false"));

    let allowed_text = render_policy_cli(
        &PolicyCliOptions {
            action: Some("effective".into()),
            mode: Some("supervised".into()),
            provider: Some("Anthropic".into()),
            json: false,
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::json(RESTRICTIVE_POLICY),
    )
    .expect("supervised stays within supervised ceiling");
    assert!(allowed_text.contains("Effective permission mode: Supervised"));
    assert!(allowed_text.contains("Provider 'Anthropic': allowed"));

    let bad_mode = evaluate_policy_cli(
        &PolicyCliOptions {
            action: Some("effective".into()),
            mode: Some("god_mode".into()),
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::absent(),
    )
    .expect_err("invalid mode rejected");
    assert!(bad_mode.contains("invalid permission mode"));
}

#[test]
fn validate_accepts_valid_file_and_rejects_missing_oversized_non_utf8_and_invalid_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let default_path = Path::new("/etc/reformed-agent/policy.json");

    let valid_file = dir.path().join("policy.json");
    std::fs::write(&valid_file, RESTRICTIVE_POLICY).expect("write valid");
    let valid_report = evaluate_policy_cli(
        &PolicyCliOptions {
            action: Some("validate".into()),
            file: Some(valid_file.display().to_string()),
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::absent(),
    )
    .expect("valid policy passes");
    assert!(valid_report.active);
    assert_eq!(valid_report.schema_version, Some(1));
    assert_eq!(
        valid_report.max_permission_mode,
        Some(PermissionMode::Supervised)
    );

    let missing_arg = evaluate_policy_cli(
        &PolicyCliOptions {
            action: Some("validate".into()),
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::absent(),
    )
    .expect_err("missing --file rejected");
    assert!(missing_arg.contains("--file"));

    let missing_file = dir.path().join("nope.json");
    assert!(matches!(
        validate_policy_file(&missing_file),
        Err(ManagedPolicyError::Unreadable(_))
    ));

    assert!(matches!(
        validate_policy_file(dir.path()),
        Err(ManagedPolicyError::UnsafeFileType(_))
    ));

    let oversized = dir.path().join("huge.json");
    std::fs::write(&oversized, vec![b' '; (MAX_POLICY_BYTES as usize) + 1]).expect("write big");
    assert!(matches!(
        validate_policy_file(&oversized),
        Err(ManagedPolicyError::TooLarge { .. })
    ));

    let non_utf8 = dir.path().join("bad-utf8.json");
    std::fs::write(&non_utf8, [0xff, 0xfe, 0x00]).expect("write bad utf8");
    assert!(matches!(
        validate_policy_file(&non_utf8),
        Err(ManagedPolicyError::InvalidJson(_))
    ));

    let bad_schema = dir.path().join("unknown-field.json");
    std::fs::write(
        &bad_schema,
        r#"{"schema_version": 1, "organization": "Example Corp", "extra": true}"#,
    )
    .expect("write bad");
    assert!(matches!(
        validate_policy_file(&bad_schema),
        Err(ManagedPolicyError::InvalidJson(_))
    ));

    let unknown_action = evaluate_policy_cli(
        &PolicyCliOptions {
            action: Some("apply".into()),
            ..Default::default()
        },
        default_path,
        &FakePolicyFs::absent(),
    )
    .expect_err("unknown action rejected");
    assert!(unknown_action.contains("unknown policy action"));
}

#[test]
fn handle_cli_policy_dispatches_validate_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let valid_file = dir.path().join("policy.json");
    std::fs::write(&valid_file, RESTRICTIVE_POLICY).expect("write valid");
    handle_cli_policy(PolicyCliOptions {
        action: Some("validate".into()),
        file: Some(valid_file.display().to_string()),
        json: true,
        ..Default::default()
    })
    .expect("handle_cli_policy validate succeeds");
}
