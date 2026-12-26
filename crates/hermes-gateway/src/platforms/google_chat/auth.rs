// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Verification of the bearer token that Google sends with each inbound event.
//!
//! Google documents 2 token types for Chat apps. With an endpoint URL as the audience,
//! the token is an `OpenID` Connect ID token issued by Google for a named service account.
//! With a project number as the audience, Chat's own service account issues and signs it.
//! Authenticated Cloud Pub/Sub push subscriptions use the first type.

use std::time::Duration;

use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::Mutex;
use tokio::time::Instant;

use hermes_core::errors::GatewayError;

use crate::adapter::{
    BasePlatformAdapter, DEFAULT_PROBE_CONNECT_TIMEOUT, DEFAULT_PROBE_REQUEST_TIMEOUT,
};
use crate::relay::http_guard::{read_bounded_json, SMALL_HTTP_BODY_MAX_BYTES};

/// Service account that signs events for Chat apps that are not Workspace add-ons.
const CHAT_SERVICE_ACCOUNT: &str = "chat@system.gserviceaccount.com";
const CHAT_KEYS_URL: &str =
    "https://www.googleapis.com/service_accounts/v1/jwk/chat@system.gserviceaccount.com";
const GOOGLE_ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];
const GOOGLE_KEYS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
/// Longest time that fetched keys are trusted.
const KEYS_LIFETIME: Duration = Duration::from_secs(3600);
/// Shortest time between key requests, so that made-up key IDs cannot cause a flood of them.
const KEYS_FETCH_INTERVAL: Duration = Duration::from_secs(60);
/// The same limit after a failed request, short so that genuine events are soon accepted again.
const KEYS_RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct SenderClaims {
    #[serde(default)]
    email: String,
    #[serde(default)]
    email_verified: bool,
}

#[derive(Default)]
struct KeyCache {
    keys: Option<(JwkSet, Instant)>,
    next_fetch: Option<Instant>,
}

impl KeyCache {
    fn find(&self, key_id: &str) -> Option<DecodingKey> {
        let (keys, fetched_at) = self.keys.as_ref()?;
        if fetched_at.elapsed() >= KEYS_LIFETIME {
            return None;
        }
        DecodingKey::from_jwk(keys.find(key_id)?).ok()
    }
}

/// Checks tokens against Google's published keys and the configured audience.
pub(super) struct TokenVerifier {
    validation: Validation,
    /// Account that an ID token must name. Project number tokens carry none.
    service_account: Option<String>,
    keys_url: String,
    client: Client,
    cache: Mutex<KeyCache>,
}

impl TokenVerifier {
    pub(super) fn new(
        base: &BasePlatformAdapter,
        audience: &str,
        service_account: Option<&str>,
    ) -> Result<Self, GatewayError> {
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&[audience]);
        validation.set_required_spec_claims(&["exp", "aud", "iss"]);
        let is_project_number = audience.bytes().all(|b| b.is_ascii_digit());
        let (service_account, keys_url) = if is_project_number {
            validation.set_issuer(&[CHAT_SERVICE_ACCOUNT]);
            (None, CHAT_KEYS_URL)
        } else {
            validation.set_issuer(&GOOGLE_ISSUERS);
            let account = service_account.unwrap_or(CHAT_SERVICE_ACCOUNT);
            (Some(account.to_owned()), GOOGLE_KEYS_URL)
        };
        let client = base.build_probe_client_for_url(
            keys_url,
            DEFAULT_PROBE_CONNECT_TIMEOUT,
            DEFAULT_PROBE_REQUEST_TIMEOUT,
        )?;
        Ok(Self {
            validation,
            service_account,
            keys_url: keys_url.to_owned(),
            client,
            cache: Mutex::default(),
        })
    }

    /// Accept only a current token that Google signed for the configured audience.
    pub(super) async fn verify(&self, authorization: Option<&str>) -> Result<(), GatewayError> {
        let token = authorization
            .and_then(|value| value.trim().split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim())
            .ok_or_else(|| rejected("no bearer token"))?;
        let header = decode_header(token).map_err(|_| rejected("malformed token"))?;
        // Check this before asking for keys. `decode` checks it again.
        if header.alg != Algorithm::RS256 {
            return Err(rejected("the token is not signed with RS256"));
        }
        let key_id = header
            .kid
            .ok_or_else(|| rejected("the token has no key ID"))?;
        let key = self.key(&key_id).await?;
        let claims = decode::<SenderClaims>(token, &key, &self.validation)
            .map_err(|_| rejected("wrong signature, issuer, audience or expiry"))?
            .claims;
        match &self.service_account {
            Some(account) if !claims.email_verified || claims.email != *account => {
                Err(rejected("unexpected service account"))
            }
            _ => Ok(()),
        }
    }

    async fn key(&self, key_id: &str) -> Result<DecodingKey, GatewayError> {
        let mut cache = self.cache.lock().await;
        if let Some(key) = cache.find(key_id) {
            return Ok(key);
        }
        let now = Instant::now();
        if cache
            .next_fetch
            .is_none_or(|at| at.saturating_duration_since(now).is_zero())
        {
            cache.next_fetch = Some(now + KEYS_RETRY_INTERVAL);
            let keys = self.fetch_keys().await?;
            let fetched_at = Instant::now();
            cache.next_fetch = Some(fetched_at + KEYS_FETCH_INTERVAL);
            cache.keys = Some((keys, fetched_at));
        }
        cache
            .find(key_id)
            .ok_or_else(|| rejected("unknown signing key"))
    }

    async fn fetch_keys(&self) -> Result<JwkSet, GatewayError> {
        let unavailable = || rejected("Google's signing keys are unavailable");
        let response = self
            .client
            .get(&self.keys_url)
            .send()
            .await
            .map_err(|_| unavailable())?;
        // The client does not follow redirects, so one ends here too.
        if !response.status().is_success() {
            return Err(unavailable());
        }
        read_bounded_json(response, SMALL_HTTP_BODY_MAX_BYTES)
            .await
            .map_err(|_| unavailable())
    }
}

/// Build the refusal without quoting the token or its claims.
pub(super) fn rejected(reason: &str) -> GatewayError {
    GatewayError::Auth(format!("Google Chat event refused: {reason}"))
}

#[cfg(test)]
#[path = "auth_tests.rs"]
pub(super) mod tests;
