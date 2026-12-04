//! Where the token store's sealing key lives, with a credential store that can be told to fail.

use super::*;
use crate::store_key::{self, KeySource, KeyVault, Notice, StoreKey};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Default)]
pub(super) struct FakeVault {
    pub(super) entries: Mutex<HashMap<String, String>>,
    /// Holds keys only when the setting turns it on, as Keychain does.
    pub(super) off_by_default: bool,
    /// Every read fails with this reason, as a locked, denied or missing store does.
    pub(super) get_fails: Option<&'static str>,
    pub(super) set_fails: Option<&'static str>,
    /// Saves something other than the value it is given.
    pub(super) garbles: bool,
    /// Reports success but saves nothing.
    pub(super) forgets: bool,
    /// Holds each read for a moment, to widen a race between 2 openers.
    pub(super) slow: bool,
    pub(super) gets: AtomicUsize,
    pub(super) sets: AtomicUsize,
}

impl FakeVault {
    pub(super) fn holding(entry: &str, value: &str) -> Self {
        let vault = Self::default();
        vault.put(entry, value);
        vault
    }

    pub(super) fn put(&self, entry: &str, value: &str) {
        self.entries
            .lock()
            .unwrap()
            .insert(entry.to_string(), value.to_string());
    }

    pub(super) fn value(&self, entry: &str) -> Option<String> {
        self.entries.lock().unwrap().get(entry).cloned()
    }
}

impl KeyVault for FakeVault {
    fn get(&self, entry: &str) -> Result<Option<String>, String> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if self.slow {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        match self.get_fails {
            Some(reason) => Err(reason.to_string()),
            None => Ok(self.value(entry)),
        }
    }

    fn set(&self, entry: &str, value: &str) -> Result<(), String> {
        self.sets.fetch_add(1, Ordering::SeqCst);
        if let Some(reason) = self.set_fails {
            return Err(reason.to_string());
        }
        if !self.forgets {
            let saved = if self.garbles {
                b64(&key(0))
            } else {
                value.to_string()
            };
            self.put(entry, &saved);
        }
        Ok(())
    }
}

pub(super) fn key(fill: u8) -> StoreKey {
    [fill; TOKEN_STORE_KEY_BYTES]
}

/// The setting that turns the credential store on or off.
pub(super) const SETTING: &str = "HERMES_TOKEN_STORE_CREDENTIAL_STORE";

pub(super) fn b64(key: &StoreKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

/// A store sealed under `key`, holding one credential.
pub(super) fn sealed_store(dir: &Path, key: &StoreKey) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let store = dir.join("tokens.json");
    let mut cache = HashMap::new();
    cache.insert("openai".to_string(), sample_credential("openai", "sealed"));
    let envelope = encrypt_token_cache(key, &cache).unwrap();
    std::fs::write(&store, serde_json::to_vec(&envelope).unwrap()).unwrap();
    store
}

pub(super) fn write_key_file(store: &Path, key: &StoreKey) {
    std::fs::write(store.with_extension("key"), b64(key)).unwrap();
}

pub(super) fn key_file(store: &Path) -> Option<String> {
    std::fs::read_to_string(store.with_extension("key")).ok()
}

pub(super) fn opens(store: &Path, key: &StoreKey) -> bool {
    let raw = std::fs::read_to_string(store).unwrap();
    decrypt_token_cache(key, &serde_json::from_str(&raw).unwrap()).is_ok()
}

pub(super) fn assert_no_key(text: &str, keys: &[StoreKey]) {
    for key in keys {
        assert!(!text.contains(&b64(key)), "a key shows in: {text}");
    }
}

pub(super) fn resolve(
    store: &Path,
    vault: &FakeVault,
) -> Result<store_key::ResolvedKey, AgentError> {
    store_key::resolve(store, Some(vault))
}

// 1. Moving an existing key file into the credential store.

