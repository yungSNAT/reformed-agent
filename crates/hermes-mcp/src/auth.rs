//! MCP OAuth Authentication (Requirement 14.4)
//!
//! Provides authentication for remote MCP servers:
//! - **McpAuthProvider**: Trait for authentication providers
//! - **OAuthConfig**: OAuth 2.1 client credentials flow with single-flight token caching
//! - **BearerTokenAuth**: Simple bearer token authentication
//! - **OAuth 2.1 primitives**: PKCE `S256`, RFC 9728 / RFC 8414 discovery, RFC 7591 dynamic
//!   client registration, and origin-bound OAuth grants

pub mod discovery;
pub mod origin;
pub mod pkce;
pub mod registration;
mod token_cache;

use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::SocketAddr;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use tokio::time::Instant;
use tracing::debug;

use crate::http_security::build_pinned_resource_client_builder;
use crate::http_security::is_loopback_host;
use crate::http_security::prepare_public_resource_client;
use crate::http_security::system_lookup_host;
use crate::http_security::validate_configured_http_url;
use crate::http_security::ResourceFetchConfig;
use crate::http_security::OAUTH_CONNECT_TIMEOUT;
use crate::http_security::OAUTH_TOKEN_MAX_BYTES;
use crate::http_security::OAUTH_TOTAL_TIMEOUT;
use crate::McpError;

use token_cache::get_or_refresh_token;
pub(crate) use token_cache::map_token_body_err;
use token_cache::parse_token_response;
use token_cache::read_token_response_body;
use token_cache::send_token_request;
use token_cache::OAuthTokenResponse;
use token_cache::SharedTokenCache;
use token_cache::TokenCacheKey;

pub use discovery::authorization_server_metadata_urls;
pub use discovery::build_authorization_url;
pub use discovery::discover_authorization_server_metadata;
pub use discovery::discover_protected_resource_metadata;
pub use discovery::protected_resource_metadata_urls;
pub use discovery::AuthorizationServerMetadata;
pub use discovery::AuthorizationUrlParams;
pub use discovery::ProtectedResourceMetadata;
pub use discovery::ValidatedAuthorizationServer;
pub use discovery::OAUTH_METADATA_MAX_BYTES;
pub use origin::OriginBoundOAuthGrant;
pub use origin::ServerOrigin;
pub use origin::MAX_OAUTH_TOKEN_LEN;
pub use pkce::compute_s256_challenge;
pub use pkce::generate_oauth_state;
pub use pkce::validate_pkce_verifier;
pub use pkce::PkcePair;
pub use pkce::PKCE_CHALLENGE_METHOD;
pub use pkce::PKCE_VERIFIER_MAX_LEN;
pub use pkce::PKCE_VERIFIER_MIN_LEN;
pub use registration::register_dynamic_client;
pub use registration::validate_oauth_redirect_uri;
pub use registration::DynamicClientRegistrationRequest;
pub use registration::DynamicClientRegistrationResponse;
pub use registration::MAX_CLIENT_ID_LEN;
pub use registration::MAX_CLIENT_NAME_LEN;
pub use registration::MAX_CLIENT_SECRET_LEN;
pub use registration::MAX_REDIRECT_URIS;
pub use registration::MAX_SCOPE_LEN;
pub use token_cache::DEFAULT_OAUTH_TOKEN_TTL_SECS;
pub use token_cache::DEFAULT_TOKEN_EXPIRY_SKEW;
pub use token_cache::MAX_OAUTH_TOKEN_TTL_SECS;

const REDACTED_SECRET: &str = "[REDACTED]";

const OAUTH_FETCH_CONFIG: ResourceFetchConfig = ResourceFetchConfig {
    connect_timeout: OAUTH_CONNECT_TIMEOUT,
    total_timeout: OAUTH_TOTAL_TIMEOUT,
    max_bytes: OAUTH_TOKEN_MAX_BYTES,
};

// ---------------------------------------------------------------------------
// McpAuthProvider trait
// ---------------------------------------------------------------------------

/// Trait for providing authentication tokens for MCP server connections.
#[async_trait::async_trait]
pub trait McpAuthProvider: Send + Sync {
    /// Get an authentication token suitable for an Authorization header.
    async fn get_token(&self) -> Result<String, McpError>;

