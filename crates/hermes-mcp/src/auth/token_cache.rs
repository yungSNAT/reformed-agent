//! Single-flight in-memory OAuth2 token cache and bounded token-exchange helpers.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::auth::origin::validate_oauth_token_value;
use crate::http_security::read_bounded_body;
use crate::http_security::remaining_timeout;
use crate::http_security::BodyReadError;
use crate::http_security::ERROR_BODY_MAX_BYTES;
use crate::McpError;

/// Proactive refresh skew applied before a cached OAuth access token expires.
pub const DEFAULT_TOKEN_EXPIRY_SKEW: Duration = Duration::from_secs(60);
/// Default cache lifetime (in seconds) when a token endpoint omits `expires_in`.
pub const DEFAULT_OAUTH_TOKEN_TTL_SECS: u64 = 300;
/// Upper bound (in seconds) applied to server-reported `expires_in` values.
pub const MAX_OAUTH_TOKEN_TTL_SECS: u64 = 30 * 86_400;

/// Response from an OAuth2 token endpoint.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct OAuthTokenResponse {
    pub(crate) access_token: String,
    #[serde(default = "default_token_type")]
    pub(crate) token_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) expires_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<String>,
}

pub(crate) fn default_token_type() -> String {
    "Bearer".to_string()
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TokenCacheKey {
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
    pub(crate) token_url: String,
    pub(crate) scopes: Vec<String>,
    pub(crate) audience: Option<String>,
}

#[derive(Clone)]
pub(crate) struct CachedToken {
    key: TokenCacheKey,
    access_token: String,
    expires_at: Instant,
}

impl CachedToken {
    pub(super) fn matches(&self, key: &TokenCacheKey, token: &str) -> bool {
        self.key == *key && self.access_token == token
    }

    fn is_usable(&self, expected_key: &TokenCacheKey, now: Instant, skew: Duration) -> bool {
        self.key == *expected_key
            && now
                .checked_add(skew)
                .is_some_and(|cutoff| cutoff < self.expires_at)
    }
}

pub(crate) type SharedTokenCache = Arc<Mutex<Option<CachedToken>>>;

pub(crate) async fn get_or_refresh_token<C, F, Fut>(
    cache_lock: &SharedTokenCache,
    key: TokenCacheKey,
    now: C,
    skew: Duration,
    fetcher: F,
) -> Result<String, McpError>
where
    C: Fn() -> Instant,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<OAuthTokenResponse, McpError>>,
{
    let mut cache = cache_lock.lock().await;
    // Sample clock after acquiring the lock, before network exchange, so queued
    // waiters see current time and expiry never overestimates server issuance time.
    let check_now = now();
    if let Some(entry) = cache
        .as_ref()
        .filter(|e| e.is_usable(&key, check_now, skew))
    {
        return Ok(entry.access_token.clone());
    }
    let fetched = fetcher().await?;
    validate_oauth_token_value(&fetched.access_token, "OAuth access token")?;
    let cached = compute_token_expiry(check_now, fetched.expires_in).and_then(|exp| {
        let entry = CachedToken {
            key,
            access_token: fetched.access_token.clone(),
            expires_at: exp,
        };
        entry
            .is_usable(&entry.key, check_now, skew)
            .then_some(entry)
    });
    *cache = cached;
    Ok(fetched.access_token)
}

fn compute_token_expiry(now: Instant, expires_in: Option<u64>) -> Option<Instant> {
    let ttl_secs = match expires_in {
        Some(0) => return None,
        Some(secs) => secs.min(MAX_OAUTH_TOKEN_TTL_SECS),
        None => DEFAULT_OAUTH_TOKEN_TTL_SECS,
    };
    now.checked_add(Duration::from_secs(ttl_secs))
}

pub(crate) async fn send_token_request(
    client: &reqwest::Client,
    url: reqwest::Url,
    params: &[(&'static str, String)],
    deadline: Instant,
) -> Result<reqwest::Response, McpError> {
    ensure_auth_deadline(deadline)?;
    let response = tokio::time::timeout_at(deadline, client.post(url).form(params).send())
        .await
        .map_err(|_| McpError::Auth("Token request timed out".to_string()))?
        .map_err(|e| McpError::Auth(format!("Token request failed: {}", e.without_url())))?;
    ensure_auth_deadline(deadline)?;
    Ok(response)
}

pub(crate) async fn read_token_response_body(
    response: &mut reqwest::Response,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, McpError> {
    let status = response.status();
    if status.is_redirection() {
        return Err(McpError::Auth(format!(
            "OAuth token endpoint redirect rejected ({status})"
        )));
    }
    if !status.is_success() {
        let error_limit = max_bytes.min(ERROR_BODY_MAX_BYTES);
        let _ = read_bounded_body(response, error_limit, deadline)
            .await
            .map_err(map_token_body_err)?;
        return Err(McpError::Auth(format!("Token endpoint returned {status}")));
    }
    read_bounded_body(response, max_bytes, deadline)
        .await
        .map_err(map_token_body_err)
}

pub(crate) fn parse_token_response(body: &[u8]) -> Result<OAuthTokenResponse, McpError> {
    let token_response: OAuthTokenResponse = serde_json::from_slice(body)
        .map_err(|_| McpError::Auth("Failed to parse token response".to_string()))?;
    super::origin::validate_bearer_type(&token_response.token_type)?;
    if token_response.access_token.trim().is_empty() {
        return Err(McpError::Auth(
            "Token response contained empty access_token".to_string(),
        ));
    }
    if token_response
        .access_token
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(McpError::Auth(
            "Token response contained invalid access_token".to_string(),
        ));
    }
    Ok(token_response)
}

fn ensure_auth_deadline(deadline: Instant) -> Result<(), McpError> {
    remaining_timeout(deadline)
        .map(|_| ())
        .map_err(|_| McpError::Auth("Token request timed out".to_string()))
}

pub(crate) fn map_token_body_err(err: BodyReadError) -> McpError {
    match err {
        BodyReadError::TooLarge { limit, .. } => {
            McpError::Auth(format!("Token response exceeded {limit} byte limit"))
        }
        BodyReadError::Timeout => McpError::Auth("Token response timed out".to_string()),
        BodyReadError::Transport(_) => McpError::Auth("Failed to read token response".to_string()),
    }
}