#[test]
fn an_old_key_file_moves_into_the_credential_store_and_the_store_still_opens() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    write_key_file(&store, &key(1));
    let vault = FakeVault::default();

    let moved = resolve(&store, &vault).unwrap();

    assert_eq!(moved.key, key(1));
    assert_eq!(moved.notices, [Notice::Migrated]);
    assert_eq!(
        vault.value(&store_key::entry_name(&store)),
        Some(b64(&key(1)))
    );
    assert_eq!(key_file(&store), None, "the old key file was kept");
    let again = resolve(&store, &vault).unwrap();
    assert_eq!(again.key, key(1));
    assert!(again.notices.is_empty());
    assert!(opens(&store, &again.key));
}

/// The move writes the credential store, reads it back, then removes the file. Each state it
/// can stop in still opens the store on the next start.
#[test]
fn every_point_a_move_can_stop_at_leaves_a_store_that_opens() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    let entry = store_key::entry_name(&store);

    // Written and read back, stopped before the file went.
    write_key_file(&store, &key(1));
    let vault = FakeVault::holding(&entry, &b64(&key(1)));
    let resumed = resolve(&store, &vault).unwrap();
    assert_eq!(resumed.key, key(1));
    assert!(resumed.notices.is_empty());
    assert_eq!(key_file(&store), None);

    // The write failed, saved nothing, or saved something else: the file stays.
    for vault in [
        FakeVault {
            set_fails: Some("write refused"),
            ..FakeVault::default()
        },
        FakeVault {
            forgets: true,
            ..FakeVault::default()
        },
        FakeVault {
            garbles: true,
            ..FakeVault::default()
        },
    ] {
        write_key_file(&store, &key(1));
        let kept = resolve(&store, &vault).unwrap();
        assert_eq!(kept.key, key(1));
        assert!(matches!(kept.notices.as_slice(), [Notice::Fallback(_)]));
        assert_eq!(key_file(&store), Some(b64(&key(1))));
        assert!(opens(&store, &kept.key));

        // The next start finds whatever the write left and still opens the store.
        let vault = FakeVault {
            entries: Mutex::new(vault.entries.into_inner().unwrap()),
            ..FakeVault::default()
        };
        let next = resolve(&store, &vault).unwrap();
        assert!(opens(&store, &next.key));
    }
}

#[cfg(unix)]
#[test]
fn an_old_key_file_that_cannot_be_removed_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let folder = dir.path().join("auth");
    std::fs::create_dir(&folder).unwrap();
    let store = sealed_store(&folder, &key(1));
    write_key_file(&store, &key(1));
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(folder.join("probe"), b"").is_ok() {
        return; // Running as root: the folder cannot refuse a removal.
    }
    let vault = FakeVault::default();

    let moved = resolve(&store, &vault);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();

    let moved = moved.unwrap();
    assert_eq!(moved.key, key(1));
    assert!(matches!(
        moved.notices.as_slice(),
        [Notice::Migrated, Notice::KeyFileKept(_)]
    ));
    assert_eq!(key_file(&store), Some(b64(&key(1))));
}

// 2. A credential store that cannot be used.

#[test]
fn an_unusable_credential_store_falls_back_to_the_key_file() {
    for reason in [
        "no credential store",
        "the keychain is locked",
        "access denied",
    ] {
        let dir = tempdir().unwrap();
        let store = sealed_store(dir.path(), &key(1));
        write_key_file(&store, &key(1));
        let vault = FakeVault {
            get_fails: Some(reason),
            ..FakeVault::default()
        };

        let resolved = resolve(&store, &vault).unwrap();

        assert_eq!(resolved.key, key(1));
        assert_eq!(resolved.notices, [Notice::Fallback(reason.to_string())]);
        assert_eq!(vault.sets.load(Ordering::SeqCst), 0);
        assert_eq!(key_file(&store), Some(b64(&key(1))));
    }
}