    /// Discard a cached token rejected by the resource server, if it is still current.
    async fn token_rejected(&self, _token: &str) {}

    /// Get the type name of this auth provider (for logging/debugging).
    fn provider_type(&self) -> &str;
}

// ---------------------------------------------------------------------------
// BearerTokenAuth
// ---------------------------------------------------------------------------

/// Simple bearer token authentication provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BearerTokenAuth {
    /// The bearer token to use for authentication.
    pub token: String,
}

impl BearerTokenAuth {
    /// Create a new bearer token auth provider.
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
        }
    }
}

#[async_trait::async_trait]
impl McpAuthProvider for BearerTokenAuth {
    async fn get_token(&self) -> Result<String, McpError> {
        if self.token.is_empty() {
            return Err(McpError::Auth("Bearer token is empty".to_string()));
        }
        Ok(self.token.clone())
    }

    fn provider_type(&self) -> &str {
        "bearer"
    }
}

// ---------------------------------------------------------------------------
// OAuthConfig
// ---------------------------------------------------------------------------

/// OAuth2 client credentials flow configuration with single-flight token caching.
#[derive(Clone, Serialize, Deserialize)]
pub struct OAuthConfig {
    /// OAuth2 client ID.
    pub client_id: String,
    /// OAuth2 client secret.
    pub client_secret: String,
    /// Authorization server URL for the authorize endpoint.
    pub auth_url: String,
    /// Token endpoint URL for exchanging authorization codes or refreshing tokens.
    pub token_url: String,
    /// OAuth2 scopes to request.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Optional audience parameter for the token request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    #[serde(skip)]
    token_cache: SharedTokenCache,
}

impl PartialEq for OAuthConfig {
    fn eq(&self, other: &Self) -> bool {
        self.client_id == other.client_id
            && self.client_secret == other.client_secret
            && self.auth_url == other.auth_url
            && self.token_url == other.token_url
            && self.scopes == other.scopes
            && self.audience == other.audience
    }
}

impl fmt::Debug for OAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &REDACTED_SECRET)
            .field("scopes", &self.scopes)
            .field("audience", &self.audience)
            .finish()
    }
}

impl OAuthConfig {
    /// Create a new OAuth configuration.
    pub fn new(
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        auth_url: impl Into<String>,
        token_url: impl Into<String>,
    ) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            auth_url: auth_url.into(),
            token_url: token_url.into(),
            scopes: Vec::new(),
            audience: None,
            token_cache: SharedTokenCache::default(),
        }
    }

    /// Add a scope to request.
    pub fn with_scope(mut self, scope: impl Into<String>) -> Self {
        self.scopes.push(scope.into());
        self
    }

    /// Set the audience parameter.
    pub fn with_audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    /// Clears any cached access token so the next [`McpAuthProvider::get_token`] call refreshes.
    pub async fn invalidate_cached_token(&self) {
        let mut cache = self.token_cache.lock().await;
        *cache = None;
    }

    fn cache_key(&self) -> TokenCacheKey {
        TokenCacheKey {
            client_id: self.client_id.clone(),
            client_secret: self.client_secret.clone(),
            token_url: self.token_url.clone(),
            scopes: self.scopes.clone(),
            audience: self.audience.clone(),
        }
    }

    #[cfg(test)]
    async fn fetch_token(&self, client: &reqwest::Client) -> Result<String, McpError> {
        self.fetch_token_with_limits(client, OAUTH_TOTAL_TIMEOUT, OAUTH_TOKEN_MAX_BYTES)
            .await
    }

    fn build_token_form_params(&self) -> Vec<(&'static str, String)> {
        let mut params = vec![
            ("grant_type", "client_credentials".to_string()),
            ("client_id", self.client_id.clone()),
            ("client_secret", self.client_secret.clone()),
        ];
        if !self.scopes.is_empty() {
            params.push(("scope", self.scopes.join(" ")));
        }
        if let Some(ref audience) = self.audience {
            params.push(("audience", audience.clone()));
        }
        params
    }

    #[cfg(test)]
    pub(crate) async fn fetch_token_with_limits(
        &self,
        client: &reqwest::Client,
        total_timeout: Duration,
        max_bytes: usize,
    ) -> Result<String, McpError> {
        let url = validate_configured_http_url(&self.token_url, "OAuth token endpoint")?;
        let response = self
            .fetch_token_response_with_limits(
                client,
                url,
                Instant::now() + total_timeout,
                max_bytes,
            )
            .await?;
        Ok(response.access_token)
    }

    async fn fetch_token_response_with_limits(
        &self,
        client: &reqwest::Client,
        url: reqwest::Url,
        deadline: Instant,
        max_bytes: usize,
    ) -> Result<OAuthTokenResponse, McpError> {
        let params = self.build_token_form_params();
        let mut response = send_token_request(client, url, &params, deadline).await?;
        let body = read_token_response_body(&mut response, max_bytes, deadline).await?;
        parse_token_response(&body)
    }

    pub(crate) async fn get_token_with<C, F, Fut>(
        &self,
        now: C,
        skew: Duration,
        fetcher: F,
    ) -> Result<String, McpError>
    where
        C: Fn() -> Instant,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<OAuthTokenResponse, McpError>>,
    {
        get_or_refresh_token(&self.token_cache, self.cache_key(), now, skew, fetcher).await
    }
}

