/// Renews `provider`'s expired credential in the token store, unless another process already has.
///
/// Holds the lock the agent's own refresh takes across the request, so that a single-use refresh
/// token is sent once. Returns the outcome and the credential the store now holds.
async fn renew_stored_credential(
    provider: &str,
    token_store: &FileTokenStore,
    store_path: &Path,
) -> Result<(AuthVerifyOutcome, Option<OAuthCredential>), AgentError> {
    let lock = token_store.lock().await?;
    let Some(current) = token_store.reload_provider(&lock, provider).await? else {
        return Ok((AuthVerifyOutcome::Missing, None));
    };
    if !current.is_expired(60) && !current.access_token.trim().is_empty() {
        return Ok((AuthVerifyOutcome::Valid, Some(current)));
    }
    if current
        .refresh_token
        .as_deref()
        .is_none_or(|token| token.trim().is_empty())
    {
        return Ok((AuthVerifyOutcome::Expired, Some(current)));
    }
    let renewed = refresh_oauth_store_credential(provider, &current, store_path).await?;
    let saved = token_store
        .compare_and_swap_refresh(lock, provider, Some(&current), renewed)
        .await?;
    let outcome = match saved {
        Some(_) => AuthVerifyOutcome::ValidRefreshed,
        None => AuthVerifyOutcome::Missing,
    };
    Ok((outcome, saved))
}

/// The Anthropic sign-in in the auth store, as stored and as a credential, when it has expired
/// and can be renewed.
async fn expired_anthropic_sign_in(
) -> Result<Option<(serde_json::Value, OAuthCredential)>, AgentError> {
    let status = get_anthropic_oauth_status().await;
    if status.logged_in {
        return Ok(None);
    }
    let Some(state) = read_provider_auth_state("anthropic")? else {
        return Ok(None);
    };
    let refresh_token = state
        .get("refresh_token")
        .or_else(|| state.get("refreshToken"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    if refresh_token.is_none() {
        return Ok(None);
    }
    let credential = OAuthCredential {
        provider: "anthropic".to_string(),
        access_token: status.api_key.unwrap_or_default(),
        refresh_token,
        token_type: "bearer".to_string(),
        scope: None,
        expires_at: parse_unix_millis_utc(status.expires_at_ms),
    };
    Ok(Some((state, credential)))
}

/// Renews an expired Anthropic sign-in in both stores, under the lock
/// [`renew_stored_credential`] takes. `None` when nothing needed renewing or another program
/// changed the sign-in meanwhile: the auth store then holds the answer.
async fn renew_anthropic_sign_in(
    token_store: &FileTokenStore,
    store_path: &Path,
) -> Result<Option<OAuthCredential>, AgentError> {
    if expired_anthropic_sign_in().await?.is_none() {
        return Ok(None);
    }
    let lock = token_store.lock().await?;
    let Some((state, current)) = expired_anthropic_sign_in().await? else {
        return Ok(None);
    };
    let stored = token_store.reload_provider(&lock, "anthropic").await?;
    let renewed = refresh_oauth_store_credential("anthropic", &current, store_path).await?;
    let renewed_state = serde_json::json!({
        "access_token": renewed.access_token,
        "refresh_token": renewed.refresh_token,
        "expires_at_ms": renewed.expires_at.map(|at| at.as_millisecond()),
        "source": "hermes_pkce_refresh",
    });
    let replaced =
        hermes_cli::auth::replace_provider_auth_state("anthropic", &state, renewed_state);
    // The old refresh token is spent, so keep its successor here even if that save failed.
    let saved = token_store
        .compare_and_swap_refresh(lock, "anthropic", stored.as_ref(), renewed)
        .await?;
    Ok(if replaced? { saved } else { None })
}

#[cfg(test)]
#[path = "renewal_tests.rs"]
mod renewal_tests;
