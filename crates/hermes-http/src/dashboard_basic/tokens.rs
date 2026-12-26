// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Stateless HMAC-SHA256 session tokens for dashboard basic authentication.
//!
//! Wire format matches upstream `plugins/dashboard_auth/basic/__init__.py`:
//! `urlsafe_b64encode(compact_json_bytes || hmac_sha256_digest)`.

use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

type HmacSha256 = Hmac<Sha256>;

const SIG_LEN: usize = 32;
const KEY_DOMAIN_PREFIX: &[u8] = b"hermes-dashboard-basic-session";

pub(super) const TOKEN_KIND_ACCESS: &str = "access";
pub(super) const TOKEN_KIND_REFRESH: &str = "refresh";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct TokenPayload {
    pub sub: String,
    pub jti: String,
    pub sid: String,
    pub kind: String,
    pub exp: i64,
}

/// Derives a 32-byte signing key bound to both `secret` and the configured credential.
///
/// Changing either username or credential immediately invalidates all prior tokens
/// even when the outer signing secret remains unchanged.
pub(super) fn derive_session_key(
    secret: &[u8],
    username: &str,
    credential_id: &str,
) -> Zeroizing<[u8; 32]> {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC-SHA256 accepts any key length");
    mac.update(KEY_DOMAIN_PREFIX);
    mac.update(&[0u8]);
    mac.update(username.as_bytes());
    mac.update(&[0u8]);
    mac.update(credential_id.as_bytes());
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

/// Generates a 16-byte URL-safe random token identifier (`jti` or `sid`).
pub(super) fn generate_token_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS CSPRNG available for token id");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Signs `payload` with `key` and encodes `raw_json || hmac_sha256` in URL-safe base64.
pub(super) fn sign_token(payload: &TokenPayload, key: &[u8; 32]) -> String {
    let raw = serde_json::to_vec(payload).expect("TokenPayload is serializable");
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts 32-byte key");
    mac.update(&raw);
    let sig = mac.finalize().into_bytes();
    let mut blob = Vec::with_capacity(raw.len() + SIG_LEN);
    blob.extend_from_slice(&raw);
    blob.extend_from_slice(&sig);
    URL_SAFE.encode(blob)
}

/// Verifies a signed token's MAC, `kind`, non-empty `sid` and strict expiry (`exp > now`).
pub(super) fn unsign_token(
    token: &str,
    key: &[u8; 32],
    expected_kind: &str,
    now_unix: i64,
) -> Option<TokenPayload> {
    let blob = URL_SAFE.decode(token.as_bytes()).ok()?;
    if blob.len() <= SIG_LEN {
        return None;
    }
    let split = blob.len() - SIG_LEN;
    let (raw, sig) = blob.split_at(split);
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts 32-byte key");
    mac.update(raw);
    mac.verify_slice(sig).ok()?;
    let payload: TokenPayload = serde_json::from_slice(raw).ok()?;
    if payload.kind != expected_kind || payload.exp <= now_unix || payload.sid.is_empty() {
        return None;
    }
    Some(payload)
}