async fn prepare_oauth_client_with<F, Fut>(
    endpoint: &reqwest::Url,
    deadline: Instant,
    resolver: F,
) -> Result<reqwest::Client, McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    if endpoint.host_str().is_some_and(is_loopback_host) {
        validate_configured_http_url(endpoint.as_str(), "OAuth endpoint")?;
        let loopback_addrs = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
        ];
        let client = build_pinned_resource_client_builder(
            Some(("localhost", &loopback_addrs)),
            OAUTH_CONNECT_TIMEOUT,
        )
        .build()
        .expect("HTTP client builds as Client::new() does");
        return Ok(client);
    }
    let (_, client) =
        prepare_public_resource_client(endpoint.as_str(), OAUTH_FETCH_CONFIG, deadline, resolver)
            .await?;
    Ok(client)
}

#[async_trait::async_trait]
impl McpAuthProvider for OAuthConfig {
    async fn token_rejected(&self, token: &str) {
        let mut cache = self.token_cache.lock().await;
        if cache
            .as_ref()
            .is_some_and(|entry| entry.matches(&self.cache_key(), token))
        {
            *cache = None;
        }
    }

    async fn get_token(&self) -> Result<String, McpError> {
        debug!("Getting OAuth token via client credentials flow");
        let deadline = Instant::now() + OAUTH_TOTAL_TIMEOUT;
        let token = self.get_token_with(Instant::now, DEFAULT_TOKEN_EXPIRY_SKEW, || async {
            let url = validate_configured_http_url(&self.token_url, "OAuth token endpoint")?;
            let client = prepare_oauth_client_with(&url, deadline, system_lookup_host).await?;
            self.fetch_token_response_with_limits(&client, url, deadline, OAUTH_TOKEN_MAX_BYTES)
                .await
        });
        tokio::time::timeout_at(deadline, token)
            .await
            .map_err(|_| McpError::Auth("Token request timed out".into()))?
    }

    fn provider_type(&self) -> &str {
        "oauth2"
    }
}

#[cfg(test)]
#[path = "auth_security_tests.rs"]
mod security_tests;

#[cfg(test)]
mod cache_tests;

#[cfg(test)]
mod oauth21_tests;

#[cfg(test)]
mod discovery_tests;

