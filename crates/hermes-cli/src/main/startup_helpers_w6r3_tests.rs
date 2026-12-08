use super::*;
use hermes_cli::auth::{CodexAuthState, CodexTokens};

fn device_code_state(expires_in: Option<i64>) -> CodexAuthState {
    CodexAuthState {
        tokens: CodexTokens {
            access_token: "fixture-access".to_string(),
            refresh_token: Some("fixture-refresh".to_string()),
            expires_in,
        },
        base_url: "https://fixture.invalid".to_string(),
        last_refresh: "fixture-time".to_string(),
        auth_mode: None,
        source: None,
    }
}

#[tokio::test]
async fn fresh_openai_login_saves_the_device_code_tokens_as_the_provider_credential() {
    let dir = tempfile::tempdir().expect("vault directory");
    let store = FileTokenStore::new(dir.path().join("fixture-store.json"))
        .await
        .expect("open vault");
    let manager = AuthManager::new(store.clone());
    let auth_path = Path::new("fixture-auth.json");

    let earliest = hermes_core::time::now_plus_secs(3600);
    save_fresh_openai_login(
        &manager,
        "openai-codex",
        "OpenAI Codex",
        device_code_state(Some(3600)),
        auth_path,
    )
    .await
    .expect("save the Codex login");
    let latest = hermes_core::time::now_plus_secs(3600);
    let saved = store
        .get("openai-codex")
        .await
        .expect("the Codex credential is saved");
    assert_eq!(saved.provider, "openai-codex");
    assert!(saved.access_token == "fixture-access");
    assert!(saved.refresh_token.as_deref() == Some("fixture-refresh"));
    assert_eq!(saved.token_type, "bearer");
    assert_eq!(saved.scope, None);
    let expires_at = saved
        .expires_at
        .expect("a positive lifetime sets an expiry");
    assert!(earliest <= expires_at && expires_at <= latest);

    for expires_in in [None, Some(0)] {
        save_fresh_openai_login(
            &manager,
            "openai",
            "OpenAI",
            device_code_state(expires_in),
            auth_path,
        )
        .await
        .expect("save the OpenAI login");
        let saved = store
            .get("openai")
            .await
            .expect("the OpenAI credential is saved");
        assert_eq!(saved.provider, "openai");
        assert_eq!(saved.expires_at, None, "lifetime {expires_in:?}");
    }
    assert!(store.get("openai-codex").await.is_some());
}
