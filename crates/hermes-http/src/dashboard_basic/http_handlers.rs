// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Axum HTTP handlers for dashboard basic auth login, refresh, status and logout.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use axum::extract::ConnectInfo;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{Mutex, Semaphore};

use super::{BasicAuthProvider, BasicSession, REFRESH_COOKIE, REFRESH_TTL_SECONDS, SESSION_COOKIE};
use crate::dashboard_oidc::config::oidc_public_status;
use crate::dashboard_oidc::cookies::{
    clear_cookie_with_security, cookie_value, json_response, verify_session_from_headers,
};
use crate::dashboard_oidc::LOGIN_COOKIE;
use crate::security::{client_key_from_ip, HttpSecurity};

const MAX_CONCURRENT_SCRYPT: usize = 4;
const LOGIN_FAIL_LIMIT: usize = 5;
const LOGIN_IP_FAIL_LIMIT: usize = 20;
const LOGIN_FAIL_WINDOW: Duration = Duration::from_secs(60);
const MAX_THROTTLE_KEYS: usize = 4_096;
const MAX_THROTTLE_USERNAME_CHARS: usize = 128;

static SCRYPT_GATE: Semaphore = Semaphore::const_new(MAX_CONCURRENT_SCRYPT);
static LOGIN_THROTTLE: LazyLock<Mutex<LoginFailureThrottle>> =
    LazyLock::new(|| Mutex::new(LoginFailureThrottle::default()));

#[derive(Default)]
pub(super) struct LoginFailureThrottle {
    failures: HashMap<String, Vec<Instant>>,
}

impl LoginFailureThrottle {
    fn prune_key(&mut self, key: &str, now: Instant) -> usize {
        let Some(entries) = self.failures.get_mut(key) else {
            return 0;
        };
        entries.retain(|t| now.saturating_duration_since(*t) < LOGIN_FAIL_WINDOW);
        let len = entries.len();
        if len == 0 {
            self.failures.remove(key);
        }
        len
    }

    fn prune_all_if_full(&mut self, now: Instant) {
        if self.failures.len() >= MAX_THROTTLE_KEYS {
            self.failures.retain(|_, entries| {
                entries.retain(|t| now.saturating_duration_since(*t) < LOGIN_FAIL_WINDOW);
                !entries.is_empty()
            });
        }
    }

    pub(super) fn is_blocked(&mut self, peer: &str, user_key: &str, now: Instant) -> bool {
        let user_count = self.prune_key(user_key, now);
        let ip_count = self.prune_key(peer, now);
        if user_count >= LOGIN_FAIL_LIMIT || ip_count >= LOGIN_IP_FAIL_LIMIT {
            return true;
        }
        // Fail closed when the table stays full after pruning so failures are never dropped.
        if !self.failures.contains_key(user_key) {
            self.prune_all_if_full(now);
            if self.failures.len() >= MAX_THROTTLE_KEYS {
                return true;
            }
        }
        false
    }

    pub(super) fn record_failure(&mut self, peer: &str, user_key: String, now: Instant) {
        self.prune_all_if_full(now);
        for (key, limit) in [
            (peer.to_string(), LOGIN_IP_FAIL_LIMIT),
            (user_key, LOGIN_FAIL_LIMIT),
        ] {
            if !self.failures.contains_key(&key) && self.failures.len() >= MAX_THROTTLE_KEYS {
                continue;
            }
            let entries = self.failures.entry(key).or_default();
            entries.retain(|t| now.saturating_duration_since(*t) < LOGIN_FAIL_WINDOW);
            if entries.len() < limit {
                entries.push(now);
            }
        }
    }

    /// Forget the user's failures and the attempt counted against the peer before it succeeded.
    pub(super) fn record_success(&mut self, peer: &str, user_key: &str) {
        self.failures.remove(user_key);
        if let Some(entries) = self.failures.get_mut(peer) {
            entries.pop();
        }
    }
}

fn throttle_user_key(peer: &str, username: &str) -> String {
    let normalized: String = username
        .trim()
        .chars()
        .take(MAX_THROTTLE_USERNAME_CHARS)
        .flat_map(char::to_lowercase)
        .collect();
    format!("{peer}:u:{normalized}")
}

