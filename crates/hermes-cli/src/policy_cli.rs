//! CLI inspection and validation for machine-level managed policy (`T3C-3` / PR 03).
//!
//! Exposes `reformed policy [status | effective | validate --file <path>] [--json]`
//! backed directly by `hermes_config::managed_policy` with fail-closed semantics.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use hermes_config::managed_policy::{
    apply_managed_policy, default_managed_policy_path, is_provider_allowed,
    load_managed_policy_with, parse_managed_policy_json, remote_access_allowed, telemetry_allowed,
    ManagedPolicy, ManagedPolicyError, PolicyFs, SystemPolicyFs, MAX_POLICY_BYTES,
};
use hermes_core::authority::{
    ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
    PermissionMode, PrincipalId, PrincipalKind, ProfileId,
};
use hermes_core::AgentError;
use serde::Serialize;

#[cfg(test)]
#[path = "policy_cli_tests.rs"]
mod tests;

/// Options accepted by `reformed policy`.
#[derive(Debug, Clone, Default)]
pub struct PolicyCliOptions {
    /// Action: `status` (default), `effective`, or `validate`.
    pub action: Option<String>,
    /// Policy file path for `validate --file <path>`.
    pub file: Option<String>,
    /// Optional requested permission mode for `effective --mode <mode>` (defaults to `full_access`).
    pub mode: Option<String>,
    /// Optional provider name to check against `allowed_providers` in `effective`.
    pub provider: Option<String>,
    /// Emit machine-readable JSON.
    pub json: bool,
}

/// Structured output emitted by `reformed policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyCliReport {
    pub action: String,
    pub path: String,
    pub active: bool,
    pub schema_version: Option<u32>,
    pub max_permission_mode: Option<PermissionMode>,
    pub effective_permission_mode: Option<PermissionMode>,
    pub allowed_providers: Option<Vec<String>>,
    pub provider_checked: Option<String>,
    pub provider_allowed: Option<bool>,
    pub remote_access_allowed: Option<bool>,
    pub telemetry_allowed: Option<bool>,
}

/// Runs `reformed policy` against the OS-trusted managed policy path and prints output.
pub fn handle_cli_policy(options: PolicyCliOptions) -> Result<(), AgentError> {
    let default_path =
        default_managed_policy_path().map_err(|err| AgentError::Config(err.to_string()))?;
    let rendered =
        render_policy_cli(&options, &default_path, &SystemPolicyFs).map_err(AgentError::Config)?;
    println!("{rendered}");
    Ok(())
}

/// Evaluates `reformed policy` using an injectable [`PolicyFs`] and renders either JSON or text.
pub fn render_policy_cli(
    options: &PolicyCliOptions,
    default_path: &Path,
    fs: &dyn PolicyFs,
) -> Result<String, String> {
    let report = evaluate_policy_cli(options, default_path, fs)?;
    if options.json {
        serde_json::to_string_pretty(&report)
            .map_err(|err| format!("failed to serialise policy report: {err}"))
    } else {
        Ok(format_policy_report(&report))
    }
}

/// Evaluates `reformed policy` into a typed [`PolicyCliReport`] without printing.
pub fn evaluate_policy_cli(
    options: &PolicyCliOptions,
    default_path: &Path,
    fs: &dyn PolicyFs,
) -> Result<PolicyCliReport, String> {
    let action = options
        .action
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("status");

    match action {
        "status" => {
            let policy = load_managed_policy_with(default_path, fs).map_err(|e| e.to_string())?;
            Ok(build_status_report(default_path, policy.as_ref()))
        }
        "effective" => {
            let requested = match options.mode.as_deref() {
                Some(raw) => PermissionMode::parse(raw).ok_or_else(|| {
                    format!(
                        "invalid permission mode '{raw}'; expected supervised, auto_accept_edits, auto or full_access"
                    )
                })?,
                None => PermissionMode::FullAccess,
            };
            let policy = load_managed_policy_with(default_path, fs).map_err(|e| e.to_string())?;
            Ok(build_effective_report(
                default_path,
                policy.as_ref(),
                requested,
                options.provider.as_deref(),
            ))
        }
        "validate" => {
            let raw_path = options
                .file
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "policy validate requires --file <path>".to_owned())?;
            let path = PathBuf::from(raw_path);
            let policy = validate_policy_file(&path).map_err(|e| e.to_string())?;
            Ok(build_validate_report(&path, &policy))
        }
        other => Err(format!(
            "unknown policy action '{other}'; expected status, effective or validate"
        )),
    }
}

