// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::store_key_tests::{b64, key, key_file, opens, sealed_store, write_key_file, FakeVault};
use super::*;
use crate::store_key::{self, Notice};
use std::os::unix::fs::symlink;

#[path = "linked_store_tests/first_save.rs"]
mod first_save;

#[cfg(unix)]
#[test]
fn resolving_a_store_stops_at_the_root_and_propagates_invalid_parents() {
    let root = std::path::Path::new("/");
    assert_eq!(store_key::write_target(root).unwrap(), root);

    let dir = tempdir().unwrap();
    let file = dir.path().join("profile");
    std::fs::write(&file, b"unchanged").unwrap();
    let path = file.join("nested/tokens.json");
    let error = store_key::write_target(&path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
    assert_eq!(std::fs::read(&file).unwrap(), b"unchanged");
}

#[tokio::test]
async fn a_legacy_file_moves_only_after_enabling_the_vault() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    write_key_file(&link, &key(1));
    let vault = Arc::new(FakeVault {
        off_by_default: true,
        ..Default::default()
    });

    let loaded = store_key::load(&link, Some(vault.clone())).await.unwrap();
    assert!(opens(&real, &loaded));
    assert_eq!(key_file(&link), Some(b64(&key(1))));
    assert_eq!(key_file(&real), None);
    assert!(vault.entries.lock().unwrap().is_empty());

    let enabled = Arc::new(FakeVault::default());
    let loaded = store_key::load(&link, Some(enabled.clone())).await.unwrap();
    assert!(opens(&real, &loaded));
    assert_eq!(
        enabled.value(&store_key::entry_name(&real)),
        Some(b64(&key(1)))
    );
    assert_eq!(key_file(&link), None);
}

#[tokio::test]
async fn a_stale_legacy_file_does_not_hide_the_key_when_disabling_the_vault() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    write_key_file(&link, &key(2));
    let vault = Arc::new(FakeVault {
        off_by_default: true,
        ..Default::default()
    });
    let entry = store_key::entry_name(&real);
    vault.put(&entry, &b64(&key(1)));

    let loaded = store_key::load(&link, Some(vault.clone())).await.unwrap();
    assert!(opens(&real, &loaded));
    assert_eq!(key_file(&real), Some(b64(&key(1))));
    assert_eq!(key_file(&link), Some(b64(&key(2))));
    assert_eq!(vault.value(&entry), None);
}

#[test]
fn malformed_target_keys_are_never_replaced_by_legacy_keys() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    symlink(&real, &link).unwrap();
    write_key_file(&link, &key(1));
    let entry = store_key::entry_name(&real);
    let vault = FakeVault::holding(&entry, "invalid");

    let resolved = store_key::resolve(&link, Some(&vault), true).unwrap();
    assert!(opens(&real, &resolved.key));
    assert_eq!(vault.value(&entry).as_deref(), Some("invalid"));
    std::fs::write(real.with_extension("key"), "invalid").unwrap();
    let result = store_key::resolve(&link, None, false);
    assert!(matches!(result, Err(AgentError::Config(_))));
    assert_eq!(key_file(&real).as_deref(), Some("invalid"));
    assert_eq!(key_file(&link), Some(b64(&key(1))));
}

#[test]
fn an_unconfirmed_migration_keeps_the_original_file() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    symlink(&real, &link).unwrap();
    write_key_file(&link, &key(1));
    let vault = FakeVault {
        forgets: true,
        ..Default::default()
    };

    let failed = store_key::resolve(&link, Some(&vault), true).unwrap();
    assert!(matches!(failed.notices.as_slice(), [Notice::Fallback(_)]));
    assert!(opens(&real, &failed.key));
    assert_eq!(key_file(&link), Some(b64(&key(1))));
    let moved = store_key::resolve(&link, None, false).unwrap();
    assert_eq!(moved.notices, [Notice::MovedToKeyFile]);
    assert_eq!(key_file(&real), Some(b64(&key(1))));
    assert_eq!(key_file(&link), None);
    assert!(opens(&real, &moved.key));
}

#[test]
fn a_confirmed_file_copy_reports_a_legacy_entry_that_cannot_be_deleted() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    symlink(&real, &link).unwrap();
    let vault = FakeVault {
        delete_fails: Some("locked"),
        ..Default::default()
    };
    let entry = store_key::legacy_entry_name(&link);
    vault.put(&entry, &b64(&key(1)));

    let moved = store_key::resolve(&link, Some(&vault), false).unwrap();
    assert_eq!(
        moved.notices,
        [Notice::MovedToKeyFile, Notice::EntryKept("locked".into())]
    );
    assert_eq!(vault.value(&entry), Some(b64(&key(1))));
    assert_eq!(key_file(&real), Some(b64(&key(1))));
    assert!(opens(&real, &moved.key));
}

