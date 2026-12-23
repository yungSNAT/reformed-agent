use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hermes_core::time::now_plus_secs;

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

/// Leaves `saved` as the only entry, as a program that takes no lock would.
async fn write_without_the_lock(store: &FileTokenStore, saved: Option<OAuthCredential>) {
    let entries = saved
        .into_iter()
        .map(|entry| (entry.provider.clone(), entry))
        .collect();
    let no_lock = tempfile::tempfile().expect("unrelated file");
    store.save(entries, no_lock).await.expect("write store");
}

#[tokio::test]
async fn refresh_keeps_what_another_program_left_during_the_exchange() {
    for left in [
        Some(cred("codex", "newer-login", Some("newer-rt"), 3600)),
        None,
    ] {
        let (dir, store) = temp_store().await;
        store
            .upsert(cred("codex", "old-access", Some("old-refresh"), -10))
            .await
            .expect("seed expired credential");
        let path = dir.path().join("tokens.json");
        let peer = FileTokenStore::open(&path, None).await.expect("open peer");
        let manager = AuthManager::new(store.clone());
        let written = left.clone();
        manager
            .register_refresh_handler(
                "codex",
                Arc::new(move |provider, _refresh| {
                    let (peer, written) = (peer.clone(), written.clone());
                    Box::pin(async move {
                        write_without_the_lock(&peer, written).await;
                        Ok(cred(&provider, "stale-refreshed", Some("stale-rt"), 3600))
                    })
                }),
            )
            .await;

        let returned = manager.get_access_token("codex").await.expect("refresh");
        assert_eq!(returned, left.as_ref().map(|c| c.access_token.clone()));
        assert_eq!(store.get("codex").await, left);
        let reopened = FileTokenStore::open(&path, None).await.expect("reopen");
        assert_eq!(reopened.get("codex").await, left);
    }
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
        let lock = store.lock().await.unwrap();
        let actual = store
            .compare_and_swap_refresh(lock, "test", Some(&expected), replacement.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(actual, saved);
        assert_eq!(store.get("test").await, Some(saved.clone()));
        let lock = store.lock().await.unwrap();
        let reloaded = store.reload_provider(&lock, "test").await.unwrap();
        assert_eq!(reloaded, Some(saved));
    }
}

#[tokio::test]
async fn compare_and_swap_checks_refresh_token() {
    let (_dir, store) = temp_store().await;
    let seed = cred("codex", "same-access", Some("rt-on-disk"), -10);
    let expected_diff_rt = OAuthCredential {
        refresh_token: Some("rt-stale".into()),
        ..seed.clone()
    };
    store.upsert(seed).await.expect("seed");
    let lock = store.lock().await.expect("lock");
    let out = store
        .compare_and_swap_refresh(
            lock,
            "codex",
            Some(&expected_diff_rt),
            cred("codex", "should-not-win", Some("rt-new"), 3600),
        )
        .await
        .expect("cas")
        .expect("kept");
    assert_eq!(out.access_token, "same-access");
    assert_eq!(out.refresh_token.as_deref(), Some("rt-on-disk"));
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
        matches!(err, hermes_core::AgentError::AuthFailed(ref msg) if msg.contains("still expired")),
        "{err:?}"
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
