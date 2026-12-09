//! Secret-safe credential read models and redacted secret wrappers (`T3C-5`).
//!
//! Ensures credentials passed to status endpoints, diagnostics, logs or UI
//! read models can never accidentally serialize raw access tokens, refresh
//! tokens, or shared secrets.

use std::fmt;

use jiff::Timestamp;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::OAuthCredential;

/// Wrapper for an in-memory secret string that never implements `Serialize` and
/// always renders as `[REDACTED]` in `Debug` and `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    /// Wraps a raw secret string.
    #[must_use]
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Explicitly exposes the underlying secret at an authorized trust boundary.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// Returns a non-reversible 8-hex-character SHA-256 fingerprint prefix.
    #[must_use]
    pub fn fingerprint_prefix(&self) -> String {
        fingerprint_prefix(&self.0)
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

fn fingerprint_prefix(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

/// Serializable, secret-free read model of a stored credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialView {
    pub provider: String,
    pub token_type: String,
    pub scope: Option<String>,
    pub has_access_token: bool,
    pub has_refresh_token: bool,
    #[serde(default, with = "hermes_core::time::serde_utc::option")]
    pub expires_at: Option<Timestamp>,
    /// Irreversible 8-hex-char SHA-256 prefix for correlation without secret disclosure.
    pub token_fingerprint_prefix: String,
}

impl From<&OAuthCredential> for CredentialView {
    fn from(cred: &OAuthCredential) -> Self {
        Self {
            provider: cred.provider.clone(),
            token_type: cred.token_type.clone(),
            scope: cred.scope.clone(),
            has_access_token: !cred.access_token.is_empty(),
            has_refresh_token: cred.refresh_token.as_deref().is_some_and(|t| !t.is_empty()),
            expires_at: cred.expires_at,
            token_fingerprint_prefix: fingerprint_prefix(&cred.access_token),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_secret_never_leaks_via_debug_or_display() {
        let canary = "sk-live-CANARY-SECRET-998877";
        let secret = RedactedSecret::new(canary);
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(secret.expose_secret(), canary);
        assert_eq!(secret.fingerprint_prefix().len(), 8);
        assert!(!secret.fingerprint_prefix().contains("CANARY"));
    }

    #[test]
    fn credential_view_serializes_metadata_without_leaking_tokens() {
        let access_canary = "access-CANARY-112233";
        let refresh_canary = "refresh-CANARY-445566";
        let cred = OAuthCredential {
            provider: "anthropic".to_owned(),
            access_token: access_canary.to_owned(),
            refresh_token: Some(refresh_canary.to_owned()),
            token_type: "Bearer".to_owned(),
            scope: Some("openid".to_owned()),
            expires_at: None,
        };
        let view = CredentialView::from(&cred);
        let json = serde_json::to_string(&view).expect("serialize");
        let debug = format!("{view:?}");
        assert!(!json.contains(access_canary));
        assert!(!json.contains(refresh_canary));
        assert!(!debug.contains(access_canary));
        assert!(!debug.contains(refresh_canary));
        assert_eq!(view.provider, "anthropic");
        assert!(view.has_access_token);
        assert!(view.has_refresh_token);
        assert_eq!(view.token_fingerprint_prefix.len(), 8);
    }
}