#[test]
fn migration_removes_only_the_legacy_key_that_opens_the_store() {
    for file_opens in [false, true] {
        let dir = tempdir().unwrap();
        let real = sealed_store(dir.path(), &key(1));
        let link = dir.path().join("link.json");
        let entry = store_key::entry_name(&link);
        symlink(&real, &link).unwrap();
        let (file, stored) = if file_opens { (1, 2) } else { (2, 1) };
        write_key_file(&link, &key(file));
        let vault = FakeVault::holding(&entry, &b64(&key(stored)));

        let moved = store_key::resolve(&link, Some(&vault), true).unwrap();
        assert!(opens(&real, &moved.key));
        assert_eq!(key_file(&link), (!file_opens).then(|| b64(&key(2))));
        assert_eq!(vault.value(&entry), file_opens.then(|| b64(&key(2))));
        assert_eq!(
            vault.value(&store_key::entry_name(&real)),
            Some(b64(&key(1)))
        );
    }
}

#[cfg(unix)]
#[test]
fn a_read_only_link_directory_reports_the_retained_key_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let folder = dir.path().join("links");
    std::fs::create_dir(&folder).unwrap();
    let link = folder.join("link.json");
    symlink(&real, &link).unwrap();
    write_key_file(&link, &key(1));
    let vault = FakeVault::default();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    let writable = std::fs::write(folder.join("probe"), b"").is_ok();
    let result = store_key::resolve(&link, Some(&vault), true);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();

    let moved = result.unwrap();
    assert!(opens(&real, &moved.key));
    if !writable {
        assert!(matches!(
            moved.notices.as_slice(),
            [Notice::Migrated, Notice::KeyFileKept(_)]
        ));
        assert_eq!(key_file(&link), Some(b64(&key(1))));
    }
}

#[test]
fn a_locked_vault_does_not_hide_a_working_legacy_key_file() {
    for in_use in [false, true] {
        let dir = tempdir().unwrap();
        let real = sealed_store(dir.path(), &key(1));
        let link = dir.path().join("link.json");
        symlink(&real, &link).unwrap();
        write_key_file(&link, &key(1));
        let vault = FakeVault {
            get_fails: Some("locked"),
            ..Default::default()
        };

        let resolved = store_key::resolve(&link, Some(&vault), in_use).unwrap();
        assert!(opens(&real, &resolved.key));
        assert_eq!(key_file(&link), Some(b64(&key(1))));
        assert_eq!(key_file(&real), None);
        assert!(vault.entries.lock().unwrap().is_empty());
    }
}