#[cfg(test)]
mod registration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bearer_token_auth() {
        let auth = BearerTokenAuth::new("test-token-123");
        assert_eq!(auth.token, "test-token-123");
        assert_eq!(auth.provider_type(), "bearer");
    }

    #[tokio::test]
    async fn test_bearer_token_get_token() {
        let auth = BearerTokenAuth::new("test-token-123");
        let token = auth.get_token().await.unwrap();
        assert_eq!(token, "test-token-123");
        auth.token_rejected(&token).await;
        assert_eq!(auth.get_token().await.unwrap(), token);
    }

    #[tokio::test]
    async fn test_bearer_token_empty() {
        let auth = BearerTokenAuth::new("");
        let result = auth.get_token().await;
        assert!(result.is_err());
    }

    #[test]
    fn test_oauth_config_new() {
        let config = OAuthConfig::new(
            "client-id",
            "client-secret",
            "https://auth.example.com/authorize",
            "https://auth.example.com/token",
        );
        assert_eq!(config.client_id, "client-id");
        assert_eq!(config.client_secret, "client-secret");
        assert_eq!(config.auth_url, "https://auth.example.com/authorize");
        assert_eq!(config.token_url, "https://auth.example.com/token");
        assert!(config.scopes.is_empty());
        assert!(config.audience.is_none());
    }

    #[test]
    fn test_oauth_config_with_scopes() {
        let config = OAuthConfig::new("id", "secret", "auth", "token")
            .with_scope("read")
            .with_scope("write")
            .with_audience("api.example.com");
        assert_eq!(config.scopes, vec!["read", "write"]);
        assert_eq!(config.audience, Some("api.example.com".to_string()));
    }

    #[test]
    fn test_oauth_config_provider_type() {
        let config = OAuthConfig::new("id", "secret", "auth", "token");
        assert_eq!(config.provider_type(), "oauth2");
    }

    #[test]
    fn test_oauth_token_serialization() {
        let auth = BearerTokenAuth::new("token123");
        let json = serde_json::to_string(&auth).unwrap();
        let deserialized: BearerTokenAuth = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.token, "token123");
    }

    #[test]
    fn test_oauth_config_serialization() {
        let config = OAuthConfig::new("id", "secret", "auth", "token")
            .with_scope("read")
            .with_audience("api");
        let json = serde_json::to_string(&config).unwrap();
        let deserialized: OAuthConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.client_id, "id");
        assert_eq!(deserialized.scopes, vec!["read"]);
        assert_eq!(deserialized.audience, Some("api".to_string()));
    }

    async fn exchange_with_fixture(
        status: &str,
        body: &str,
        configure: impl FnOnce(OAuthConfig) -> OAuthConfig,
    ) -> (Result<String, McpError>, String) {
        use crate::transport::tests::answer_once_with_body;
        use tokio::net::TcpListener;
        use tokio::time::timeout;

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        let endpoint = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let token_url = format!("http://{}/token", endpoint.local_addr().unwrap());
        let config = configure(OAuthConfig::new(
            "fixture-client",
            "fixture-secret",
            "about:blank",
            token_url,
        ));
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (result, (head, form)) = timeout(Duration::from_secs(10), async {
            tokio::join!(
                config.fetch_token(&client),
                answer_once_with_body(&endpoint, reply)
            )
        })
        .await
        .expect("loopback token exchange timed out");
        assert!(head.starts_with("post /token http/1.1"));
        assert!(head.contains("content-type: application/x-www-form-urlencoded"));
        (result, form)
    }

    #[tokio::test]
    async fn oauth_exchange_uses_only_the_loopback_endpoint() {
        let (result, form) = exchange_with_fixture(
            "200 OK",
            r#"{"access_token":"fixture-access","expires_in":3600}"#,
            |config| {
                config
                    .with_scope("read")
                    .with_scope("write")
                    .with_audience("fixture-api")
            },
        )
        .await;
        assert_eq!(result.unwrap(), "fixture-access");
        let mut fields = form.split('&').collect::<Vec<_>>();
        fields.sort_unstable();
        assert_eq!(
            fields,
            [
                "audience=fixture-api",
                "client_id=fixture-client",
                "client_secret=fixture-secret",
                "grant_type=client_credentials",
                "scope=read+write",
            ]
        );
        for (status, body, expected) in [
            (
                "403 Forbidden",
                "fixture denial",
                "Token endpoint returned 403 Forbidden",
            ),
            (
                "200 OK",
                r#"{"expires_in":3600}"#,
                "Failed to parse token response",
            ),
            (
                "200 OK",
                r#"{"access_token":"fixture-access","token_type":"DPoP"}"#,
                "Unsupported OAuth token_type",
            ),
        ] {
            let (result, form) = exchange_with_fixture(status, body, |config| config).await;
            let error = result.expect_err("expected a token exchange error");
            assert!(
                matches!(&error, McpError::Auth(message) if message == expected && !message.contains("fixture denial")),
                "{error}"
            );
            assert!(!form.contains("scope=") && !form.contains("audience="));
        }

        let config = OAuthConfig::new("fixture-client", "fixture-secret", "about:blank", "invalid");
        let error = config.get_token().await.expect_err("invalid endpoint URL");
        assert!(matches!(&error, McpError::Config(_)), "{error}");
    }
}