#[test]
fn an_unusable_credential_store_never_makes_a_key_that_orphans_a_sealed_store() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    let vault = FakeVault {
        get_fails: Some("the keychain is locked"),
        ..FakeVault::default()
    };

    let err = resolve(&store, &vault).err().expect("a new key was made");

    assert!(matches!(err, AgentError::AuthFailed(_)), "{err}");
    assert_eq!(key_file(&store), None);
    assert_eq!(vault.sets.load(Ordering::SeqCst), 0);
    assert!(opens(&store, &key(1)));
}

/// The key may be in the credential store, so the error names the read failure, not a missing key.
#[test]
fn a_sealed_store_behind_an_unreadable_credential_store_says_why() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    let vault = FakeVault {
        get_fails: Some("the keychain is locked"),
        ..FakeVault::default()
    };

    let err = resolve(&store, &vault)
        .err()
        .expect("a new key was made")
        .to_string();

    assert!(
        err.contains("could not be read: the keychain is locked"),
        "{err}"
    );
    assert!(!err.contains(SETTING), "{err}");
    assert_no_key(&err, &[key(1)]);
}

#[test]
fn a_new_store_keeps_its_key_in_a_file_when_the_credential_store_is_unusable() {
    for vault in [
        FakeVault {
            get_fails: Some("no credential store"),
            ..FakeVault::default()
        },
        FakeVault {
            set_fails: Some("write refused"),
            ..FakeVault::default()
        },
    ] {
        let dir = tempdir().unwrap();
        let store = dir.path().join("tokens.json");

        let first = resolve(&store, &vault).unwrap();

        assert!(matches!(first.notices.as_slice(), [Notice::Fallback(_)]));
        assert_eq!(key_file(&store), Some(b64(&first.key)));
        assert_eq!(store_key::resolve(&store, None).unwrap().key, first.key);
    }
}

#[test]
fn a_damaged_credential_store_entry_falls_back_without_quoting_it() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    write_key_file(&store, &key(1));
    let damaged = "damaged-entry-value";
    let vault = FakeVault::holding(&store_key::entry_name(&store), damaged);

    let resolved = resolve(&store, &vault).unwrap();

    assert_eq!(resolved.key, key(1));
    let [Notice::Fallback(reason)] = resolved.notices.as_slice() else {
        panic!("no fallback reported");
    };
    assert!(!reason.contains(damaged), "{reason}");
}

#[test]
fn a_sealed_store_without_its_key_file_gets_no_new_key() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));

    let err = store_key::resolve(&store, None)
        .err()
        .expect("a new key was made")
        .to_string();

    assert!(err.contains("tokens.key"), "{err}");
    assert!(err.contains(SETTING), "{err}");
    assert_eq!(key_file(&store), None);
}

#[test]
fn unreadable_key_files_and_stores_are_errors_not_new_keys() {
    let dir = tempdir().unwrap();
    // A folder where the key file belongs.
    let store = dir.path().join("tokens.json");
    std::fs::create_dir(store.with_extension("key")).unwrap();
    assert!(matches!(
        store_key::resolve(&store, None),
        Err(AgentError::Io(_))
    ));

    // A folder where the store belongs, with no key anywhere.
    let store = dir.path().join("other.json");
    std::fs::create_dir(&store).unwrap();
    assert!(matches!(
        store_key::resolve(&store, None),
        Err(AgentError::Io(_))
    ));
}

#[test]
fn a_malformed_key_file_is_named_in_its_error() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    std::fs::write(store.with_extension("key"), "not-a-key").unwrap();

    let err = store_key::resolve(&store, None)
        .err()
        .expect("a malformed key was used")
        .to_string();

    assert!(err.contains("tokens.key"), "{err}");
    assert!(!err.contains(TOKEN_STORE_KEY_ENV), "{err}");
    assert_eq!(key_file(&store).as_deref(), Some("not-a-key"));
}

