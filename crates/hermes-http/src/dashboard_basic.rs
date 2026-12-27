// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Rust-native username/password dashboard authentication provider.
//!
//! Ports upstream `plugins/dashboard_auth/basic/__init__.py` with RFC 7914 scrypt
//! password verification, credential-bound HMAC-SHA256 stateless session tokens,
//! per-login `sid` revocation persisted atomically under `<hermes_home>`, and
//! constant-time unknown-username handling.

mod config;
mod http_handlers;
mod revocation;
mod scrypt;
mod tokens;

use std::fmt;
use std::path::{Path, PathBuf};

use axum::http::{HeaderMap, StatusCode};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::dashboard_oidc::DashboardAuthConfig;

use self::revocation::RevocationStore;
use self::scrypt::{dummy_hash, validate_password_hash, verify_password};
use self::tokens::{
    derive_session_key, generate_token_id, sign_token, unsign_token, TokenPayload,
    TOKEN_KIND_ACCESS, TOKEN_KIND_REFRESH,
};
use crate::dashboard_oidc::cookies::cookie_value;

pub use self::config::{
    resolve_secret_bytes, resolve_settings, resolve_settings_from_env_in, BasicAuthEnvOverrides,
    BasicAuthYamlSection, ResolvedBasicAuthSettings, DEFAULT_TTL_SECONDS, MIN_SECRET_BYTES,
    MIN_TTL_SECONDS, REFRESH_TTL_SECONDS,
};
pub use self::http_handlers::{
    password_login, refresh_session_handler, router_auth_logout, router_auth_status,
    PasswordLoginRequest, RefreshSessionRequest,
};
pub use self::scrypt::{
    hash_password, hash_password_with_params, parse_password_hash, scrypt_kdf,
    validate_password_hash as is_valid_password_hash, verify_password as verify_scrypt_password,
    ParsedScryptHash, ScryptParams, DEFAULT_MAXMEM_BYTES, DEFAULT_SCRYPT_DKLEN, DEFAULT_SCRYPT_N,
    DEFAULT_SCRYPT_P, DEFAULT_SCRYPT_R, SCRYPT_SALT_BYTES,
};

pub(crate) use self::config::basic_username_configured;

/// Session cookie carrying the short-lived basic-auth access token.
pub const SESSION_COOKIE: &str = "hermes_dashboard_session";
/// Refresh cookie carrying the 30-day basic-auth refresh token.
pub const REFRESH_COOKIE: &str = "hermes_dashboard_refresh";

/// Paths exempt from the dashboard basic-auth session guard.
pub fn basic_exempt_path(path: &str) -> bool {
    path == "/auth/status"
        || path == "/auth/logout"
        || path == "/auth/password-login"
        || path == "/auth/refresh"
}

/// Evaluates basic-auth session protection for a non-bearer request.
pub(crate) fn guard_rejection(
    auth: &DashboardAuthConfig,
    path: &str,
    headers: &HeaderMap,
) -> Option<(StatusCode, String)> {
    if basic_exempt_path(path) {
        return None;
    }
    let Some(ref basic) = auth.basic else {
        let reason = auth
            .config_error
            .clone()
            .unwrap_or_else(|| "dashboard basic auth is not configured".to_string());
        return Some((StatusCode::SERVICE_UNAVAILABLE, reason));
    };
    basic.verify_session_from_headers(headers).err().map(|err| {
        (
            StatusCode::UNAUTHORIZED,
            format!("dashboard basic auth session required: {err}"),
        )
    })
}

/// Errors returned by `BasicAuthProvider` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicAuthError {
    InvalidCredentials(String),
    RefreshExpired(String),
    NonInteractive(String),
}

impl fmt::Display for BasicAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCredentials(msg)
            | Self::RefreshExpired(msg)
            | Self::NonInteractive(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for BasicAuthError {}

/// Authenticated dashboard basic-auth session.
#[derive(Clone, PartialEq, Eq)]
pub struct BasicSession {
    pub user_id: String,
    pub email: String,
    pub display_name: String,
    pub org_id: String,
    pub provider: &'static str,
    pub expires_at: i64,
    pub access_token: String,
    pub refresh_token: String,
}

impl fmt::Debug for BasicSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BasicSession")
            .field("user_id", &self.user_id)
            .field("display_name", &self.display_name)
            .field("provider", &self.provider)
            .field("expires_at", &self.expires_at)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .finish()
    }
}

/// Username/password dashboard auth provider with credential-bound HMAC tokens
/// and persistent per-login session revocation.
pub struct BasicAuthProvider {
    username: String,
    password_hash: String,
    session_key: Zeroizing<[u8; 32]>,
    ttl_seconds: i64,
    cookie_secure: bool,
    revocations: RevocationStore,
}

impl fmt::Debug for BasicAuthProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BasicAuthProvider")
            .field("username", &self.username)
            .field("password_hash", &"<redacted>")
            .field("session_key", &"<redacted>")
            .field("ttl_seconds", &self.ttl_seconds)
            .field("cookie_secure", &self.cookie_secure)
            .finish()
    }
}