fn build_status_report(path: &Path, policy: Option<&ManagedPolicy>) -> PolicyCliReport {
    PolicyCliReport {
        action: "status".to_owned(),
        path: path.display().to_string(),
        active: policy.is_some(),
        schema_version: policy.map(|p| p.schema_version),
        max_permission_mode: policy.and_then(|p| p.limits.max_permission_mode),
        effective_permission_mode: None,
        allowed_providers: policy.and_then(|p| p.limits.allowed_providers.clone()),
        provider_checked: None,
        provider_allowed: None,
        remote_access_allowed: policy.map(|p| remote_access_allowed(Some(p), true)),
        telemetry_allowed: policy.map(|p| telemetry_allowed(Some(p), true)),
    }
}

fn build_effective_report(
    path: &Path,
    policy: Option<&ManagedPolicy>,
    requested_mode: PermissionMode,
    provider: Option<&str>,
) -> PolicyCliReport {
    let authority = ExecutionAuthority::try_new_with_permissions(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "policy-cli"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
        hermes_core::authority::PermissionEnvelope::from_mode(requested_mode),
    )
    .expect("interactive CLI authority with explicit permission mode is valid");
    let effective = match policy {
        Some(p) => apply_managed_policy(&authority, p),
        None => authority,
    };
    let provider_checked = provider
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let provider_allowed = provider_checked
        .as_deref()
        .map(|name| is_provider_allowed(policy, name));

    PolicyCliReport {
        action: "effective".to_owned(),
        path: path.display().to_string(),
        active: policy.is_some(),
        schema_version: policy.map(|p| p.schema_version),
        max_permission_mode: policy.and_then(|p| p.limits.max_permission_mode),
        effective_permission_mode: Some(effective.permission_envelope().effective_mode()),
        allowed_providers: policy.and_then(|p| p.limits.allowed_providers.clone()),
        provider_checked,
        provider_allowed,
        remote_access_allowed: Some(remote_access_allowed(policy, true)),
        telemetry_allowed: Some(telemetry_allowed(policy, true)),
    }
}

fn build_validate_report(path: &Path, policy: &ManagedPolicy) -> PolicyCliReport {
    PolicyCliReport {
        action: "validate".to_owned(),
        path: path.display().to_string(),
        active: true,
        schema_version: Some(policy.schema_version),
        max_permission_mode: policy.limits.max_permission_mode,
        effective_permission_mode: None,
        allowed_providers: policy.limits.allowed_providers.clone(),
        provider_checked: None,
        provider_allowed: None,
        remote_access_allowed: Some(remote_access_allowed(Some(policy), true)),
        telemetry_allowed: Some(telemetry_allowed(Some(policy), true)),
    }
}

/// Reads up to [`MAX_POLICY_BYTES`] from `path` and validates its JSON schema fail-closed.
pub fn validate_policy_file(path: &Path) -> Result<ManagedPolicy, ManagedPolicyError> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|err| ManagedPolicyError::Unreadable(format!("{}: {err}", path.display())))?;
    if !meta.file_type().is_file() {
        return Err(ManagedPolicyError::UnsafeFileType(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let file = File::open(path)
        .map_err(|err| ManagedPolicyError::Unreadable(format!("{}: {err}", path.display())))?;
    let mut buf = Vec::new();
    file.take(MAX_POLICY_BYTES.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|err| ManagedPolicyError::Unreadable(format!("{}: {err}", path.display())))?;
    if buf.len() as u64 > MAX_POLICY_BYTES {
        return Err(ManagedPolicyError::TooLarge {
            bytes: buf.len() as u64,
            limit: MAX_POLICY_BYTES,
        });
    }
    let raw = String::from_utf8(buf)
        .map_err(|_| ManagedPolicyError::InvalidJson("policy file is not valid UTF-8".into()))?;
    parse_managed_policy_json(&raw)
}

fn format_policy_report(report: &PolicyCliReport) -> String {
    let mut lines = vec![
        format!("Policy action: {}", report.action),
        format!("Policy path: {}", report.path),
        format!(
            "Managed policy: {}",
            if report.active { "active" } else { "absent" }
        ),
    ];
    if let Some(version) = report.schema_version {
        lines.push(format!("Schema version: {version}"));
    }
    if let Some(max_mode) = report.max_permission_mode {
        lines.push(format!("Max permission mode: {max_mode:?}"));
    }
    if let Some(eff_mode) = report.effective_permission_mode {
        lines.push(format!("Effective permission mode: {eff_mode:?}"));
    }
    if let Some(ref providers) = report.allowed_providers {
        lines.push(format!("Allowed providers: {}", providers.join(", ")));
    }
    if let (Some(ref name), Some(allowed)) = (&report.provider_checked, report.provider_allowed) {
        lines.push(format!(
            "Provider '{name}': {}",
            if allowed { "allowed" } else { "denied" }
        ));
    }
    if let Some(remote) = report.remote_access_allowed {
        lines.push(format!("Remote access allowed: {remote}"));
    }
    if let Some(telemetry) = report.telemetry_allowed {
        lines.push(format!("Telemetry allowed: {telemetry}"));
    }
    lines.join("\n")
}