/// Request payload for `POST /auth/password-login`.
#[derive(Deserialize)]
pub struct PasswordLoginRequest {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for PasswordLoginRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordLoginRequest")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Optional request payload for `POST /auth/refresh`.
#[derive(Default, Deserialize)]
pub struct RefreshSessionRequest {
    #[serde(default)]
    pub refresh_token: Option<String>,
}

impl fmt::Debug for RefreshSessionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefreshSessionRequest")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn format_raw_cookie(
    name: &str,
    value: &str,
    path: &str,
    max_age_seconds: i64,
    secure: bool,
) -> String {
    let secure_attr = if secure { "; Secure" } else { "" };
    format!(
        "{name}={value}; Path={path}; Max-Age={max_age_seconds}; HttpOnly; SameSite=Lax{secure_attr}"
    )
}

fn append_sensitive_cookie(response: &mut Response, cookie: &str) {
    let mut value = HeaderValue::from_str(cookie).expect("cookie header is valid ASCII");
    value.set_sensitive(true);
    response.headers_mut().append(SET_COOKIE, value);
}

fn session_login_response(provider: &BasicAuthProvider, session: &BasicSession) -> Response {
    let mut response = json_response(
        StatusCode::OK,
        json!({
            "status": "ok",
            "authenticated": true,
            "identity": {
                "sub": session.user_id,
                "name": session.display_name,
                "provider": session.provider,
                "expires_at_unix": session.expires_at,
            },
        }),
    );
    let access_cookie = format_raw_cookie(
        SESSION_COOKIE,
        &session.access_token,
        "/",
        provider.ttl_seconds(),
        provider.cookie_secure(),
    );
    let refresh_cookie = format_raw_cookie(
        REFRESH_COOKIE,
        &session.refresh_token,
        "/auth",
        REFRESH_TTL_SECONDS,
        provider.cookie_secure(),
    );
    append_sensitive_cookie(&mut response, &access_cookie);
    append_sensitive_cookie(&mut response, &refresh_cookie);
    response
}

fn basic_unconfigured_response(security: &HttpSecurity) -> Response {
    let error = security
        .dashboard_auth
        .config_error
        .clone()
        .unwrap_or_else(|| "dashboard basic auth is not configured".to_string());
    json_response(StatusCode::SERVICE_UNAVAILABLE, json!({ "error": error }))
}

/// `POST /auth/password-login`: verifies username + password and mints session cookies.
/// Note: behind a reverse proxy or without `ConnectInfo`, callers share the `"unknown"` / proxy
/// peer bucket for failure throttling.
#[tracing::instrument(skip_all)]
pub async fn password_login(
    Extension(security): Extension<Arc<HttpSecurity>>,
    connect: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(body): Json<PasswordLoginRequest>,
) -> Response {
    let peer = client_key_from_ip(connect.map(|Extension(ConnectInfo(addr))| addr.ip()));
    password_login_with_limits(&security, peer, body, &SCRYPT_GATE, &LOGIN_THROTTLE).await
}

pub(super) async fn password_login_with_limits(
    security: &HttpSecurity,
    peer: String,
    body: PasswordLoginRequest,
    gate: &'static Semaphore,
    throttle: &Mutex<LoginFailureThrottle>,
) -> Response {
    let Some(ref provider) = security.dashboard_auth.basic else {
        return basic_unconfigured_response(security);
    };
    let peer_key = format!("ip:{peer}");
    let user_key = throttle_user_key(&peer, &body.username);
    let permit = {
        let mut attempts = throttle.lock().await;
        let now = Instant::now();
        if attempts.is_blocked(&peer_key, &user_key, now) {
            return json_response(
                StatusCode::TOO_MANY_REQUESTS,
                json!({ "error": "too many failed sign-in attempts; retry shortly" }),
            );
        }
        let Ok(permit) = gate.try_acquire() else {
            return json_response(
                StatusCode::TOO_MANY_REQUESTS,
                json!({ "error": "sign-in verification busy; retry shortly" }),
            );
        };
        // Count the attempt before the check, so a client that hangs up early is still throttled.
        attempts.record_failure(&peer_key, user_key.clone(), now);
        permit
    };
    let provider_clone = Arc::clone(provider);
    let username = body.username;
    let password = body.password;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        provider_clone.complete_password_login(&username, &password)
    })
    .await
    .expect("password verification task panicked");
    match result {
        Ok(session) => {
            throttle.lock().await.record_success(&peer_key, &user_key);
            session_login_response(provider, &session)
        }
        Err(err) => json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "error": err.to_string() }),
        ),
    }
}

