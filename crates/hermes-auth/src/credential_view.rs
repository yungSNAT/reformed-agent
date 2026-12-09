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

    /// Returns a domain-separated, caller-keyed 8-hex-character SHA-256 prefix
    /// for correlation within a single key domain without unkeyed offline
    /// candidate verification.
    #[must_use]
    pub fn keyed_fingerprint_prefix(&self, key: &[u8]) -> String {
        keyed_fingerprint_prefix(key, &self.0)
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

fn keyed_fingerprint_prefix(key: &[u8], secret: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"hermes-auth:secret-fp:v1\0");
    hasher.update((key.len() as u64).to_be_bytes());
    hasher.update(key);
    hasher.update(b"\0");
    hasher.update(secret.as_bytes());
    let digest = hasher.finalize();
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

const REDACTED_META: &str = "[REDACTED_METADATA]";
const MAX_LABEL_LEN: usize = 64;
const MAX_SCOPE_LEN: usize = 256;

fn looks_like_secret_token(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let prefixes = [
        "bearer ", "sk-", "ghp_", "gho_", "ghu_", "ghs_", "eyj", "xox", "akia",
    ];
    if prefixes.iter().any(|p| lower.contains(p)) {
        return true;
    }
    value.split_whitespace().any(|tok| {
        tok.len() >= 32
            && tok.bytes().any(|b| b.is_ascii_digit())
            && tok.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

fn sanitize_metadata(raw: &str, max_len: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > max_len
        || trimmed.chars().any(char::is_control)
        || looks_like_secret_token(trimmed)
    {
        return REDACTED_META.to_owned();
    }
    trimmed.to_owned()
}

/// Serializable, secret-free read model of a stored credential.
///
/// Fields are private and sanitized on construction so raw tokens or secret-like
/// metadata cannot be leaked through `Debug` or `Serialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CredentialView {
    provider: String,
    token_type: String,
    scope: Option<String>,
    has_access_token: bool,
    has_refresh_token: bool,
    #[serde(default, with = "hermes_core::time::serde_utc::option")]
    expires_at: Option<Timestamp>,
}

impl CredentialView {
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.provider
    }

    #[must_use]
    pub fn token_type(&self) -> &str {
        &self.token_type
    }

    #[must_use]
    pub fn scope(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    #[must_use]
    pub fn has_access_token(&self) -> bool {
        self.has_access_token
    }

    #[must_use]
    pub fn has_refresh_token(&self) -> bool {
        self.has_refresh_token
    }

    #[must_use]
    pub fn expires_at(&self) -> Option<Timestamp> {
        self.expires_at
    }
}

impl From<&OAuthCredential> for CredentialView {
    fn from(cred: &OAuthCredential) -> Self {
        Self {
            provider: sanitize_metadata(&cred.provider, MAX_LABEL_LEN),
            token_type: sanitize_metadata(&cred.token_type, MAX_LABEL_LEN),
            scope: cred
                .scope
                .as_deref()
                .map(|s| sanitize_metadata(s, MAX_SCOPE_LEN)),
            has_access_token: !cred.access_token.is_empty(),
            has_refresh_token: cred.refresh_token.as_deref().is_some_and(|t| !t.is_empty()),
            expires_at: cred.expires_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacted_secret_never_leaks_and_uses_keyed_fingerprint() {
        let canary = "sk-live-CANARY-SECRET-998877";
        let secret = RedactedSecret::new(canary);
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(secret.expose_secret(), canary);
        let fp_a = secret.keyed_fingerprint_prefix(b"key-a");
        let fp_b = secret.keyed_fingerprint_prefix(b"key-b");
        assert_eq!(fp_a.len(), 8);
        assert_ne!(fp_a, fp_b);
        assert!(!fp_a.contains("CANARY"));
    }

    #[test]
    fn credential_view_serializes_sanitized_metadata_without_leaking_tokens() {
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
        assert_eq!(view.provider(), "anthropic");
        assert_eq!(view.token_type(), "Bearer");
        assert_eq!(view.scope(), Some("openid"));
        assert!(view.has_access_token());
        assert!(view.has_refresh_token());
        assert_eq!(view.expires_at(), None);
    }

    #[test]
    fn credential_view_redacts_adversarial_metadata_in_debug_and_serialize() {
        let secret_meta = "sk-secret-CANARY-0001";
        let jwt_meta = "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig";
        let high_entropy = "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6";
        let cred = OAuthCredential {
            provider: secret_meta.to_owned(),
            access_token: "tok".to_owned(),
            refresh_token: None,
            token_type: jwt_meta.to_owned(),
            scope: Some(format!("read {high_entropy}")),
            expires_at: None,
        };
        let view = CredentialView::from(&cred);
        let json = serde_json::to_string(&view).expect("serialize");
        let debug = format!("{view:?}");
        for forbidden in [secret_meta, jwt_meta, high_entropy] {
            assert!(!json.contains(forbidden));
            assert!(!debug.contains(forbidden));
        }
        assert_eq!(view.provider(), REDACTED_META);
        assert_eq!(view.token_type(), REDACTED_META);
        assert_eq!(view.scope(), Some(REDACTED_META));
        assert_eq!(sanitize_metadata("ok\nbad", MAX_LABEL_LEN), REDACTED_META);
    }
}
