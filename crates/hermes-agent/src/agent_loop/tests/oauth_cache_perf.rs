// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde_json::json;
use wiremock::matchers::{body_string_contains, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::oauth_store_cache::{
    cache_contains, fill_cache_to_capacity_for_test, is_store_fresh_or_missing, record_freshness,
    snapshot_from_path_and_text,
};
use super::turn_io_perf_tests::{base_run_config, noop_registry, MultiTurnProvider};
use super::{AgentLoop, OAuthStoreCredential, RuntimeProviderConfig, UNSAVED_OAUTH_CREDENTIALS};

static OAUTH_CACHE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn runtime_token(prefix: &str, seed: u32) -> String {
    format!("{prefix}-{seed:08}-{}", "a".repeat(8))
}

async fn create_store_fixture() -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().expect("tempdir");
    let auth_dir = home.path().join("auth");
    tokio::fs::create_dir_all(&auth_dir)
        .await
        .expect("auth dir");
    let store_path = auth_dir.join("tokens.json");
    (home, store_path)
}

fn plain_agent(home: &Path) -> AgentLoop {
    AgentLoop::new(
        base_run_config(home, false),
        noop_registry(),
        Arc::new(MultiTurnProvider::new(0)),
    )
}

async fn write_store_json(
    path: &Path,
    access: &str,
    refresh: Option<&str>,
    expires: &str,
    with_bom: bool,
) {
    let payload = json!({
        "anthropic": {
            "provider": "anthropic",
            "access_token": access,
            "refresh_token": refresh,
            "token_type": "Bearer",
            "expires_at": expires
        }
    })
    .to_string();
    let bytes = if with_bom {
        let mut out = vec![0xEF, 0xBB, 0xBF];
        out.extend_from_slice(payload.as_bytes());
        out
    } else {
        payload.into_bytes()
    };
    tokio::fs::write(path, bytes)
        .await
        .expect("write tokens.json");
}

fn backdate_mtime(path: &Path, secs: u64) {
    let old = SystemTime::now() - Duration::from_secs(secs);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(old)
        .expect("set_modified");
}

#[tokio::test]
async fn oauth_cache_validates_racy_same_tick_writes() {
    let _guard = OAUTH_CACHE_TEST_LOCK.lock().await;
    let (home, store_path) = create_store_fixture().await;
    let access_a = runtime_token("val-a", 1);
    let refresh_a = runtime_token("ref-a", 1);
    write_store_json(
        &store_path,
        &access_a,
        Some(&refresh_a),
        "2099-01-01T00:00:00Z",
        true,
    )
    .await;

    let agent = plain_agent(home.path());
    agent.refresh_oauth_store_tokens_if_needed().await;
    assert!(cache_contains(&store_path));
    assert!(is_store_fresh_or_missing(store_path.clone()).await);
    agent.refresh_oauth_store_tokens_if_needed().await;

    let access_b = runtime_token("val-b", 1);
    assert_eq!(access_a.len(), access_b.len());
    write_store_json(
        &store_path,
        &access_b,
        Some(&refresh_a),
        "2099-01-01T00:00:00Z",
        true,
    )
    .await;
    assert!(!is_store_fresh_or_missing(store_path.clone()).await);
    let refresher = agent.oauth_refresher();
    refresher.refresh_oauth_store_tokens_if_needed().await;
    assert!(is_store_fresh_or_missing(store_path).await);
    refresher.refresh_oauth_store_tokens_if_needed().await;
}

#[tokio::test]
async fn oauth_cache_uses_metadata_only_path_once_mtime_is_settled() {
    let _guard = OAUTH_CACHE_TEST_LOCK.lock().await;
    let (home, store_path) = create_store_fixture().await;
    write_store_json(
        &store_path,
        &runtime_token("settled", 1),
        Some(&runtime_token("sref", 1)),
        "2099-01-01T00:00:00Z",
        false,
    )
    .await;
    let agent = plain_agent(home.path());
    agent.refresh_oauth_store_tokens_if_needed().await;
    backdate_mtime(&store_path, 10);
    assert!(!is_store_fresh_or_missing(store_path.clone()).await);
    agent.refresh_oauth_store_tokens_if_needed().await;
    assert!(is_store_fresh_or_missing(store_path).await);
}