/// `POST /auth/refresh`: refreshes a basic-auth session from cookie or JSON body.
#[tracing::instrument(skip_all)]
pub async fn refresh_session_handler(
    Extension(security): Extension<Arc<HttpSecurity>>,
    headers: HeaderMap,
    body: Option<Json<RefreshSessionRequest>>,
) -> Response {
    let Some(ref provider) = security.dashboard_auth.basic else {
        return basic_unconfigured_response(&security);
    };
    let token = cookie_value(&headers, REFRESH_COOKIE)
        .map(ToString::to_string)
        .or_else(|| body.and_then(|Json(req)| req.refresh_token))
        .unwrap_or_default();
    match provider.refresh_session(&token) {
        Ok(session) => session_login_response(provider, &session),
        Err(err) => json_response(
            StatusCode::UNAUTHORIZED,
            json!({ "error": err.to_string() }),
        ),
    }
}

/// `GET /auth/status`: reports active OIDC or basic-auth mode and session identity.
#[tracing::instrument(skip_all)]
pub async fn router_auth_status(
    Extension(security): Extension<Arc<HttpSecurity>>,
    headers: HeaderMap,
) -> Response {
    let auth = &security.dashboard_auth;
    let mut authenticated = false;
    let mut identity = Value::Null;
    if let Some(ref oidc) = auth.oidc {
        if let Ok(session) = verify_session_from_headers(&headers, oidc) {
            authenticated = true;
            identity = json!({
                "sub": session.sub,
                "email": session.email,
                "name": session.name,
                "issuer": session.iss,
                "expires_at_unix": session.exp,
            });
        }
    } else if let Some(ref basic) = auth.basic {
        if let Ok(session) = basic.verify_session_from_headers(&headers) {
            authenticated = true;
            identity = json!({
                "sub": session.user_id,
                "name": session.display_name,
                "provider": session.provider,
                "expires_at_unix": session.expires_at,
            });
        }
    }
    json_response(
        StatusCode::OK,
        json!({
            "status": "ok",
            "mode": auth.mode.as_str(),
            "configured": auth.config_error.is_none(),
            "config_error": auth.config_error,
            "authenticated": authenticated,
            "identity": identity,
            "oidc": auth.oidc.as_ref().map(oidc_public_status),
            "basic": auth.basic.as_ref().map(|provider| provider.public_status()),
            "supports_password": auth.basic.is_some(),
        }),
    )
}

/// `GET`/`POST /auth/logout`: revokes basic-auth sessions and clears all auth cookies.
#[tracing::instrument(skip_all)]
pub async fn router_auth_logout(
    Extension(security): Extension<Arc<HttpSecurity>>,
    headers: HeaderMap,
) -> Response {
    let auth = &security.dashboard_auth;
    if let Some(ref basic) = auth.basic {
        if let Some(refresh) = cookie_value(&headers, REFRESH_COOKIE) {
            basic.revoke_session(refresh);
        }
        if let Some(access) = cookie_value(&headers, SESSION_COOKIE) {
            basic.revoke_access_session(access);
        }
    }
    let secure = auth.oidc.as_ref().is_some_and(|oidc| oidc.cookie_secure)
        || auth
            .basic
            .as_ref()
            .is_some_and(|basic| basic.cookie_secure());
    let mut response = json_response(StatusCode::OK, json!({"status": "ok", "logged_out": true}));
    clear_cookie_with_security(&mut response, SESSION_COOKIE, secure);
    clear_cookie_with_security(&mut response, LOGIN_COOKIE, secure);
    let clear_refresh = format_raw_cookie(REFRESH_COOKIE, "", "/auth", 0, secure);
    append_sensitive_cookie(&mut response, &clear_refresh);
    response
}
