// Each test runs in an isolated child, which owns its environment and its HERMES_HOME.

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const PAST: i64 = -3600;

fn isolated(test: &str) -> bool {
    let (_, module) = module_path!().split_once("::").expect("test module path");
    crate::isolated_test_profile::enter(&format!("{module}::{test}"))
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("HERMES_HOME").expect("isolated HERMES_HOME"))
}

fn store_path() -> PathBuf {
    home_dir().join("auth").join("tokens.json")
}

async fn open_store() -> FileTokenStore {
    FileTokenStore::new(store_path()).await.expect("open store")
}

fn credential(provider: &str, name: &str, ttl_secs: i64) -> OAuthCredential {
    OAuthCredential {
        provider: provider.to_string(),
        access_token: format!("{name}-access"),
        refresh_token: Some(format!("{name}-refresh")),
        token_type: "bearer".to_string(),
        scope: None,
        expires_at: Some(hermes_core::time::now_plus_secs(ttl_secs)),
    }
}

fn save_anthropic_state(name: &str, ttl_secs: i64) {
    let state = serde_json::json!({
        "access_token": format!("{name}-access"),
        "refresh_token": format!("{name}-refresh"),
        "expires_at_ms": hermes_core::time::now_plus_secs(ttl_secs).as_millisecond(),
    });
    save_provider_auth_state("anthropic", state).expect("save sign-in");
}

/// Whether another process would have to wait for the lock the agent's refresh takes.
fn agent_would_wait() -> bool {
    let store = std::fs::canonicalize(store_path()).expect("store exists");
    let mut lock = store.into_os_string();
    lock.push(".lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock)
        .expect("lock file exists");
    matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock))
}

/// Runs `during` whilst each refresh request is in flight, then answers it with a new token pair.
async fn token_endpoint(during: impl Fn() + Send + Sync + 'static) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(move |_: &Request| {
            during();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "renewed-access",
                "refresh_token": "renewed-refresh",
                "expires_in": 3600,
            }))
        })
        .mount(&server)
        .await;
    std::env::set_var("HERMES_OPENAI_OAUTH_TOKEN_URL", server.uri());
    std::env::set_var("HERMES_ANTHROPIC_OAUTH_TOKEN_URL", server.uri());
    server
}

async fn requests(server: &MockServer) -> usize {
    server.received_requests().await.expect("recorded").len()
}

async fn verify(provider: &str, store: &FileTokenStore) -> &'static str {
    let manager = AuthManager::new(store.clone());
    verify_single_oauth_provider(provider, store, &manager, &store_path())
        .await
        .expect("verify")
        .outcome
        .as_str()
}

#[tokio::test]
async fn two_verifies_at_once_send_one_refresh_request() {
    if !isolated("two_verifies_at_once_send_one_refresh_request") {
        return;
    }
    save_anthropic_state("old", PAST);
    for provider in ["openai", "anthropic"] {
        let first = open_store().await;
        first
            .upsert(credential(provider, "old", PAST))
            .await
            .expect("seed expired credential");
        let second = open_store().await;
        let held = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&held);
        let server = token_endpoint(move || seen.store(agent_would_wait(), Ordering::SeqCst)).await;

        let (a, b) = tokio::join!(verify(provider, &first), verify(provider, &second));
        let mut outcomes = [a, b];
        outcomes.sort_unstable();
        assert_eq!(outcomes, ["valid", "valid_refreshed"], "{provider}");
        assert_eq!(requests(&server).await, 1, "{provider}");
        assert!(held.load(Ordering::SeqCst), "{provider}");
        let saved = open_store().await.get(provider).await.expect("kept");
        assert_eq!(saved.refresh_token.as_deref(), Some("renewed-refresh"));
    }
    let state = read_provider_auth_state("anthropic").unwrap().unwrap();
    assert_eq!(state["refresh_token"], "renewed-refresh");
}

#[tokio::test]
async fn verify_keeps_a_sign_in_saved_during_the_request() {
    if !isolated("verify_keeps_a_sign_in_saved_during_the_request") {
        return;
    }
    let store = open_store().await;
    let newer = credential("openai", "newer", 3600);
    store.upsert(newer.clone()).await.expect("seal newer");
    let newer_file = std::fs::read(store_path()).expect("read sealed store");
    store
        .upsert(credential("openai", "old", PAST))
        .await
        .expect("seed expired credential");
    save_anthropic_state("old", PAST);
    // Neither write waits for the token store lock.
    let server = token_endpoint(move || {
        std::fs::write(store_path(), &newer_file).expect("replace store");
        save_anthropic_state("newer", 3600);
    })
    .await;

    assert_eq!(verify("openai", &store).await, "valid_refreshed");
    assert_eq!(open_store().await.get("openai").await, Some(newer));

    save_anthropic_state("old", PAST);
    assert_eq!(verify("anthropic", &store).await, "valid");
    let state = read_provider_auth_state("anthropic").unwrap().unwrap();
    assert_eq!(state["refresh_token"], "newer-refresh");
    assert_eq!(requests(&server).await, 2);
}

#[tokio::test]
async fn importing_a_session_keeps_one_another_process_has_renewed() {
    if !isolated("importing_a_session_keeps_one_another_process_has_renewed") {
        return;
    }
    let session = home_dir().join("session.json");
    let tokens = serde_json::json!({
        "tokens": {"access_token": "old-access", "refresh_token": "old-refresh"}
    });
    std::fs::write(&session, tokens.to_string()).expect("write session");
    std::env::set_var("HERMES_OPENAI_OAUTH_FILE", &session);
    let opened_first = open_store().await;
    let renewed = credential("openai", "renewed", 3600);
    open_store()
        .await
        .upsert(renewed.clone())
        .await
        .expect("save renewed credential");

    let found = ensure_openai_oauth_credential("openai", &opened_first)
        .await
        .expect("import");
    assert_eq!(found, Some(renewed.clone()));
    assert_eq!(open_store().await.get("openai").await, Some(renewed));
}

#[tokio::test(start_paused = true)]
async fn a_token_endpoint_that_never_answers_is_given_up_on() {
    if !isolated("a_token_endpoint_that_never_answers_is_given_up_on") {
        return;
    }
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = silent.local_addr().expect("address");
    std::env::set_var("HERMES_OPENAI_OAUTH_TOKEN_URL", format!("http://{address}"));
    let expired = credential("openai", "old", PAST);
    let path = store_path();
    // The clock is paused, so it moves to the next timer as soon as nothing else can run.
    let refused = tokio::time::timeout(
        std::time::Duration::from_secs(3600),
        refresh_oauth_store_credential("openai", &expired, &path),
    )
    .await
    .expect("the refresh must stop waiting");
    assert!(matches!(refused, Err(AgentError::Timeout(_))));
}