impl BasicAuthProvider {
    /// Constructs a validated `BasicAuthProvider` storing revocations at `revoked_path`.
    pub fn new(settings: ResolvedBasicAuthSettings, revoked_path: PathBuf) -> Result<Self, String> {
        if settings.username.is_empty() {
            return Err("username must be non-empty".to_string());
        }
        if settings.password_hash.is_empty() {
            return Err("password_hash must be non-empty".to_string());
        }
        if !validate_password_hash(&settings.password_hash) {
            return Err(
                "password_hash is malformed; expected scrypt$n$r$p$<salt_b64>$<dk_b64>".to_string(),
            );
        }
        if settings.secret.len() < MIN_SECRET_BYTES {
            return Err(format!("secret must be at least {MIN_SECRET_BYTES} bytes"));
        }
        let credential_binding = if settings.credential_id.is_empty() {
            settings.password_hash.as_str()
        } else {
            settings.credential_id.as_str()
        };
        let session_key =
            derive_session_key(&settings.secret, &settings.username, credential_binding);
        Ok(Self {
            username: settings.username,
            password_hash: settings.password_hash,
            session_key,
            ttl_seconds: settings.ttl_seconds.max(MIN_TTL_SECONDS),
            cookie_secure: settings.cookie_secure,
            revocations: RevocationStore::new(revoked_path),
        })
    }

    /// Loads configuration from process env and `<hermes_home>/config.yaml`.
    pub fn from_env() -> Result<Self, String> {
        Self::from_env_in(&hermes_config::paths::hermes_home())
    }

    /// Loads configuration from process env and `<hermes_home>/config.yaml` with an explicit home.
    pub fn from_env_in(hermes_home: &Path) -> Result<Self, String> {
        let settings = resolve_settings_from_env_in(hermes_home)?;
        let revoked_path = hermes_home.join(revocation::REVOKED_RELATIVE_PATH);
        Self::new(settings, revoked_path)
    }

