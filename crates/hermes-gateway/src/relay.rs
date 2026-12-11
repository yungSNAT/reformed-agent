//! Relay connector protocol contracts.
//!
//! Reformed Agent does not register the upstream experimental relay connector as a
//! default platform adapter, but the gateway crate owns the stable wire
//! contracts we need to preserve when/if a transport is enabled.

use base64::{engine::general_purpose, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

pub const RELAY_UNAUTHORIZED_CLOSE_CODE: u16 = 4401;
const RELAY_CLIENT_CREDENTIALS_TIMEOUT_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayCloseDisposition {
    Retryable,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayIdentityTokenMode {
    NousPortal,
    GenericOidcClientCredentials,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RelayIdentityProviderConfig {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: String,
    pub scope: String,
}

impl RelayIdentityProviderConfig {
    pub fn new(
        token_url: impl Into<String>,
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        Self {
            token_url: token_url.into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            scope: scope.into(),
        }
        .normalized()
    }

    pub fn normalized(mut self) -> Self {
        self.token_url = self.token_url.trim().to_string();
        self.client_id = self.client_id.trim().to_string();
        self.client_secret = self.client_secret.trim().to_string();
        self.scope = self.scope.trim().to_string();
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayIdentityTokenError {
    MissingClientCredentials,
    Request(String),
    MissingAccessToken,
}

impl std::fmt::Display for RelayIdentityTokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingClientCredentials => {
                write!(
                    f,
                    "gateway.idp.token_url configured but client_id/client_secret missing"
                )
            }
            Self::Request(err) => write!(f, "IdP client_credentials request failed: {err}"),
            Self::MissingAccessToken => {
                write!(f, "IdP client_credentials response had no access_token")
            }
        }
    }
}

impl std::error::Error for RelayIdentityTokenError {}

/// Connector-forwarded passthrough-plane request (`passthrough_forward`).
///
/// The connector edge already verified provider signatures and stripped shared
/// identity credentials before forwarding this frame over the authenticated
/// outbound relay socket. `body` is decoded back to the exact byte payload carried
/// by the connector's `bodyB64` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayPassthroughForward {
    pub platform: String,
    pub bot_id: String,
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub buffer_id: Option<String>,
}

impl RelayPassthroughForward {
    pub fn body_b64(&self) -> String {
        general_purpose::STANDARD.encode(&self.body)
    }
}

/// Decode a relay `passthrough_forward` frame.
///
/// Malformed base64 is tolerated as an empty body so a bad forwarded request
/// cannot kill the relay reader loop.
pub fn relay_passthrough_forward_from_frame(frame: &Value) -> Option<RelayPassthroughForward> {
    if frame.get("type").and_then(Value::as_str) != Some("passthrough_forward") {
        return None;
    }
    let raw = frame.get("forward")?.as_object()?;
    let body = raw
        .get("bodyB64")
        .and_then(Value::as_str)
        .and_then(|body| general_purpose::STANDARD.decode(body).ok())
        .unwrap_or_default();
    let headers = raw
        .get("headers")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let pair = item.as_array()?;
                    if pair.len() != 2 {
                        return None;
                    }
                    Some((
                        pair[0].as_str().unwrap_or_default().to_string(),
                        pair[1].as_str().unwrap_or_default().to_string(),
                    ))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(RelayPassthroughForward {
        platform: raw
            .get("platform")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        bot_id: raw
            .get("botId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        method: raw
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        path: raw
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        headers,
        body,
        buffer_id: frame
            .get("bufferId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
    })
}

pub fn relay_going_idle_frame() -> Value {
    json!({"type": "going_idle"})
}

pub fn relay_inbound_ack_frame(buffer_id: &str) -> Option<Value> {
    let buffer_id = buffer_id.trim();
    (!buffer_id.is_empty()).then(|| json!({"type": "inbound_ack", "bufferId": buffer_id}))
}

pub fn relay_identity_provider_config_from_sources(
    env: RelayIdentityProviderConfig,
    config: RelayIdentityProviderConfig,
) -> RelayIdentityProviderConfig {
    let env = env.normalized();
    if !env.token_url.is_empty() {
        return env;
    }
    let config = config.normalized();
    RelayIdentityProviderConfig {
        token_url: config.token_url,
        client_id: first_nonempty(env.client_id, config.client_id),
        client_secret: first_nonempty(env.client_secret, config.client_secret),
        scope: first_nonempty(env.scope, config.scope),
    }
}

pub fn relay_identity_token_mode(config: &RelayIdentityProviderConfig) -> RelayIdentityTokenMode {
    if config.token_url.trim().is_empty() {
        RelayIdentityTokenMode::NousPortal
    } else {
        RelayIdentityTokenMode::GenericOidcClientCredentials
    }
}

pub fn relay_client_credentials_form(
    config: &RelayIdentityProviderConfig,
) -> Result<Vec<(String, String)>, RelayIdentityTokenError> {
    let config = config.clone().normalized();
    if config.client_id.is_empty() || config.client_secret.is_empty() {
        return Err(RelayIdentityTokenError::MissingClientCredentials);
    }
    let mut form = vec![
        ("grant_type".to_string(), "client_credentials".to_string()),
        ("client_id".to_string(), config.client_id),
        ("client_secret".to_string(), config.client_secret),
    ];
    if !config.scope.is_empty() {
        form.push(("scope".to_string(), config.scope));
    }
    Ok(form)
}

pub async fn relay_fetch_client_credentials_identity_token(
    config: &RelayIdentityProviderConfig,
) -> Result<String, RelayIdentityTokenError> {
    let config = config.clone().normalized();
    let form = relay_client_credentials_form(&config)?;
    let validated_url = require_tls_or_loopback_relay_url(&config.token_url)
        .map_err(RelayIdentityTokenError::Request)?;
    if !matches!(validated_url.scheme(), "https" | "http") {
        return Err(RelayIdentityTokenError::Request(format!(
            "token URL must use https (or http on loopback), got '{}'",
            validated_url.scheme()
        )));
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(
            RELAY_CLIENT_CREDENTIALS_TIMEOUT_SECS,
        ))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| RelayIdentityTokenError::Request(err.to_string()))?;
    let response = client
        .post(validated_url)
        .form(&form)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|err| RelayIdentityTokenError::Request(err.to_string()))?;
    if !response.status().is_success() {
        return Err(RelayIdentityTokenError::Request(format!(
            "token endpoint returned {}",
            response.status()
        )));
    }
    let payload = response
        .json::<Value>()
        .await
        .map_err(|err| RelayIdentityTokenError::Request(err.to_string()))?;
    payload
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(ToOwned::to_owned)
        .ok_or(RelayIdentityTokenError::MissingAccessToken)
}

/// Resolve the platform-neutral relay scope discriminator.
///
/// `scope_id` is canonical; `guild_id` is a deprecated compatibility alias
/// retained during the cross-repo relay wire migration.
pub fn relay_scope_id_from_source(source: &Value) -> Option<String> {
    source
        .get("scope_id")
        .or_else(|| source.get("guild_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Dual-write canonical `scope_id` and deprecated `guild_id` alias.
pub fn relay_dual_write_scope_id(source: &mut Value, scope_id: &str) -> bool {
    let scope_id = scope_id.trim();
    if scope_id.is_empty() {
        return false;
    }
    let Some(map) = source.as_object_mut() else {
        return false;
    };
    map.insert("scope_id".to_string(), Value::String(scope_id.to_string()));
    map.insert("guild_id".to_string(), Value::String(scope_id.to_string()));
    true
}

/// Classify relay socket close events.
///
/// A connector `4401` before the first successful descriptor/handshake remains
/// retryable because provisioning may still be racing. The same close code after
/// a successful handshake is a terminal opt-out/credential-revocation signal.
pub fn relay_close_disposition(
    close_code: Option<u16>,
    handshake_succeeded: bool,
) -> RelayCloseDisposition {
    if close_code == Some(RELAY_UNAUTHORIZED_CLOSE_CODE) && handshake_succeeded {
        RelayCloseDisposition::Disabled
    } else {
        RelayCloseDisposition::Retryable
    }
}

pub fn relay_platform_state_for_close(
    close_code: Option<u16>,
    handshake_succeeded: bool,
) -> &'static str {
    match relay_close_disposition(close_code, handshake_succeeded) {
        RelayCloseDisposition::Disabled => "disabled",
        RelayCloseDisposition::Retryable => "retrying",
    }
}

/// Return `true` when `host` is a loopback host (`localhost`, `127.0.0.0/8`, `::1`, or
/// IPv4-mapped loopback `::ffff:127.0.0.0/104`).
#[must_use]
pub fn is_loopback_relay_host(host: &url::Host<&str>) -> bool {
    match host {
        url::Host::Domain(domain) => {
            let trimmed = domain.trim_end_matches('.');
            trimmed.eq_ignore_ascii_case("localhost")
        }
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// Gate relay URLs so credentials are only sent over TLS (`https://`/`wss://`) or to loopback
/// (`http://`/`ws://` on `localhost`, `127.0.0.0/8`, or `::1`).
pub fn require_tls_or_loopback_relay_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("relay URL must not be empty".to_string());
    }
    let url = Url::parse(trimmed).map_err(|err| format!("invalid relay URL: {err}"))?;
    let host = url
        .host()
        .ok_or_else(|| "relay URL must include a host".to_string())?;
    match url.scheme() {
        "https" | "wss" => Ok(url),
        "http" | "ws" if is_loopback_relay_host(&host) => Ok(url),
        "http" | "ws" => Err(format!(
            "refusing plaintext {}:// relay URL to non-loopback host '{}'; use TLS (https/wss) or loopback",
            url.scheme(),
            host
        )),
        other => Err(format!(
            "unsupported relay URL scheme '{other}'; expected https, wss, or loopback http/ws"
        )),
    }
}

/// Validate an authenticated relay WebSocket dial URL (`wss://` anywhere or `ws://` on loopback).
pub fn relay_dial_url(relay_url: &str) -> Result<String, String> {
    let url = require_tls_or_loopback_relay_url(relay_url)?;
    match url.scheme() {
        "wss" | "ws" => Ok(url.to_string()),
        other => Err(format!(
            "relay dial URL must use wss (or ws on loopback), got '{other}'"
        )),
    }
}

/// Validate a redirect hop during a credentialed relay WebSocket dial.
///
/// Resolves `location` against `current_url`, enforces TLS-or-loopback on the target hop,
/// and refuses any `wss://` -> `ws://` downgrade (even to loopback).
pub fn validate_relay_dial_redirect_hop(
    current_url: &str,
    location: &str,
) -> Result<String, String> {
    let current = Url::parse(&relay_dial_url(current_url)?)
        .map_err(|err| format!("invalid relay URL: {err}"))?;
    let loc = location.trim();
    if loc.is_empty() {
        return Err("relay redirect location must not be empty".to_string());
    }
    let resolved = current
        .join(loc)
        .map_err(|err| format!("invalid relay redirect location: {err}"))?;
    let validated = relay_dial_url(resolved.as_str())?;
    let target =
        Url::parse(&validated).map_err(|err| format!("invalid relay redirect target: {err}"))?;
    if current.scheme() == "wss" && target.scheme() == "ws" {
        return Err(
            "refusing TLS downgrade from wss:// to ws:// on relay WebSocket redirect".to_string(),
        );
    }
    Ok(validated)
}

/// Convert a validated relay URL into its HTTP(S) media/management base URL.
pub fn relay_media_base_url(relay_url: &str) -> Result<String, String> {
    let mut url = require_tls_or_loopback_relay_url(relay_url)?;
    let scheme = match url.scheme() {
        "ws" | "http" => "http",
        _ => "https",
    };
    let _ = url.set_scheme(scheme);
    Ok(url.to_string().trim_end_matches('/').to_string())
}

/// Convert a relay dial URL to the management-plane `/relay/policy` URL.
///
/// Refuses remote plaintext `ws://`/`http://` URLs so relay credentials are never sent in
/// cleartext off loopback.
pub fn relay_policy_url(relay_url: &str) -> Option<String> {
    let mut url = require_tls_or_loopback_relay_url(relay_url).ok()?;
    let scheme = match url.scheme() {
        "ws" | "http" => "http",
        _ => "https",
    };
    url.set_scheme(scheme).ok()?;
    let path = url.path().trim_end_matches('/');
    url.set_path(&format!("{path}/policy"));
    Some(url.to_string())
}

/// Wake URL precedence: managed/container env first, then config.yaml.
pub fn relay_wake_url_from_sources(
    env_value: Option<&str>,
    config_value: Option<&str>,
) -> Option<String> {
    env_value
        .and_then(normalize_relay_urlish)
        .or_else(|| config_value.and_then(normalize_relay_urlish))
}

fn normalize_relay_urlish(value: &str) -> Option<String> {
    let value = value.trim().trim_end_matches('/');
    (!value.is_empty()).then(|| value.to_string())
}

fn first_nonempty(primary: String, fallback: String) -> String {
    if primary.trim().is_empty() {
        fallback
    } else {
        primary
    }
}

/// Connector-side relevance policy projected from platform mention controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelayRelevancePolicy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_address: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub free_response_scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_other_bots: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

pub fn relay_relevance_policy<I, S>(
    require_mention: Option<bool>,
    free_response_scopes: I,
    allow_bots: Option<&str>,
) -> Option<RelayRelevancePolicy>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let free_response_scopes = free_response_scopes
        .into_iter()
        .flat_map(|item| {
            item.as_ref()
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let allow_other_bots = allow_bots
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|value| matches!(value.as_str(), "mentions" | "all" | "true" | "1" | "yes"));
    if require_mention.is_none() && free_response_scopes.is_empty() && !allow_other_bots {
        return None;
    }
    Some(RelayRelevancePolicy {
        require_address: require_mention,
        free_response_scopes,
        allow_other_bots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn passthrough_forward_decodes_exact_body_and_headers() {
        let body = b"{\"type\":2,\"data\":{\"name\":\"ship\"}}";
        let frame = json!({
            "type": "passthrough_forward",
            "bufferId": "buf-1",
            "forward": {
                "platform": "discord",
                "botId": "bot-7",
                "method": "POST",
                "path": "/interactions",
                "headers": [["content-type", "application/json"], ["x-extra", "1"]],
                "bodyB64": general_purpose::STANDARD.encode(body),
            }
        });
        let forward = relay_passthrough_forward_from_frame(&frame).expect("forward");
        assert_eq!(forward.platform, "discord");
        assert_eq!(forward.bot_id, "bot-7");
        assert_eq!(forward.body, body);
        assert_eq!(forward.body_b64(), general_purpose::STANDARD.encode(body));
        assert_eq!(forward.buffer_id.as_deref(), Some("buf-1"));
        assert_eq!(
            forward.headers,
            vec![
                ("content-type".to_string(), "application/json".to_string()),
                ("x-extra".to_string(), "1".to_string())
            ]
        );
    }

    #[test]
    fn passthrough_forward_tolerates_malformed_body() {
        let frame = json!({
            "type": "passthrough_forward",
            "forward": {"platform": "discord", "bodyB64": "not-base64!!!"}
        });
        let forward = relay_passthrough_forward_from_frame(&frame).expect("forward");
        assert!(forward.body.is_empty());
    }

    #[test]
    fn relay_control_frames_match_connector_contract() {
        assert_eq!(relay_going_idle_frame(), json!({"type": "going_idle"}));
        assert_eq!(
            relay_inbound_ack_frame(" buf-9 ").unwrap(),
            json!({"type": "inbound_ack", "bufferId": "buf-9"})
        );
        assert!(relay_inbound_ack_frame("   ").is_none());
    }

    #[test]
    fn relay_identity_token_mode_defaults_to_nous_portal() {
        let cfg = RelayIdentityProviderConfig::default();
        assert_eq!(
            relay_identity_token_mode(&cfg),
            RelayIdentityTokenMode::NousPortal
        );
    }

    #[test]
    fn relay_identity_provider_env_token_url_wins_over_config() {
        let env = RelayIdentityProviderConfig::new(
            " https://env-idp.example/token ",
            "env-client",
            "env-secret",
            "env.scope",
        );
        let config = RelayIdentityProviderConfig::new(
            "https://cfg-idp.example/token",
            "cfg-client",
            "cfg-secret",
            "cfg.scope",
        );

        let resolved = relay_identity_provider_config_from_sources(env, config);

        assert_eq!(resolved.token_url, "https://env-idp.example/token");
        assert_eq!(resolved.client_id, "env-client");
        assert_eq!(resolved.client_secret, "env-secret");
        assert_eq!(resolved.scope, "env.scope");
        assert_eq!(
            relay_identity_token_mode(&resolved),
            RelayIdentityTokenMode::GenericOidcClientCredentials
        );
    }

    #[test]
    fn relay_identity_provider_config_fills_from_config_and_env_overrides_creds() {
        let env = RelayIdentityProviderConfig::new("", "env-client", "", "env.scope");
        let config = RelayIdentityProviderConfig::new(
            "https://cfg-idp.example/token",
            "cfg-client",
            "cfg-secret",
            "cfg.scope",
        );

        let resolved = relay_identity_provider_config_from_sources(env, config);

        assert_eq!(resolved.token_url, "https://cfg-idp.example/token");
        assert_eq!(resolved.client_id, "env-client");
        assert_eq!(resolved.client_secret, "cfg-secret");
        assert_eq!(resolved.scope, "env.scope");
    }

    #[test]
    fn relay_client_credentials_form_matches_oidc_contract() {
        let form = relay_client_credentials_form(&RelayIdentityProviderConfig::new(
            "https://idp.example/token",
            "agent-client",
            "shh",
            "connector.provision",
        ))
        .expect("form");

        assert_eq!(
            form,
            vec![
                ("grant_type".to_string(), "client_credentials".to_string()),
                ("client_id".to_string(), "agent-client".to_string()),
                ("client_secret".to_string(), "shh".to_string()),
                ("scope".to_string(), "connector.provision".to_string()),
            ]
        );
    }

    #[test]
    fn relay_client_credentials_form_fails_closed_without_secret() {
        let err = relay_client_credentials_form(&RelayIdentityProviderConfig::new(
            "https://idp.example/token",
            "agent-client",
            "",
            "",
        ))
        .expect_err("missing secret");

        assert_eq!(err, RelayIdentityTokenError::MissingClientCredentials);
        assert!(err.to_string().contains("client_id/client_secret missing"));
    }

    #[tokio::test]
    async fn relay_client_credentials_fetch_posts_form_and_returns_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .and(header("accept", "application/json"))
            .and(body_string_contains("grant_type=client_credentials"))
            .and(body_string_contains("client_id=agent-client"))
            .and(body_string_contains("client_secret=shh"))
            .and(body_string_contains("scope=connector.provision"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "idp-workload-token",
                "token_type": "Bearer",
            })))
            .expect(1)
            .mount(&server)
            .await;

        let token =
            relay_fetch_client_credentials_identity_token(&RelayIdentityProviderConfig::new(
                format!("{}/token", server.uri()),
                "agent-client",
                "shh",
                "connector.provision",
            ))
            .await
            .expect("token");

        assert_eq!(token, "idp-workload-token");
        server.verify().await;
    }

    #[tokio::test]
    async fn relay_client_credentials_fetch_requires_access_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"token_type":"Bearer"})))
            .mount(&server)
            .await;

        let err = relay_fetch_client_credentials_identity_token(&RelayIdentityProviderConfig::new(
            format!("{}/token", server.uri()),
            "c",
            "s",
            "",
        ))
        .await
        .expect_err("missing token");

        assert_eq!(err, RelayIdentityTokenError::MissingAccessToken);
    }

    #[test]
    fn relay_scope_id_prefers_canonical_and_falls_back_to_guild_alias() {
        assert_eq!(
            relay_scope_id_from_source(&json!({"scope_id": "S1", "guild_id": "G1"})).as_deref(),
            Some("S1")
        );
        assert_eq!(
            relay_scope_id_from_source(&json!({"guild_id": "G1"})).as_deref(),
            Some("G1")
        );
        assert!(relay_scope_id_from_source(&json!({"scope_id": "  "})).is_none());
    }

    #[test]
    fn relay_scope_id_dual_writes_canonical_and_legacy_keys() {
        let mut source = json!({"platform": "discord", "chat_id": "C1"});
        assert!(relay_dual_write_scope_id(&mut source, "S1"));
        assert_eq!(source["scope_id"], "S1");
        assert_eq!(source["guild_id"], "S1");
        assert!(!relay_dual_write_scope_id(&mut source, " "));
        let mut non_object = json!(null);
        assert!(!relay_dual_write_scope_id(&mut non_object, "S1"));
    }

    #[test]
    fn terminal_4401_after_handshake_maps_to_disabled_not_retrying() {
        assert_eq!(
            relay_close_disposition(Some(RELAY_UNAUTHORIZED_CLOSE_CODE), true),
            RelayCloseDisposition::Disabled
        );
        assert_eq!(
            relay_platform_state_for_close(Some(RELAY_UNAUTHORIZED_CLOSE_CODE), true),
            "disabled"
        );
        assert_eq!(
            relay_close_disposition(Some(RELAY_UNAUTHORIZED_CLOSE_CODE), false),
            RelayCloseDisposition::Retryable
        );
        assert_eq!(relay_platform_state_for_close(Some(1006), true), "retrying");
    }

    #[test]
    fn relay_policy_url_maps_ws_to_http_management_plane() {
        assert_eq!(
            relay_policy_url("wss://relay.example.test/relay/").as_deref(),
            Some("https://relay.example.test/relay/policy")
        );
        assert_eq!(
            relay_policy_url("ws://127.0.0.1:8080/relay").as_deref(),
            Some("http://127.0.0.1:8080/relay/policy")
        );
        assert_eq!(
            relay_policy_url("ws://localhost:8080/relay").as_deref(),
            Some("http://localhost:8080/relay/policy")
        );
        assert_eq!(
            relay_policy_url("ws://[::1]:8080/relay").as_deref(),
            Some("http://[::1]:8080/relay/policy")
        );
        assert!(relay_policy_url("ws://relay.example.test/relay").is_none());
        assert!(relay_policy_url("http://relay.example.test/relay").is_none());
        assert!(relay_policy_url("ws://10.0.0.5:8080/relay").is_none());
        assert!(relay_policy_url("file:///tmp/relay").is_none());
    }

    #[test]
    fn relay_tls_or_loopback_enforces_transport_security_across_helpers() {
        assert!(require_tls_or_loopback_relay_url("   ").is_err());
        assert!(require_tls_or_loopback_relay_url("not a url").is_err());
        assert!(require_tls_or_loopback_relay_url("mailto:user@example.test").is_err());
        assert!(require_tls_or_loopback_relay_url("ftp://relay.example.test/relay").is_err());
        assert!(
            require_tls_or_loopback_relay_url("ws://relay.example.test/relay")
                .unwrap_err()
                .contains("non-loopback")
        );
        assert!(require_tls_or_loopback_relay_url("http://[2001:db8::1]/relay").is_err());
        assert!(require_tls_or_loopback_relay_url("http://LOCALHOST./relay").is_ok());
        assert!(require_tls_or_loopback_relay_url("http://[::ffff:127.0.0.1]:8080/relay").is_ok());

        assert_eq!(
            relay_dial_url("wss://relay.example.test/ws/").unwrap(),
            "wss://relay.example.test/ws"
        );
        assert_eq!(
            relay_dial_url("ws://127.0.0.1:8080/ws").unwrap(),
            "ws://127.0.0.1:8080/ws"
        );
        assert!(relay_dial_url("https://relay.example.test/ws").is_err());
        assert!(relay_dial_url("ws://relay.example.test/ws").is_err());

        assert_eq!(
            relay_media_base_url("wss://relay.example.test/relay/").unwrap(),
            "https://relay.example.test/relay"
        );
        assert_eq!(
            relay_media_base_url("ws://127.0.0.1:8080/relay").unwrap(),
            "http://127.0.0.1:8080/relay"
        );
        assert!(relay_media_base_url("ws://relay.example.test/relay").is_err());

        assert_eq!(
            validate_relay_dial_redirect_hop("wss://relay.example.test/ws", "/v2/ws").unwrap(),
            "wss://relay.example.test/v2/ws"
        );
        assert_eq!(
            validate_relay_dial_redirect_hop(
                "wss://relay.example.test/ws",
                "wss://edge.example.test/ws"
            )
            .unwrap(),
            "wss://edge.example.test/ws"
        );
        assert_eq!(
            validate_relay_dial_redirect_hop("ws://127.0.0.1:8080/ws", "ws://localhost:8081/ws")
                .unwrap(),
            "ws://localhost:8081/ws"
        );
        assert!(
            validate_relay_dial_redirect_hop("ws://127.0.0.1:8080/ws", "ws://evil.example/ws")
                .unwrap_err()
                .contains("non-loopback")
        );
        assert!(validate_relay_dial_redirect_hop(
            "wss://relay.example.test/ws",
            "ws://127.0.0.1:8080/ws"
        )
        .unwrap_err()
        .contains("downgrade"));
        assert!(validate_relay_dial_redirect_hop(
            "wss://relay.example.test/ws",
            "https://relay.example.test/ws"
        )
        .is_err());
        assert!(validate_relay_dial_redirect_hop("wss://relay.example.test/ws", "  ").is_err());
        assert!(validate_relay_dial_redirect_hop("ws://evil.example/ws", "/v2").is_err());
    }

    #[tokio::test]
    async fn relay_client_credentials_rejects_remote_plaintext_and_ws_token_urls() {
        let remote_http = RelayIdentityProviderConfig {
            token_url: "http://idp.example.test/token".into(),
            client_id: "cid".into(),
            client_secret: "csec".into(),
            scope: String::new(),
        };
        let err = relay_fetch_client_credentials_identity_token(&remote_http)
            .await
            .unwrap_err();
        assert!(
            matches!(err, RelayIdentityTokenError::Request(ref msg) if msg.contains("non-loopback"))
        );

        let ws_url = RelayIdentityProviderConfig {
            token_url: "wss://idp.example.test/token".into(),
            client_id: "cid".into(),
            client_secret: "csec".into(),
            scope: String::new(),
        };
        let err = relay_fetch_client_credentials_identity_token(&ws_url)
            .await
            .unwrap_err();
        assert!(matches!(err, RelayIdentityTokenError::Request(ref msg) if msg.contains("https")));
    }

    #[test]
    fn wake_url_prefers_env_and_trims_trailing_slash() {
        assert_eq!(
            relay_wake_url_from_sources(
                Some(" https://wake.example.test/ "),
                Some("https://config.example.test/")
            )
            .as_deref(),
            Some("https://wake.example.test")
        );
        assert_eq!(
            relay_wake_url_from_sources(Some(" "), Some("https://config.example.test/")).as_deref(),
            Some("https://config.example.test")
        );
        assert!(relay_wake_url_from_sources(Some(" "), Some(" ")).is_none());
    }

    #[test]
    fn relevance_policy_projects_platform_knobs() {
        assert!(relay_relevance_policy(None, Vec::<String>::new(), None).is_none());
        let policy =
            relay_relevance_policy(Some(true), ["chan-a, chan-b", "thread-1"], Some("mentions"))
                .expect("policy");
        assert_eq!(policy.require_address, Some(true));
        assert_eq!(
            policy.free_response_scopes,
            vec![
                "chan-a".to_string(),
                "chan-b".to_string(),
                "thread-1".to_string()
            ]
        );
        assert!(policy.allow_other_bots);
        assert_eq!(
            serde_json::to_value(&policy).unwrap(),
            json!({
                "requireAddress": true,
                "freeResponseScopes": ["chan-a", "chan-b", "thread-1"],
                "allowOtherBots": true
            })
        );
    }

    #[tokio::test]
    async fn relay_identity_token_error_display_and_passthrough_edge_cases() {
        assert!(RelayIdentityTokenError::Request("boom".into())
            .to_string()
            .contains("boom"));
        assert!(RelayIdentityTokenError::MissingAccessToken
            .to_string()
            .contains("no access_token"));
        assert!(relay_passthrough_forward_from_frame(&json!({"type": "other"})).is_none());
        let forward = relay_passthrough_forward_from_frame(&json!({
            "type": "passthrough_forward",
            "forward": {
                "platform": "discord",
                "botId": "b1",
                "method": "POST",
                "path": "/hook",
                "headers": [["bad-pair"], ["x-ok", "1"]],
                "bodyB64": ""
            }
        }))
        .expect("forward");
        assert_eq!(forward.headers, vec![("x-ok".to_string(), "1".to_string())]);

        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let cfg = RelayIdentityProviderConfig {
            token_url: server.uri(),
            client_id: "cid".into(),
            client_secret: "csec".into(),
            scope: String::new(),
        };
        let err = relay_fetch_client_credentials_identity_token(&cfg)
            .await
            .unwrap_err();
        assert!(matches!(err, RelayIdentityTokenError::Request(ref msg) if msg.contains("500")));
    }
}
