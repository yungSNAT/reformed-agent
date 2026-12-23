use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hermes_core::time::now_plus_secs;
use tokio::sync::Notify;

use crate::{AuthManager, FileTokenStore, OAuthCredential};

fn cred(provider: &str, access: &str, refresh: Option<&str>, ttl_secs: i64) -> OAuthCredential {
    OAuthCredential {
        provider: provider.to_string(),
        access_token: access.to_string(),
        refresh_token: refresh.map(str::to_string),
        token_type: "Bearer".to_string(),
        scope: None,
        expires_at: Some(now_plus_secs(ttl_secs)),
    }
}

async fn temp_store() -> (tempfile::TempDir, FileTokenStore) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("tokens.json");
    let store = FileTokenStore::open(&path, None).await.expect("open store");
    (dir, store)
}

#[tokio::test]
async fn cancelled_caller_still_publishes_a_committed_save() {
    let (_dir, store) = temp_store().await;
    let reader = store.cache.read().await;
    let writer = store.clone();
    let task = tokio::spawn(async move { writer.upsert(cred("saved", "new", None, 3600)).await });
    // Hold back cache publication until the atomic replacement is visible on disk.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !store.path.try_exists().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("store was not written");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(reader);
    let _lock = crate::lock_store_file(&store.path).await.unwrap();
    assert_eq!(store.list_providers().await, ["saved"]);
    assert_eq!(store.get("saved").await.unwrap().access_token, "new");
}

#[tokio::test]
async fn failed_update_never_publishes_an_unwritten_value() {
    let (dir, store) = temp_store().await;
    store
        .upsert(cred("kept", "first", None, 3600))
        .await
        .unwrap();
    let reader = store.clone();
    let original = dir.path().join("original");
    let result = store
        .update(|candidate| {
            candidate.clear();
            candidate.insert("pending".into(), cred("pending", "second", None, 3600));
            // Force the final atomic replacement to fail after the store was read.
            std::fs::rename(&store.path, &original).unwrap();
            std::fs::create_dir(&store.path).unwrap();
        })
        .await;
    assert!(matches!(result, Err(hermes_core::AgentError::Io(_))));
    assert_eq!(reader.list_providers().await, ["kept"]);
    assert!(reader.get("pending").await.is_none());
    assert_eq!(reader.get("kept").await.unwrap().access_token, "first");
    assert!(original.is_file());
    assert!(store.path.is_dir());
}

#[tokio::test]
async fn refresh_does_not_overwrite_newer_login_saved_during_exchange() {
    let (dir, store_a) = temp_store().await;
    store_a
        .upsert(cred("codex", "old-access", Some("old-refresh"), -10))
        .await
        .expect("seed expired credential");
    let store_b = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("open peer store");

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_tx = Arc::clone(&entered);
    let release_rx = Arc::clone(&release);

    let manager = AuthManager::new(store_a.clone());
    manager
        .register_refresh_handler(
            "codex",
            Arc::new(move |provider, _refresh| {
                let entered_tx = Arc::clone(&entered_tx);
                let release_rx = Arc::clone(&release_rx);
                Box::pin(async move {
                    entered_tx.notify_one();
                    release_rx.notified().await;
                    Ok(cred(&provider, "stale-refreshed", Some("stale-rt"), 3600))
                })
            }),
        )
        .await;

    let refresh_task = tokio::spawn({
        let manager = manager.clone();
        async move { manager.get_access_token("codex").await }
    });

    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .expect("refresh handler must enter");
    store_b
        .upsert(cred("codex", "newer-login", Some("newer-rt"), 3600))
        .await
        .expect("peer saves newer login");
    release.notify_one();

    let returned = refresh_task.await.expect("join").expect("refresh succeeds");
    assert_eq!(returned.as_deref(), Some("newer-login"));
    assert_eq!(
        store_a.get("codex").await.unwrap().access_token,
        "newer-login"
    );
    let reloaded = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("reopen store");
    assert_eq!(
        reloaded.get("codex").await.unwrap().access_token,
        "newer-login"
    );
}

#[tokio::test]
async fn refresh_does_not_resurrect_provider_removed_during_exchange() {
    let (dir, store_a) = temp_store().await;
    store_a
        .upsert(cred("codex", "old-access", Some("old-refresh"), -10))
        .await
        .expect("seed expired credential");
    let store_b = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("open peer store");

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let entered_tx = Arc::clone(&entered);
    let release_rx = Arc::clone(&release);

    let manager = AuthManager::new(store_a.clone());
    manager
        .register_refresh_handler(
            "codex",
            Arc::new(move |provider, _refresh| {
                let entered_tx = Arc::clone(&entered_tx);
                let release_rx = Arc::clone(&release_rx);
                Box::pin(async move {
                    entered_tx.notify_one();
                    release_rx.notified().await;
                    Ok(cred(&provider, "zombie-token", Some("zombie-rt"), 3600))
                })
            }),
        )
        .await;

    let refresh_task = tokio::spawn({
        let manager = manager.clone();
        async move { manager.get_access_token("codex").await }
    });

    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .expect("refresh handler must enter");
    store_b.remove("codex").await.expect("peer disconnects");
    release.notify_one();

    let returned = refresh_task
        .await
        .expect("join")
        .expect("refresh returns none");
    assert_eq!(returned, None);
    assert!(store_a.get("codex").await.is_none());
    let reloaded = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("reopen store");
    assert!(reloaded.get("codex").await.is_none());
}