#[cfg(unix)]
#[test]
fn a_key_file_that_cannot_be_written_is_an_error() {
    let dir = tempdir().unwrap();
    let store = dir.path().join("tokens.json");
    std::os::unix::fs::symlink(
        dir.path().join("unmounted").join("tokens.key"),
        store.with_extension("key"),
    )
    .unwrap();

    assert!(matches!(
        store_key::resolve(&store, None),
        Err(AgentError::Io(_))
    ));
}

// 3. Both places hold a key and the keys differ.

#[test]
fn differing_keys_open_the_store_with_the_key_that_fits_and_change_nothing() {
    for (sealed_with, expected) in [
        (key(2), KeySource::KeyFile),
        (key(1), KeySource::CredentialStore),
    ] {
        let dir = tempdir().unwrap();
        let store = sealed_store(dir.path(), &sealed_with);
        write_key_file(&store, &key(2));
        let entry = store_key::entry_name(&store);
        let vault = FakeVault::holding(&entry, &b64(&key(1)));

        let resolved = resolve(&store, &vault).unwrap();

        assert_eq!(resolved.key, sealed_with);
        assert_eq!(resolved.notices, [Notice::Conflict(expected)]);
        assert_eq!(vault.value(&entry), Some(b64(&key(1))));
        assert_eq!(vault.sets.load(Ordering::SeqCst), 0);
        assert_eq!(key_file(&store), Some(b64(&key(2))));
    }
}

#[test]
fn differing_keys_with_nothing_sealed_use_the_credential_store() {
    let dir = tempdir().unwrap();
    let store = dir.path().join("tokens.json");
    write_key_file(&store, &key(2));
    let vault = FakeVault::holding(&store_key::entry_name(&store), &b64(&key(1)));

    let resolved = resolve(&store, &vault).unwrap();

    assert_eq!(resolved.key, key(1));
    assert_eq!(
        resolved.notices,
        [Notice::Conflict(KeySource::CredentialStore)]
    );
    assert_eq!(key_file(&store), Some(b64(&key(2))));
}

#[test]
fn differing_keys_that_both_fail_are_an_error_that_names_neither() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(3));
    write_key_file(&store, &key(2));
    let vault = FakeVault::holding(&store_key::entry_name(&store), &b64(&key(1)));

    let err = resolve(&store, &vault).err().expect("a key opened it");

    assert!(matches!(err, AgentError::AuthFailed(_)), "{err}");
    assert_no_key(&err.to_string(), &[key(1), key(2), key(3)]);
    assert_eq!(key_file(&store), Some(b64(&key(2))));
}

// The real back end, which hosted Linux runners lack. On a machine with a usable credential
// store: `cargo test -p hermes-auth --lib -- --ignored real_credential_store`.

#[cfg(any(target_os = "macos", target_os = "windows", feature = "secret-service"))]
#[tokio::test]
#[ignore = "uses the real credential store"]
async fn real_credential_store_holds_the_key_of_a_new_store() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("tokens.json");
    let vault: Arc<dyn KeyVault> = Arc::new(store_key::OsKeyVault);
    let entry = store_key::entry_name(&path);
    assert_eq!(vault.get(&entry), Ok(None));

    let store = FileTokenStore::open(&path, Some(vault.clone()))
        .await
        .unwrap();
    store
        .upsert(sample_credential("openai", "real-store"))
        .await
        .unwrap();
    let reopened = FileTokenStore::open(&path, Some(vault.clone())).await;
    let saved = vault.get(&entry);
    keyring::Entry::new(store_key::ENTRY_SERVICE, &entry)
        .unwrap()
        .delete_credential()
        .unwrap();

    assert_eq!(key_file(&path), None);
    assert!(saved.unwrap().is_some());
    assert_eq!(
        reopened
            .unwrap()
            .get("openai")
            .await
            .map(|c| c.access_token),
        Some("real-store".to_string())
    );
}
