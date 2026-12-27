// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Axum HTTP handlers for dashboard basic auth login, refresh, status and logout.

use std::collections::HashMap;
use std::fmt;
use std::hash::{DefaultHasher, Hash, Hasher};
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
const MAX_THROTTLE_PEERS: usize = 4_096;

static SCRYPT_GATE: Semaphore = Semaphore::const_new(MAX_CONCURRENT_SCRYPT);
static LOGIN_THROTTLE: LazyLock<Mutex<LoginFailureThrottle>> =
    LazyLock::new(|| Mutex::new(LoginFailureThrottle::default()));

/// One sign-in attempt, counted as failed unless its password check succeeds.
struct Attempt {
    id: u64,
    user_key: u64,
    at: Instant,
}

impl Attempt {
    fn is_live(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < LOGIN_FAIL_WINDOW
    }
}

#[derive(Default)]
pub(super) struct LoginFailureThrottle {
    /// Attempts of each peer, oldest first. `is_blocked` keeps a list within `LOGIN_IP_FAIL_LIMIT`.
    peers: HashMap<String, Vec<Attempt>>,
    next_id: u64,
}

impl LoginFailureThrottle {
    pub(super) fn is_blocked(&mut self, peer: &str, user_key: u64, now: Instant) -> bool {
        let Some(attempts) = self.peers.get_mut(peer) else {
            return false;
        };
        attempts.retain(|attempt| attempt.is_live(now));
        let for_user = attempts.iter().filter(|a| a.user_key == user_key).count();
        for_user >= LOGIN_FAIL_LIMIT || attempts.len() >= LOGIN_IP_FAIL_LIMIT
    }

    /// Count an attempt that `is_blocked` let through and return its id for `record_success`.
    ///
    /// A new peer always gets a place, so a full table locks nobody out. It replaces the peer with
    /// the fewest live attempts, and of those the one idle longest. A peer near its limit is
    /// therefore the last to be forgotten.
    pub(super) fn record_attempt(&mut self, peer: &str, user_key: u64, now: Instant) -> u64 {
        if !self.peers.contains_key(peer) && self.peers.len() >= MAX_THROTTLE_PEERS {
            let least_used = self.peers.iter().min_by_key(|(_, attempts)| {
                let live = attempts.iter().filter(|a| a.is_live(now)).count();
                (live, attempts.last().map(|a| a.at))
            });
            if let Some(evicted) = least_used.map(|(peer, _)| peer.clone()) {
                self.peers.remove(&evicted);
            }
        }
        self.next_id += 1;
        let id = self.next_id;
        let attempts = self.peers.entry(peer.to_string()).or_default();
        attempts.push(Attempt {
            id,
            user_key,
            at: now,
        });
        id
    }

    /// Take back the attempt that succeeded. Other checks may still be running or have failed since,
    /// so every other attempt stays counted.
    pub(super) fn record_success(&mut self, peer: &str, id: u64) {
        if let Some(attempts) = self.peers.get_mut(peer) {
            attempts.retain(|attempt| attempt.id != id);
        }
    }
}

/// A fixed-size stand-in for the user name, so long names cannot fill the table's memory.
pub(super) fn throttle_user_key(username: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    username.trim().to_lowercase().hash(&mut hasher);
    hasher.finish()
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
    let user_key = throttle_user_key(&body.username);
    let (permit, attempt) = {
        let mut attempts = throttle.lock().await;
        let now = Instant::now();
        if attempts.is_blocked(&peer, user_key, now) {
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
        (permit, attempts.record_attempt(&peer, user_key, now))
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
            throttle.lock().await.record_success(&peer, attempt);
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