fn counting_handler(calls: Arc<AtomicUsize>, next_access: &'static str) -> crate::RefreshHandler {
    Arc::new(move |provider, _refresh| {
        calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok(cred(&provider, next_access, Some("rotated-rt"), 3600)) })
    })
}

#[tokio::test]
async fn expired_cache_adopts_fresh_disk_token_without_spending_refresh_token() {
    let (dir, store_a) = temp_store().await;
    store_a
        .upsert(cred("codex", "old-access", Some("old-refresh"), -10))
        .await
        .expect("seed expired");
    let store_b = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("open peer");
    store_b
        .upsert(cred("codex", "peer-fresh", Some("peer-rt"), 3600))
        .await
        .expect("peer refreshes first");

    let calls = Arc::new(AtomicUsize::new(0));
    let manager = AuthManager::new(store_a.clone());
    manager
        .register_refresh_handler(
            "codex",
            counting_handler(Arc::clone(&calls), "fresh-from-handler"),
        )
        .await;

    let token = manager
        .get_access_token("codex")
        .await
        .expect("adopts disk token");
    assert_eq!(token.as_deref(), Some("peer-fresh"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // When disk still holds an expired token, the same handler runs and commits via CAS.
    store_a
        .upsert(cred("codex", "expired-2", Some("rt-2"), -10))
        .await
        .expect("seed expired again");
    let refreshed = manager
        .get_access_token("codex")
        .await
        .expect("refreshes when disk is expired");
    assert_eq!(refreshed.as_deref(), Some("fresh-from-handler"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn expired_cache_returns_none_when_removed_on_disk_before_refresh() {
    let (dir, store_a) = temp_store().await;
    store_a
        .upsert(cred("codex", "old-access", Some("old-refresh"), -10))
        .await
        .expect("seed expired");
    let store_b = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("open peer");
    store_b.remove("codex").await.expect("peer removes");

    let manager = AuthManager::new(store_a.clone());
    let token = manager
        .get_access_token("codex")
        .await
        .expect("handles removal");
    assert_eq!(token, None);
    assert!(store_a.get("codex").await.is_none());
}

#[test]
fn concurrent_expired_refreshes_execute_handler_once() {
    tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(10), concurrent_refreshes())
                .await
                .expect("a lock waiter must leave the blocking worker free for the refresh");
        });
}

async fn concurrent_refreshes() {
    let (dir, store_a) = temp_store().await;
    store_a
        .upsert(cred("codex", "expired-1", Some("single-use-rt"), -10))
        .await
        .expect("seed expired");
    let store_b = FileTokenStore::open(&dir.path().join("tokens.json"), None)
        .await
        .expect("open peer store");

    let calls = Arc::new(AtomicUsize::new(0));
    let make_handler = |calls: Arc<AtomicUsize>| -> crate::RefreshHandler {
        Arc::new(move |provider, _refresh| {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                Ok(cred(
                    &provider,
                    &format!("fresh-{n}"),
                    Some("rt-next"),
                    3600,
                ))
            })
        })
    };

    let mgr_a = AuthManager::new(store_a);
    let mgr_b = AuthManager::new(store_b);
    mgr_a
        .register_refresh_handler("codex", make_handler(Arc::clone(&calls)))
        .await;
    mgr_b
        .register_refresh_handler("codex", make_handler(Arc::clone(&calls)))
        .await;

    let (res_a, res_b) = tokio::join!(
        mgr_a.get_access_token("codex"),
        mgr_b.get_access_token("codex"),
    );
    assert_eq!(res_a.expect("caller a").as_deref(), Some("fresh-1"));
    assert_eq!(res_b.expect("caller b").as_deref(), Some("fresh-1"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn refresh_preserves_concurrent_metadata_changes_with_unchanged_tokens() {
    let (_dir, store) = temp_store().await;
    let expected = cred("test", "current", Some("renew"), -10);
    let replacement = cred("test", "stale", None, 3600);
    for saved in [
        OAuthCredential {
            scope: Some("read".into()),
            ..expected.clone()
        },
        OAuthCredential {
            token_type: "DPoP".into(),
            ..expected.clone()
        },
        OAuthCredential {
            expires_at: None,
            ..expected.clone()
        },
    ] {
        store.upsert(saved.clone()).await.unwrap();
        let actual = store
            .compare_and_swap_refresh("test", &expected, replacement.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(actual, saved);
        assert_eq!(store.get("test").await, Some(saved.clone()));
        assert_eq!(store.reload_provider("test").await.unwrap(), Some(saved));
    }
}

#[tokio::test]
async fn compare_and_swap_checks_refresh_token_and_lock_suffix_varies_by_provider() {
    assert_ne!(
        crate::provider_refresh_lock_suffix("codex"),
        crate::provider_refresh_lock_suffix("anthropic")
    );
    let (_dir, store) = temp_store().await;
    let seed = cred("codex", "same-access", Some("rt-on-disk"), -10);
    let expected_diff_rt = OAuthCredential {
        refresh_token: Some("rt-stale".into()),
        ..seed.clone()
    };
    store.upsert(seed).await.expect("seed");
    let out = store
        .compare_and_swap_refresh(
            "codex",
            &expected_diff_rt,
            cred("codex", "should-not-win", Some("rt-new"), 3600),
        )
        .await
        .expect("cas")
        .expect("kept");
    assert_eq!(out.access_token, "same-access");
    assert_eq!(out.refresh_token.as_deref(), Some("rt-on-disk"));
}

#[tokio::test]
async fn get_access_token_re_refreshes_when_adopted_credential_is_expired() {
    let (_dir, store) = temp_store().await;
    let seed = cred("codex", "old-access", Some("rt-1"), -60);
    store.upsert(seed).await.expect("seed");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_cb = calls.clone();
    let store_cb = store.clone();
    let manager = AuthManager::new(store.clone());
    manager
        .register_refresh_handler(
            "codex",
            Arc::new(move |_provider, rt| {
                let calls_cb = calls_cb.clone();
                let store_cb = store_cb.clone();
                Box::pin(async move {
                    let n = calls_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if n == 0 {
                        assert_eq!(rt, "rt-1");
                        // Another writer saves a different, already-expired credential before CAS.
                        store_cb
                            .upsert(cred("codex", "adopted-expired", Some("rt-2"), -10))
                            .await
                            .expect("concurrent expired write");
                        Ok(cred("codex", "discarded", Some("rt-1-next"), 3600))
                    } else {
                        assert_eq!(rt, "rt-2");
                        Ok(cred("codex", "fresh-after-adopt", Some("rt-3"), 3600))
                    }
                })
            }),
        )
        .await;
    let token = manager.get_access_token("codex").await.expect("refresh ok");
    assert_eq!(token.as_deref(), Some("fresh-after-adopt"));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn get_access_token_does_not_retry_when_handler_returns_expired_token() {
    let (_dir, store) = temp_store().await;
    store
        .upsert(cred("codex", "old-access", Some("rt-1"), -60))
        .await
        .expect("seed");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_cb = calls.clone();
    let manager = AuthManager::new(store.clone());
    manager
        .register_refresh_handler(
            "codex",
            Arc::new(move |_provider, rt| {
                let calls_cb = calls_cb.clone();
                Box::pin(async move {
                    calls_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(rt, "rt-1");
                    Ok(cred("codex", "still-expired", Some("rt-2"), -10))
                })
            }),
        )
        .await;
    let err = manager
        .get_access_token("codex")
        .await
        .expect_err("expired refresh result must fail");
    assert!(
        matches!(err, hermes_core::AgentError::AuthFailed(ref msg) if msg.contains("already expired")),
        "{err:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn get_access_token_errors_when_adopted_credentials_remain_expired() {
    let (_dir, store) = temp_store().await;
    store
        .upsert(cred("codex", "old-access", Some("rt-1"), -60))
        .await
        .expect("seed");
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_cb = calls.clone();
    let store_cb = store.clone();
    let manager = AuthManager::new(store.clone());
    manager
        .register_refresh_handler(
            "codex",
            Arc::new(move |_provider, _rt| {
                let calls_cb = calls_cb.clone();
                let store_cb = store_cb.clone();
                Box::pin(async move {
                    let n = calls_cb.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    store_cb
                        .upsert(cred(
                            "codex",
                            &format!("adopted-expired-{n}"),
                            Some(&format!("rt-next-{n}")),
                            -10,
                        ))
                        .await
                        .expect("concurrent expired write");
                    Ok(cred("codex", "discarded", Some("rt-discarded"), 3600))
                })
            }),
        )
        .await;
    let err = manager
        .get_access_token("codex")
        .await
        .expect_err("exhausted refresh loop must fail");
    assert!(
        matches!(err, hermes_core::AgentError::AuthFailed(ref msg) if msg.contains("remained expired")),
        "{err:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}
