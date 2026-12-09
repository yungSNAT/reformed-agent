//! Trusted terminal OSC 7501/7577 formatting, untrusted OSC stripping,
//! cron presentation/thread continuity policies and update `--force` invariants (`V1-3C`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::authority::{ExecutionAuthority, ExecutionOrigin};

#[cfg(test)]
#[path = "runtime_lifecycle_tests.rs"]
mod tests;

/// Maximum UTF-8 byte length for a trusted OSC 7501/7577 payload.
pub const MAX_OSC_PAYLOAD_BYTES: usize = 256;

const SECRET_MARKERS: [&str; 6] = ["sk-", "ghp_", "gho_", "Bearer ", "API_KEY=", "TOKEN="];

/// Closed set of runtime-originated terminal events permitted to emit OSC 7501/7577.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustedOscEvent {
    Status { label: String },
    Progress { percent: u8, label: String },
    SessionTitle { title: String },
}

/// Typed validation errors for trusted OSC emission.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OscError {
    #[error("OSC payload must not be empty")]
    EmptyPayload,
    #[error("OSC payload exceeds {MAX_OSC_PAYLOAD_BYTES} bytes ({bytes})")]
    PayloadTooLarge { bytes: usize },
    #[error("OSC payload contains forbidden control character")]
    ControlCharacter,
    #[error("OSC payload contains potential credential or secret material")]
    SecretMaterial,
    #[error("OSC payload contains local filesystem path material")]
    LocalPathMaterial,
    #[error("OSC progress percent must be 0..=100 (got {0})")]
    InvalidPercent(u8),
}

fn contains_control_char(s: &str) -> bool {
    s.chars().any(|c| {
        let code = c as u32;
        code <= 0x1F || code == 0x7F || (0x80..=0x9F).contains(&code)
    })
}

fn contains_secret_material(s: &str) -> bool {
    if SECRET_MARKERS.iter().any(|m| s.contains(m)) {
        return true;
    }
    if let Some(scheme_pos) = s.find("://") {
        let after = &s[scheme_pos + 3..];
        let host_part = after.split('/').next().unwrap_or(after);
        if host_part.contains('@') {
            return true;
        }
    }
    false
}