#[tokio::test]
async fn oauth_cache_handles_capacity_eviction_missing_corrupt_and_blocked_lock() {
    let _guard = OAUTH_CACHE_TEST_LOCK.lock().await;
    let (home, store_path) = create_store_fixture().await;
    let agent = plain_agent(home.path());

    tokio::fs::write(&store_path, "{broken")
        .await
        .expect("corrupt store");
    agent.refresh_oauth_store_tokens_if_needed().await;
    assert!(!cache_contains(&store_path));

    let access = runtime_token("evict-a", 1);
    write_store_json(&store_path, &access, None, "2099-01-01T00:00:00Z", false).await;
    fill_cache_to_capacity_for_test(home.path());
    agent.refresh_oauth_store_tokens_if_needed().await;
    assert!(cache_contains(&store_path));

    tokio::fs::remove_file(&store_path)
        .await
        .expect("remove store");
    assert!(is_store_fresh_or_missing(store_path.clone()).await);
    assert!(!cache_contains(&store_path));

    write_store_json(&store_path, &access, None, "2099-01-01T00:00:00Z", false).await;
    let lock_path = home.path().join("auth").join("tokens.json.lock");
    let _ = tokio::fs::remove_file(&lock_path).await;
    tokio::fs::create_dir_all(&lock_path)
        .await
        .expect("block lock");
    agent.refresh_oauth_store_tokens_if_needed().await;
    assert!(!cache_contains(&store_path));
}

#[tokio::test]
async fn oauth_cache_refreshes_expired_token_and_recaches_successor() {
    let _guard = OAUTH_CACHE_TEST_LOCK.lock().await;
    let (home, store_path) = create_store_fixture().await;
    let old_access = runtime_token("exp-old", 2);
    let old_refresh = runtime_token("exp-ref", 2);
    let new_access = runtime_token("exp-new", 3);
    let new_refresh = runtime_token("exp-nref", 3);

    let server = MockServer::builder().start().await;
    Mock::given(method("POST"))
        .and(body_string_contains(format!("refresh_token={old_refresh}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": new_access,
            "refresh_token": new_refresh,
            "token_type": "Bearer",
            "expires_in": 3600
        })))
        .mount(&server)
        .await;

    let mut cfg = base_run_config(home.path(), false);
    cfg.runtime_providers.insert(
        "anthropic".into(),
        RuntimeProviderConfig {
            oauth_token_url: Some(format!("{}/v1/oauth/token", server.uri())),
            oauth_client_id: Some("test-client".into()),
            ..RuntimeProviderConfig::default()
        },
    );
    let agent = AgentLoop::new(cfg, noop_registry(), Arc::new(MultiTurnProvider::new(0)));
    write_store_json(
        &store_path,
        &old_access,
        Some(&old_refresh),
        "2000-01-01T00:00:00Z",
        false,
    )
    .await;
    agent.refresh_oauth_store_tokens_if_needed().await;
    assert_eq!(
        agent.resolve_oauth_store_api_key("anthropic").as_deref(),
        Some(new_access.as_str())
    );
    assert!(is_store_fresh_or_missing(store_path).await);
}

#[tokio::test]
async fn oauth_cache_skips_expired_unrefreshable_store() {
    let _guard = OAUTH_CACHE_TEST_LOCK.lock().await;
    let (home, store) = create_store_fixture().await;
    let raw = json!({
        "qwen-oauth": {
            "provider": "qwen-oauth",
            "access_token": runtime_token("qw-old", 4),
            "refresh_token": runtime_token("qw-ref", 4),
            "expires_at": "2000-01-01T00:00:00Z"
        }
    })
    .to_string();
    tokio::fs::write(&store, &raw).await.expect("write expired");
    plain_agent(home.path())
        .refresh_oauth_store_tokens_if_needed()
        .await;
    assert!(!cache_contains(&store));
}

#[tokio::test]
async fn oauth_cache_skips_unsaved_and_expiring_entries() {
    let _guard = OAUTH_CACHE_TEST_LOCK.lock().await;
    let (_home, store) = create_store_fixture().await;
    let raw = "{}".to_string();
    tokio::fs::write(&store, &raw).await.expect("write store");
    let canon = tokio::fs::canonicalize(&store).await.expect("canon");
    let mut cred = OAuthStoreCredential {
        provider: Some("anthropic".into()),
        access_token: runtime_token("unsaved", 5),
        refresh_token: Some(runtime_token("unsaved-r", 5)),
        token_type: Some("Bearer".into()),
        scope: None,
        expires_at: Some(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(3600)),
    };
    let snap = snapshot_from_path_and_text(&canon, &raw).expect("snap");
    record_freshness(&store, &canon, snap.clone(), &HashMap::new());
    UNSAVED_OAUTH_CREDENTIALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(
            (canon.clone(), "anthropic".into()),
            (cred.clone(), cred.clone()),
        );
    assert!(!is_store_fresh_or_missing(store.clone()).await);
    record_freshness(&store, &canon, snap.clone(), &HashMap::new());
    UNSAVED_OAUTH_CREDENTIALS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&(canon.clone(), "anthropic".into()));

    cred.expires_at = Some(jiff::Timestamp::now() + jiff::SignedDuration::from_millis(25));
    let mut expiring = HashMap::new();
    expiring.insert("anthropic".to_string(), cred);
    record_freshness(&store, &canon, snap, &expiring);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(!is_store_fresh_or_missing(store).await);
}
