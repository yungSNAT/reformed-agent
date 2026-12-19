//! OAuth 2.1 PKCE (`S256`) verifier, challenge, and CSRF state primitives (RFC 7636).

use std::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use hermes_core::audit_ledger::sha256_hex;
use hermes_core::authority::RequestId;
use hermes_core::authority::RequestScope;

use crate::McpError;

/// PKCE code challenge method required by OAuth 2.1.
pub const PKCE_CHALLENGE_METHOD: &str = "S256";
/// Minimum RFC 7636 PKCE verifier length in ASCII characters.
pub const PKCE_VERIFIER_MIN_LEN: usize = 43;
/// Maximum RFC 7636 PKCE verifier length in ASCII characters.
pub const PKCE_VERIFIER_MAX_LEN: usize = 128;

const REDACTED_VERIFIER: &str = "[REDACTED]";

/// An OAuth 2.1 PKCE verifier and its corresponding `S256` code challenge.
#[derive(Clone, PartialEq, Eq)]
pub struct PkcePair {
    verifier: String,
    challenge: String,
}

impl PkcePair {
    /// Generates a fresh 256-bit cryptographically random PKCE verifier and `S256` challenge.
    #[must_use]
    pub fn generate() -> Self {
        let verifier = random_base64url_256bit("pkce-verifier");
        let challenge = sha256_base64url(verifier.as_bytes());
        Self {
            verifier,
            challenge,
        }
    }

    /// Builds a validated `S256` [`PkcePair`] from an explicit RFC 7636 code verifier.
    pub fn from_verifier(verifier: &str) -> Result<Self, McpError> {
        let challenge = compute_s256_challenge(verifier)?;
        Ok(Self {
            verifier: verifier.to_string(),
            challenge,
        })
    }

    /// Returns the secret PKCE `code_verifier`.
    #[must_use]
    pub fn verifier(&self) -> &str {
        &self.verifier
    }

    /// Returns the public `S256` `code_challenge`.
    #[must_use]
    pub fn challenge(&self) -> &str {
        &self.challenge
    }

    /// Returns the OAuth 2.1 challenge method (`"S256"`).
    #[must_use]
    pub const fn challenge_method(&self) -> &'static str {
        PKCE_CHALLENGE_METHOD
    }
}

impl fmt::Debug for PkcePair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkcePair")
            .field("verifier", &REDACTED_VERIFIER)
            .field("challenge", &self.challenge)
            .field("method", &PKCE_CHALLENGE_METHOD)
            .finish()
    }
}

/// Validates an RFC 7636 PKCE verifier (`43..=128` unreserved ASCII characters `[A-Za-z0-9\-._~]`).
pub fn validate_pkce_verifier(verifier: &str) -> Result<(), McpError> {
    let len = verifier.len();
    if !(PKCE_VERIFIER_MIN_LEN..=PKCE_VERIFIER_MAX_LEN).contains(&len) {
        return Err(McpError::Auth(format!(
            "PKCE code_verifier length must be {PKCE_VERIFIER_MIN_LEN}..={PKCE_VERIFIER_MAX_LEN} bytes"
        )));
    }
    let valid_chars = verifier
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'));
    if !valid_chars {
        return Err(McpError::Auth(
            "PKCE code_verifier contains disallowed characters".to_string(),
        ));
    }
    Ok(())
}

/// Validates `verifier` and computes its RFC 7636 `S256` code challenge.
pub fn compute_s256_challenge(verifier: &str) -> Result<String, McpError> {
    validate_pkce_verifier(verifier)?;
    Ok(sha256_base64url(verifier.as_bytes()))
}

/// Generates a cryptographically random 256-bit base64url OAuth `state` parameter.
#[must_use]
pub fn generate_oauth_state() -> String {
    random_base64url_256bit("oauth-state")
}

fn random_base64url_256bit(domain: &str) -> String {
    // Three OS-CSPRNG v4 UUIDs supply 366 bits of min-entropy before domain-separated SHA-256.
    let a = RequestId::generate(RequestScope::Req);
    let b = RequestId::generate(RequestScope::Req);
    let c = RequestId::generate(RequestScope::Req);
    let seed = format!("{domain}:{}:{}:{}", a.as_str(), b.as_str(), c.as_str());
    sha256_base64url(seed.as_bytes())
}

fn sha256_base64url(bytes: &[u8]) -> String {
    let hex = sha256_hex(bytes);
    let digest = decode_sha256_hex(&hex).unwrap_or([0u8; 32]);
    URL_SAFE_NO_PAD.encode(digest)
}

/// Decodes a 64-character hexadecimal SHA-256 string into raw 32-byte digest form.
pub(crate) fn decode_sha256_hex(hex: &str) -> Result<[u8; 32], McpError> {
    let raw = hex.as_bytes();
    if raw.len() != 64 {
        return Err(McpError::Auth(
            "Invalid SHA-256 digest hex length".to_string(),
        ));
    }
    let mut out = [0u8; 32];
    for (idx, pair) in raw.as_chunks::<2>().0.iter().enumerate() {
        let hi = decode_hex_nibble(pair[0])?;
        let lo = decode_hex_nibble(pair[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Ok(out)
}

fn decode_hex_nibble(byte: u8) -> Result<u8, McpError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(McpError::Auth(
            "Invalid hexadecimal character in SHA-256 digest".to_string(),
        )),
    }
}