#[test]
fn failed_vault_confirmation_keeps_the_link_reopenable() {
    use std::sync::atomic::Ordering;

    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    symlink(&real, &link).unwrap();
    let legacy = store_key::legacy_entry_name(&link);
    let vault = FakeVault {
        garbles: true,
        ..Default::default()
    };
    vault.put(&legacy, &b64(&key(1)));

    for attempt in 0..2 {
        let reads = vault.gets.load(Ordering::SeqCst);
        let resolved = store_key::resolve(&link, Some(&vault), true).unwrap();
        assert!(opens(&real, &resolved.key));
        assert_eq!(vault.value(&legacy), Some(b64(&key(1))));
        if attempt == 1 {
            // Reopening needs at most one lookup each for the target and the legacy entry.
            assert!(vault.gets.load(Ordering::SeqCst) <= reads + 2);
            assert_eq!(vault.sets.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test]
async fn a_failed_file_copy_does_not_hide_the_working_legacy_entry() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    let vault = Arc::new(FakeVault {
        off_by_default: true,
        ..Default::default()
    });
    let legacy = store_key::legacy_entry_name(&link);
    vault.put(&legacy, &b64(&key(1)));
    // Simulate a target file left behind by an unconfirmed copy.
    write_key_file(&real, &key(9));

    let opened = store_key::load(&link, Some(vault.clone())).await.unwrap();
    assert!(opens(&real, &opened));
    assert_eq!(vault.value(&legacy), Some(b64(&key(1))));
    assert_eq!(key_file(&real), Some(b64(&key(9))));
}

#[tokio::test]
async fn migrating_a_vault_entry_keeps_a_key_file_shared_by_both_names() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("tokens.enc");
    let legacy = store_key::entry_name(&link);
    tokio::fs::symlink(&real, &link).await.unwrap();
    let vault = Arc::new(FakeVault {
        off_by_default: true,
        ..Default::default()
    });
    vault.put(&legacy, &b64(&key(1)));

    let loaded = store_key::load(&link, Some(vault.clone())).await.unwrap();
    assert!(opens(&real, &loaded));
    assert_eq!(vault.value(&legacy), None);
    assert_eq!(key_file(&real), Some(b64(&key(1))));
    FileTokenStore::open(&real, None).await.unwrap();
}

#[tokio::test]
async fn disabling_the_vault_uses_its_target_key_despite_a_malformed_legacy_file() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("link.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    tokio::fs::write(link.with_extension("key"), b"invalid")
        .await
        .unwrap();
    let vault = Arc::new(FakeVault {
        off_by_default: true,
        ..Default::default()
    });
    vault.put(&store_key::entry_name(&real), &b64(&key(1)));

    let loaded = store_key::load(&link, Some(vault)).await.unwrap();
    assert!(opens(&real, &loaded));
    assert_eq!(key_file(&real), Some(b64(&key(1))));
    assert_eq!(key_file(&link).as_deref(), Some("invalid"));
}

#[tokio::test]
async fn opening_a_link_rechecks_its_target_after_waiting_for_the_lock() {
    let dir = tempdir().unwrap();
    let first = dir.path().join("first.json");
    let second = dir.path().join("second.json");
    let link = dir.path().join("link.json");
    tokio::fs::symlink(&first, &link).await.unwrap();
    let vault = Arc::new(FakeVault::default());
    let lock = lock_store_file(&first).await.unwrap();
    let open = FileTokenStore::open(&link, Some(vault.clone()));
    tokio::pin!(open);
    tokio::select! {
        _ = &mut open => panic!("opened the store whilst its lock was held"),
        ready = tokio::time::timeout(std::time::Duration::from_secs(5), vault.lock_started.notified()) => ready.unwrap(),
    }
    assert!(futures::poll!(open.as_mut()).is_pending());
    tokio::fs::remove_file(&link).await.unwrap();
    tokio::fs::symlink(&second, &link).await.unwrap();
    drop(lock);

    assert!(open.await.is_err());
    assert!(vault.entries.lock().unwrap().is_empty());
    assert_eq!(key_file(&second), None);
}

#[tokio::test]
async fn replacing_a_directory_at_the_same_path_requires_reopening() {
    let dir = tempdir().unwrap();
    let active = dir.path().join("active");
    let moved = dir.path().join("old");
    tokio::fs::create_dir(&active).await.unwrap();
    let link = dir.path().join("profile.json");
    tokio::fs::symlink(active.join("tokens.json"), &link)
        .await
        .unwrap();
    let store = FileTokenStore::new(&link).await.unwrap();
    store
        .upsert(sample_credential("saved", "fixture"))
        .await
        .unwrap();
    tokio::fs::rename(&active, &moved).await.unwrap();
    tokio::fs::create_dir(&active).await.unwrap();

    assert!(store.remove("saved").await.is_err());
    assert!(tokio::fs::read_dir(&active)
        .await
        .unwrap()
        .next_entry()
        .await
        .unwrap()
        .is_none());
    let old = FileTokenStore::new(moved.join("tokens.json"))
        .await
        .unwrap();
    assert_eq!(old.list_providers().await, ["saved"]);
    assert_eq!(store.list_providers().await, ["saved"]);
}

#[tokio::test]
async fn an_open_store_never_recreates_a_moved_store_with_a_stranded_key() {
    let dir = tempdir().unwrap();
    let real = dir.path().join("tokens.json");
    let link = dir.path().join("profile.json");
    let moved = dir.path().join("moved.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    let writer = FileTokenStore::new(&link).await.unwrap();
    let early = FileTokenStore::new(&link).await.unwrap();
    writer
        .upsert(sample_credential("first", "fixture"))
        .await
        .unwrap();
    let reader = FileTokenStore::new(&link).await.unwrap();
    let existing = FileTokenStore::new(&link).await.unwrap();
    let direct = FileTokenStore::new(&real).await.unwrap();
    direct
        .upsert(sample_credential("second", "fixture"))
        .await
        .unwrap();
    reader.remove("not-present").await.unwrap();
    assert_eq!(reader.list_providers().await, ["first", "second"]);

    tokio::fs::rename(&real, &moved).await.unwrap();
    assert!(writer.remove("first").await.is_err());
    assert!(!tokio::fs::try_exists(&real).await.unwrap());
    tokio::fs::rename(real.with_extension("key"), moved.with_extension("key"))
        .await
        .unwrap();
    for store in [&writer, &existing, &reader, &direct] {
        assert!(store.remove("first").await.is_err());
        assert!(store.get("first").await.is_some());
        assert!(!tokio::fs::try_exists(&real).await.unwrap());
    }
    assert!(early
        .upsert(sample_credential("late", "fixture"))
        .await
        .is_err());
    assert!(!tokio::fs::try_exists(&real).await.unwrap());
    assert!(early.list_providers().await.is_empty());
    let reopened = FileTokenStore::new(&moved).await.unwrap();
    assert_eq!(reopened.list_providers().await, ["first", "second"]);
}

#[tokio::test]
async fn an_unrelated_old_key_cannot_seed_a_new_linked_store() {
    let dir = tempdir().unwrap();
    let real = dir.path().join("tokens.json");
    let link = dir.path().join("profile.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    write_key_file(&link, &key(2));

    let store = FileTokenStore::new(&link).await.unwrap();
    store
        .upsert(sample_credential("saved", "fixture"))
        .await
        .unwrap();
    let reopened = FileTokenStore::new(&real).await.unwrap();
    assert_eq!(reopened.list_providers().await, ["saved"]);
    assert_eq!(key_file(&link), Some(b64(&key(2))));
    assert!(!opens(&real, &key(2)));
}

#[tokio::test]
async fn a_disabled_locked_vault_allows_reading_with_the_legacy_file_without_a_lock() {
    let dir = tempdir().unwrap();
    let real = sealed_store(dir.path(), &key(1));
    let link = dir.path().join("profile.json");
    tokio::fs::symlink(&real, &link).await.unwrap();
    write_key_file(&link, &key(1));
    tokio::fs::create_dir(real.with_extension("json.lock"))
        .await
        .unwrap();
    let vault = Arc::new(FakeVault {
        off_by_default: true,
        get_fails: Some("locked"),
        ..Default::default()
    });

    let store = FileTokenStore::open(&link, Some(vault)).await.unwrap();
    assert_eq!(store.list_providers().await, ["openai"]);
    assert_eq!(key_file(&link), Some(b64(&key(1))));
    assert_eq!(key_file(&real), None);
}

#[tokio::test]
async fn switching_the_linked_store_directory_requires_reopening() {
    let dir = tempdir().unwrap();
    let first = dir.path().join("before");
    let second = dir.path().join("after");
    let active = dir.path().join("active");
    let link = dir.path().join("profile.json");
    tokio::fs::create_dir(&first).await.unwrap();
    tokio::fs::create_dir(&second).await.unwrap();
    tokio::fs::symlink(&first, &active).await.unwrap();
    tokio::fs::symlink(active.join("store.json"), &link)
        .await
        .unwrap();
    let store = FileTokenStore::open(&link, None).await.unwrap();
    store
        .upsert(sample_credential("first", "sample"))
        .await
        .unwrap();
    let direct = FileTokenStore::open(&active.join("store.json"), None)
        .await
        .unwrap();
    let original = tokio::fs::read(first.join("store.json")).await.unwrap();

    tokio::fs::remove_file(&active).await.unwrap();
    tokio::fs::symlink(&second, &active).await.unwrap();
    for opened in [&store, &direct] {
        assert!(opened.remove("first").await.is_err());
        assert_eq!(opened.list_providers().await, ["first"]);
    }
    assert_eq!(
        tokio::fs::read(first.join("store.json")).await.unwrap(),
        original
    );
    assert!(tokio::fs::read_dir(&second)
        .await
        .unwrap()
        .next_entry()
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn a_retargeted_link_does_not_receive_writes_with_the_old_key() {
    let dir = tempdir().unwrap();
    let link = dir.path().join("link.json");
    let first = dir.path().join("first.json");
    let second = dir.path().join("second.json");
    tokio::fs::symlink(&first, &link).await.unwrap();
    let store = FileTokenStore::open(&link, None).await.unwrap();
    store
        .upsert(sample_credential("first", "sample"))
        .await
        .unwrap();
    let original = tokio::fs::read(&first).await.unwrap();

    tokio::fs::remove_file(&link).await.unwrap();
    tokio::fs::symlink(&second, &link).await.unwrap();
    assert!(store
        .upsert(sample_credential("other", "sample"))
        .await
        .is_err());
    assert!(!tokio::fs::try_exists(&second).await.unwrap());
    assert_eq!(tokio::fs::read(&first).await.unwrap(), original);
    assert_eq!(store.list_providers().await, ["first"]);

    tokio::fs::write(&second, []).await.unwrap();
    assert!(store.remove("first").await.is_err());
    assert_eq!(tokio::fs::metadata(second).await.unwrap().len(), 0);
    assert_eq!(store.list_providers().await, ["first"]);
}