    /// Returns the configured provider identifier (`"basic"`).
    pub fn provider_name(&self) -> &'static str {
        "basic"
    }

    /// Returns whether session cookies must carry the `Secure` attribute.
    pub fn cookie_secure(&self) -> bool {
        self.cookie_secure
    }

    /// Returns the configured access-token TTL in seconds.
    pub fn ttl_seconds(&self) -> i64 {
        self.ttl_seconds
    }

    /// Non-interactive OAuth redirect login is unsupported for password auth.
    pub fn start_login(&self) -> Result<(), BasicAuthError> {
        Err(BasicAuthError::NonInteractive(
            "BasicAuthProvider is password-only; POST credentials to /auth/password-login"
                .to_string(),
        ))
    }

    /// Non-interactive OAuth callback completion is unsupported for password auth.
    pub fn complete_login(&self) -> Result<BasicSession, BasicAuthError> {
        Err(BasicAuthError::NonInteractive(
            "BasicAuthProvider is password-only; use complete_password_login".to_string(),
        ))
    }

    /// Authenticates `username` and `password` in constant time without username enumeration.
    pub fn complete_password_login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<BasicSession, BasicAuthError> {
        self.complete_password_login_at(username, password, now_unix())
    }

    pub(crate) fn complete_password_login_at(
        &self,
        username: &str,
        password: &str,
        now: i64,
    ) -> Result<BasicSession, BasicAuthError> {
        let username_ok = bool::from(username.as_bytes().ct_eq(self.username.as_bytes()));
        let target_hash = if username_ok {
            self.password_hash.as_str()
        } else {
            dummy_hash()
        };
        let password_ok = verify_password(password, target_hash);
        if !(username_ok && password_ok) {
            return Err(BasicAuthError::InvalidCredentials(
                "invalid username or password".to_string(),
            ));
        }
        Ok(self.mint_session(&self.username, None, now))
    }

    /// Verifies an access token's HMAC signature, kind, expiry and revocation state.
    pub fn verify_session(&self, access_token: &str) -> Option<BasicSession> {
        self.verify_session_at(access_token, now_unix())
    }

    pub(crate) fn verify_session_at(&self, access_token: &str, now: i64) -> Option<BasicSession> {
        let payload = unsign_token(access_token, &self.session_key, TOKEN_KIND_ACCESS, now)?;
        if self.revocations.is_revoked(&payload.sid, now) {
            return None;
        }
        Some(build_session(
            payload.sub,
            payload.exp,
            access_token.to_string(),
            String::new(),
        ))
    }

    /// Verifies the dashboard session cookie present in `headers`.
    pub fn verify_session_from_headers(&self, headers: &HeaderMap) -> Result<BasicSession, String> {
        let raw = cookie_value(headers, SESSION_COOKIE)
            .ok_or_else(|| "session cookie missing".to_string())?;
        self.verify_session(raw)
            .ok_or_else(|| "session token invalid, expired or revoked".to_string())
    }

    /// Rotates a refresh token into a fresh access/refresh pair sharing the same `sid`.
    pub fn refresh_session(&self, refresh_token: &str) -> Result<BasicSession, BasicAuthError> {
        self.refresh_session_at(refresh_token, now_unix())
    }

    pub(crate) fn refresh_session_at(
        &self,
        refresh_token: &str,
        now: i64,
    ) -> Result<BasicSession, BasicAuthError> {
        if refresh_token.is_empty() {
            return Err(BasicAuthError::RefreshExpired(
                "no refresh token present in session".to_string(),
            ));
        }
        let Some(payload) = unsign_token(refresh_token, &self.session_key, TOKEN_KIND_REFRESH, now)
        else {
            return Err(BasicAuthError::RefreshExpired(
                "refresh token expired or invalid".to_string(),
            ));
        };
        if self.revocations.is_revoked(&payload.sid, now) {
            return Err(BasicAuthError::RefreshExpired(
                "refresh token expired or invalid".to_string(),
            ));
        }
        let subject = if payload.sub.is_empty() {
            self.username.as_str()
        } else {
            payload.sub.as_str()
        };
        Ok(self.mint_session(subject, Some(payload.sid), now))
    }

    /// Revokes the login chain associated with `refresh_token`.
    pub fn revoke_session(&self, refresh_token: &str) {
        self.revoke_session_at(refresh_token, now_unix());
    }

    pub(crate) fn revoke_session_at(&self, refresh_token: &str, now: i64) {
        if let Some(payload) =
            unsign_token(refresh_token, &self.session_key, TOKEN_KIND_REFRESH, now)
        {
            self.revoke_sid(&payload.sid, payload.exp, now);
        }
    }

    /// Revokes the login chain associated with `access_token`.
    pub fn revoke_access_session(&self, access_token: &str) {
        self.revoke_access_session_at(access_token, now_unix());
    }

    pub(crate) fn revoke_access_session_at(&self, access_token: &str, now: i64) {
        if let Some(payload) = unsign_token(access_token, &self.session_key, TOKEN_KIND_ACCESS, now)
        {
            self.revoke_sid(&payload.sid, payload.exp, now);
        }
    }

    /// Safe public status view containing no credentials or signing material.
    pub fn public_status(&self) -> Value {
        json!({
            "provider": self.provider_name(),
            "display_name": "Username & Password",
            "supports_password": true,
            "username_configured": !self.username.is_empty(),
            "cookie_secure": self.cookie_secure,
            "session_ttl_seconds": self.ttl_seconds,
        })
    }

    fn revoke_sid(&self, sid: &str, token_exp: i64, now: i64) {
        let horizon = now.saturating_add(self.ttl_seconds.max(REFRESH_TTL_SECONDS));
        let expires_at = horizon.max(token_exp);
        self.revocations.revoke(sid, expires_at, now);
    }

    fn mint_session(&self, user_id: &str, existing_sid: Option<String>, now: i64) -> BasicSession {
        let jti = generate_token_id();
        let sid = existing_sid.unwrap_or_else(generate_token_id);
        let access_exp = now.saturating_add(self.ttl_seconds);
        let refresh_exp = now.saturating_add(REFRESH_TTL_SECONDS);
        let access_token = sign_token(
            &TokenPayload {
                sub: user_id.to_string(),
                jti: jti.clone(),
                sid: sid.clone(),
                kind: TOKEN_KIND_ACCESS.to_string(),
                exp: access_exp,
            },
            &self.session_key,
        );
        let refresh_token = sign_token(
            &TokenPayload {
                sub: user_id.to_string(),
                jti,
                sid,
                kind: TOKEN_KIND_REFRESH.to_string(),
                exp: refresh_exp,
            },
            &self.session_key,
        );
        build_session(user_id.to_string(), access_exp, access_token, refresh_token)
    }
}

fn build_session(
    user_id: String,
    expires_at: i64,
    access_token: String,
    refresh_token: String,
) -> BasicSession {
    BasicSession {
        display_name: user_id.clone(),
        user_id,
        email: String::new(),
        org_id: String::new(),
        provider: "basic",
        expires_at,
        access_token,
        refresh_token,
    }
}

fn now_unix() -> i64 {
    jiff::Timestamp::now().as_second()
}

#[cfg(test)]
#[path = "dashboard_basic/scrypt_tests.rs"]
mod scrypt_tests;

#[cfg(test)]
#[path = "dashboard_basic/provider_tests.rs"]
mod provider_tests;

#[cfg(test)]
#[path = "dashboard_basic/config_tests.rs"]
mod config_tests;

#[cfg(test)]
#[path = "dashboard_basic/http_tests.rs"]
mod http_tests;

#[cfg(test)]
#[path = "dashboard_basic/login_throttle_tests.rs"]
mod login_throttle_tests;
