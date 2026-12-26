// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::super::*;
use super::graph_http_client;
use super::retry::is_token_fresh;

impl MicrosoftGraphTokenProvider {
    pub fn from_env() -> TeamsPipelineResult<Self> {
        let config = MicrosoftGraphAuthConfig {
            direct_access_token: env_nonempty("MSGRAPH_ACCESS_TOKEN")
                .or_else(|| env_nonempty("TEAMS_GRAPH_ACCESS_TOKEN")),
            tenant_id: env_nonempty("MSGRAPH_TENANT_ID"),
            client_id: env_nonempty("MSGRAPH_CLIENT_ID"),
            client_secret: env_nonempty("MSGRAPH_CLIENT_SECRET"),
            scope: env_nonempty("MSGRAPH_SCOPE")
                .unwrap_or_else(|| "https://graph.microsoft.com/.default".into()),
            authority_url: env_nonempty("MSGRAPH_AUTHORITY_URL")
                .unwrap_or_else(|| "https://login.microsoftonline.com".into()),
        };
        if config.direct_access_token.is_none()
            && (config.tenant_id.is_none()
                || config.client_id.is_none()
                || config.client_secret.is_none())
        {
            return Err(TeamsPipelineError::Config(
                "Microsoft Graph is not configured. Set MSGRAPH_TENANT_ID, MSGRAPH_CLIENT_ID, and MSGRAPH_CLIENT_SECRET.".into(),
            ));
        }
        Ok(Self {
            client: graph_http_client(),
            config,
            cache: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    pub fn inspect_token_health(&self) -> Value {
        json!({
            "configured": self.config.direct_access_token.is_some()
                || (self.config.tenant_id.is_some()
                    && self.config.client_id.is_some()
                    && self.config.client_secret.is_some()),
            "direct_access_token": self.config.direct_access_token.is_some(),
            "tenant_id": self.config.tenant_id.is_some(),
            "client_id": self.config.client_id.is_some(),
            "client_secret": self.config.client_secret.is_some(),
            "scope": self.config.scope,
            "authority_url": self.config.authority_url,
        })
    }

    pub async fn clear_cache(&self) {
        *self.cache.lock().await = None;
    }

    /// Evicts the cached token only when it still matches `expected_token`, so
    /// concurrent `401` retries do not wipe a newer token refreshed by another
    /// in-flight request.
    pub(super) async fn clear_cache_if_matches(&self, expected_token: &str) {
        let mut guard = self.cache.lock().await;
        if guard
            .as_ref()
            .is_some_and(|cached| cached.access_token == expected_token)
        {
            *guard = None;
        }
    }

    pub(super) fn can_refresh(&self) -> bool {
        self.config.direct_access_token.is_none()
    }

    pub async fn get_access_token(&self, force_refresh: bool) -> TeamsPipelineResult<String> {
        if let Some(token) = &self.config.direct_access_token {
            return Ok(token.clone());
        }
        if !force_refresh {
            if let Some(cached) = self.cache.lock().await.clone() {
                if is_token_fresh(cached.expires_at, Timestamp::now()) {
                    return Ok(cached.access_token);
                }
            }
        }
        let cached = self.fetch_fresh_access_token().await?;
        let access_token = cached.access_token.clone();
        *self.cache.lock().await = Some(cached);
        Ok(access_token)
    }

    async fn fetch_fresh_access_token(&self) -> TeamsPipelineResult<CachedGraphToken> {
        let tenant =
            self.config.tenant_id.as_deref().ok_or_else(|| {
                TeamsPipelineError::Config("MSGRAPH_TENANT_ID is missing.".into())
            })?;
        let token_url = format!(
            "{}/{}/oauth2/v2.0/token",
            self.config.authority_url.trim_end_matches('/'),
            path_percent_encode(tenant)
        );
        let response = self
            .client
            .post(token_url)
            .form(&[
                ("client_id", self.config.client_id.as_deref().unwrap_or("")),
                (
                    "client_secret",
                    self.config.client_secret.as_deref().unwrap_or(""),
                ),
                ("scope", self.config.scope.as_str()),
                ("grant_type", "client_credentials"),
            ])
            .send()
            .await
            .map_err(|e| TeamsPipelineError::Config(format!("Graph token request failed: {e}")))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(TeamsPipelineError::Config(format!(
                "Graph token request failed with HTTP {status}: {text}"
            )));
        }
        parse_token_response(&text)
    }
}

fn parse_token_response(text: &str) -> TeamsPipelineResult<CachedGraphToken> {
    let payload: Value = serde_json::from_str(text)?;
    let access_token = payload
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            TeamsPipelineError::Config("Graph token response omitted access_token.".into())
        })?
        .to_string();
    let expires_in = payload
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600)
        .max(0);
    let expires_at = checked_plus_secs(Timestamp::now(), expires_in).ok_or_else(|| {
        TeamsPipelineError::Config(format!(
            "Graph token response expires_in {expires_in} is out of range."
        ))
    })?;
    Ok(CachedGraphToken {
        access_token,
        expires_at,
    })
}
