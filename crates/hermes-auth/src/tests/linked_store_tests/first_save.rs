// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[tokio::test]
async fn a_changed_vault_key_blocks_first_save_until_the_store_is_reopened() {
    let dir = tempdir().unwrap();
    let real = dir.path().join("tokens.json");
    let link = dir.path().join("profile.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    let vault = Arc::new(FakeVault::default());
    let store = FileTokenStore::open(&link, Some(vault.clone()))
        .await
        .unwrap();
    let entry = store_key::entry_name(&real);
    vault.put(&entry, &b64(&key(3)));

    assert!(store
        .upsert(sample_credential("stale", "fixture"))
        .await
        .is_err());
    assert!(!tokio::fs::try_exists(&real).await.unwrap());
    assert_eq!(vault.value(&entry), Some(b64(&key(3))));
    for content in ["", " \n", "{}"] {
        tokio::fs::write(&real, content).await.unwrap();
        assert!(store
            .upsert(sample_credential("stale", "fixture"))
            .await
            .is_err());
        assert_eq!(tokio::fs::read_to_string(&real).await.unwrap(), content);
    }
    let reopened = FileTokenStore::open(&link, Some(vault)).await.unwrap();
    reopened
        .upsert(sample_credential("saved", "fixture"))
        .await
        .unwrap();
    assert!(opens(&real, &key(3)));
}

async fn pause_first_save(
    store: FileTokenStore,
    vault: &FakeVault,
) -> tokio::task::JoinHandle<Result<(), AgentError>> {
    use std::sync::atomic::Ordering;

    let before = vault.gets.load(Ordering::SeqCst);
    vault.hold.store(true, Ordering::SeqCst);
    let save =
        tokio::spawn(async move { store.upsert(sample_credential("stale", "fixture")).await });
    let paused = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while vault.gets.load(Ordering::SeqCst) == before {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await;
    if paused.is_err() {
        vault.hold.store(false, Ordering::SeqCst);
    }
    paused.unwrap();
    save
}

#[tokio::test]
async fn a_first_save_rechecks_the_directory_after_the_vault_returns() {
    let dir = tempdir().unwrap();
    let active = dir.path().join("active");
    let moved = dir.path().join("moved");
    tokio::fs::create_dir(&active).await.unwrap();
    let link = dir.path().join("profile.json");
    tokio::fs::symlink(active.join("tokens.json"), &link)
        .await
        .unwrap();
    let vault = Arc::new(FakeVault::default());
    let store = FileTokenStore::open(&link, Some(vault.clone()))
        .await
        .unwrap();
    let save = pause_first_save(store, &vault).await;
    let changed = async {
        tokio::fs::rename(&active, &moved).await?;
        tokio::fs::create_dir(&active).await
    }
    .await;
    vault.hold.store(false, std::sync::atomic::Ordering::SeqCst);
    changed.unwrap();
    assert!(save.await.unwrap().is_err());
    assert!(tokio::fs::read_dir(&active)
        .await
        .unwrap()
        .next_entry()
        .await
        .unwrap()
        .is_none());
    assert!(!tokio::fs::try_exists(&moved.join("tokens.json"))
        .await
        .unwrap());
}

#[tokio::test]
async fn a_first_save_preserves_a_replacement_during_the_vault_lookup() {
    for initial in ["", " \n", "{}"] {
        let dir = tempdir().unwrap();
        let real = dir.path().join("tokens.json");
        let link = dir.path().join("profile.json");
        tokio::fs::symlink(&real, &link).await.unwrap();
        let vault = Arc::new(FakeVault::default());
        let store = FileTokenStore::open(&link, Some(vault.clone()))
            .await
            .unwrap();
        tokio::fs::write(&real, initial).await.unwrap();
        let other = sealed_store(&dir.path().join("other"), &key(7));
        let replacement = tokio::fs::read(other).await.unwrap();
        let save = pause_first_save(store.clone(), &vault).await;
        let changed = tokio::fs::write(&real, &replacement).await;
        vault.hold.store(false, std::sync::atomic::Ordering::SeqCst);
        changed.unwrap();
        assert!(save.await.unwrap().is_err());
        assert_eq!(tokio::fs::read(&real).await.unwrap(), replacement);
        assert!(store.list_providers().await.is_empty());
    }
}