fn contains_local_path(s: &str) -> bool {
    s.contains("/Users/")
        || s.contains("/home/")
        || s.contains(r"C:\")
        || s.contains(r"c:\")
        || s.contains(r"\\")
}

fn validate_osc_text(text: &str) -> Result<&str, OscError> {
    if text.trim().is_empty() {
        return Err(OscError::EmptyPayload);
    }
    if text.len() > MAX_OSC_PAYLOAD_BYTES {
        return Err(OscError::PayloadTooLarge { bytes: text.len() });
    }
    if contains_control_char(text) {
        return Err(OscError::ControlCharacter);
    }
    if contains_secret_material(text) {
        return Err(OscError::SecretMaterial);
    }
    if contains_local_path(text) {
        return Err(OscError::LocalPathMaterial);
    }
    Ok(text)
}

fn encode_event_payload(event: &TrustedOscEvent) -> Result<String, OscError> {
    let payload = match event {
        TrustedOscEvent::Status { label } => {
            format!("status;{}", validate_osc_text(label)?)
        }
        TrustedOscEvent::Progress { percent, label } => {
            if *percent > 100 {
                return Err(OscError::InvalidPercent(*percent));
            }
            format!("progress;{};{}", percent, validate_osc_text(label)?)
        }
        TrustedOscEvent::SessionTitle { title } => {
            format!("title;{}", validate_osc_text(title)?)
        }
    };
    if payload.len() > MAX_OSC_PAYLOAD_BYTES {
        return Err(OscError::PayloadTooLarge {
            bytes: payload.len(),
        });
    }
    Ok(payload)
}

/// Formats a trusted runtime-only OSC 7501 sequence terminated by ST (`ESC \`).
pub fn format_trusted_osc_7501(event: &TrustedOscEvent) -> Result<String, OscError> {
    let payload = encode_event_payload(event)?;
    Ok(format!("\x1b]7501;{payload}\x1b\\"))
}

/// Formats a trusted runtime-only OSC 7577 sequence terminated by ST (`ESC \`).
pub fn format_trusted_osc_7577(event: &TrustedOscEvent) -> Result<String, OscError> {
    let payload = encode_event_payload(event)?;
    Ok(format!("\x1b]7577;{payload}\x1b\\"))
}

/// Strips any untrusted OSC 7501 or OSC 7577 control sequences (BEL or ST terminated,
/// or unterminated trailing sequences) from model output, webhook text or MCP results.
pub fn strip_untrusted_osc_sequences(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &raw[i..];
        if rest.starts_with("\x1b]7501;") || rest.starts_with("\x1b]7577;") {
            i += 7;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    i += 1;
                    break;
                }
                if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Cron presentation and session-continuity options (`--no-wrap-response`, `cron_fresh_thread_per_run`).
/// Neither flag may ever alter execution authority, profile, principal or unattended restrictions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CronRunPolicy {
    pub no_wrap_response: bool,
    pub fresh_thread_per_run: bool,
}

/// Resolved execution plan for a single cron invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronRunPlan {
    pub session_id: String,
    pub wrap_response: bool,
    pub authority: ExecutionAuthority,
}

impl CronRunPolicy {
    /// Plans a cron execution whilst preserving exact originating cron authority.
    pub fn plan_run(
        &self,
        base_session_id: &str,
        run_seq: u64,
        authority: &ExecutionAuthority,
    ) -> Result<CronRunPlan, String> {
        if base_session_id.trim().is_empty() {
            return Err("cron base_session_id must not be empty".into());
        }
        if authority.origin() != ExecutionOrigin::Cron || !authority.is_unattended() {
            return Err(
                "cron runs require ExecutionOrigin::Cron with ExecutionAttendance::Unattended"
                    .into(),
            );
        }
        let session_id = if self.fresh_thread_per_run {
            format!("{base_session_id}::run-{run_seq}")
        } else {
            base_session_id.to_owned()
        };
        Ok(CronRunPlan {
            session_id,
            wrap_response: !self.no_wrap_response,
            authority: authority.clone(),
        })
    }
}

/// Update shutdown/drain policy for `hermes update [--force]`.
/// `--force` may skip active-session draining, but NEVER bypasses integrity,
/// filesystem ownership/symlink, state-database or rollback safeguards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateDrainPolicy {
    pub force_shutdown: bool,
    pub drain_active_sessions: bool,
    pub grace_period_secs: u64,
    pub require_signature_verification: bool,
    pub require_ownership_and_symlink_guards: bool,
    pub preserve_state_database: bool,
    pub require_rollback_snapshot: bool,
}

impl UpdateDrainPolicy {
    /// Builds the canonical update policy for normal or `--force` mode.
    pub const fn from_force_flag(force: bool) -> Self {
        Self {
            force_shutdown: force,
            drain_active_sessions: !force,
            grace_period_secs: if force { 0 } else { 30 },
            require_signature_verification: true,
            require_ownership_and_symlink_guards: true,
            preserve_state_database: true,
            require_rollback_snapshot: true,
        }
    }

    /// Verifies that mandatory update safety invariants remain enabled.
    pub const fn verify_invariants(&self) -> Result<(), &'static str> {
        if !self.require_signature_verification {
            return Err("update --force cannot bypass signature verification");
        }
        if !self.require_ownership_and_symlink_guards {
            return Err("update --force cannot bypass ownership and symlink guards");
        }
        if !self.preserve_state_database {
            return Err("update --force cannot discard the state database");
        }
        if !self.require_rollback_snapshot {
            return Err("update --force cannot bypass rollback snapshot creation");
        }
        Ok(())
    }
}
