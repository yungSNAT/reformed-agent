//! Where the token store's sealing key lives, with a credential store that can be told to fail.

use super::*;
use crate::store_key::{self, KeySource, KeyVault, Notice, StoreKey};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

#[derive(Default)]
struct FakeVault {
    entries: Mutex<HashMap<String, String>>,
    /// Every read fails with this reason, as a locked, denied or missing store does.
    get_fails: Option<&'static str>,
    set_fails: Option<&'static str>,
    /// Saves something other than the value it is given.
    garbles: bool,
    /// Reports success but saves nothing.
    forgets: bool,
    /// Holds each read for a moment, to widen a race between 2 openers.
    slow: bool,
    gets: AtomicUsize,
    sets: AtomicUsize,
}

impl FakeVault {
    fn holding(entry: &str, value: &str) -> Self {
        let vault = Self::default();
        vault.put(entry, value);
        vault
    }

    fn put(&self, entry: &str, value: &str) {
        self.entries
            .lock()
            .unwrap()
            .insert(entry.to_string(), value.to_string());
    }

    fn value(&self, entry: &str) -> Option<String> {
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

fn key(fill: u8) -> StoreKey {
    [fill; TOKEN_STORE_KEY_BYTES]
}

fn b64(key: &StoreKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

/// A store sealed under `key`, holding one credential.
fn sealed_store(dir: &Path, key: &StoreKey) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let store = dir.join("tokens.json");
    let mut cache = HashMap::new();
    cache.insert("openai".to_string(), sample_credential("openai", "sealed"));
    let envelope = encrypt_token_cache(key, &cache).unwrap();
    std::fs::write(&store, serde_json::to_vec(&envelope).unwrap()).unwrap();
    store
}

fn write_key_file(store: &Path, key: &StoreKey) {
    std::fs::write(store.with_extension("key"), b64(key)).unwrap();
}

fn key_file(store: &Path) -> Option<String> {
    std::fs::read_to_string(store.with_extension("key")).ok()
}

fn opens(store: &Path, key: &StoreKey) -> bool {
    let raw = std::fs::read_to_string(store).unwrap();
    decrypt_token_cache(key, &serde_json::from_str(&raw).unwrap()).is_ok()
}

fn assert_no_key(text: &str, keys: &[StoreKey]) {
    for key in keys {
        assert!(!text.contains(&b64(key)), "a key shows in: {text}");
    }
}

fn resolve(store: &Path, vault: &FakeVault) -> Result<store_key::ResolvedKey, AgentError> {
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

    assert!(err.contains(store_key::KEY_FILE_ONLY_ENV), "{err}");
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

// 4. No key in what the user sees.

#[test]
fn no_key_shows_in_notices_or_errors() {
    let dir = tempdir().unwrap();
    let store = sealed_store(dir.path(), &key(1));
    write_key_file(&store, &key(1));
    let mut seen = Vec::new();
    for vault in [
        FakeVault::default(),
        FakeVault {
            garbles: true,
            ..FakeVault::default()
        },
        FakeVault::holding(&store_key::entry_name(&store), &b64(&key(2))),
    ] {
        write_key_file(&store, &key(1));
        match resolve(&store, &vault) {
            Ok(resolved) => seen.push(format!("{:?}", resolved.notices)),
            Err(err) => seen.push(format!("{err} {err:?}")),
        }
    }
    std::fs::remove_file(store.with_extension("key")).unwrap();
    let err = store_key::resolve(&store, None).err().unwrap();
    seen.push(format!("{err} {err:?}"));

    assert_no_key(&seen.join("\n"), &[key(0), key(1), key(2)]);
}

// 5. Profiles, installations and processes.

#[test]
fn each_store_has_its_own_credential_store_entry() {
    let dir = tempdir().unwrap();
    for profile in ["work", "home"] {
        std::fs::create_dir(dir.path().join(profile)).unwrap();
    }
    let work = store_key::entry_name(&dir.path().join("work").join("tokens.json"));
    let home = store_key::entry_name(&dir.path().join("home").join("tokens.json"));
    let work_again = store_key::entry_name(&dir.path().join("work").join(".").join("tokens.json"));

    assert_ne!(work, home);
    assert_eq!(work, work_again);
    assert_eq!(work.len(), 64);
    // A bare file name and an empty path still name an entry.
    assert_eq!(store_key::entry_name(Path::new("tokens.json")).len(), 64);
    assert_eq!(store_key::entry_name(Path::new("")).len(), 64);
}

#[test]
fn two_profiles_sharing_one_credential_store_keep_separate_keys() {
    let dir = tempdir().unwrap();
    let vault = FakeVault::default();
    let stores: Vec<PathBuf> = ["work", "home"]
        .iter()
        .map(|profile| {
            let folder = dir.path().join(profile);
            std::fs::create_dir(&folder).unwrap();
            folder.join("tokens.json")
        })
        .collect();

    let keys: Vec<StoreKey> = stores
        .iter()
        .map(|store| resolve(store, &vault).unwrap().key)
        .collect();

    assert_ne!(keys[0], keys[1]);
    for (store, key) in stores.iter().zip(&keys) {
        assert_eq!(resolve(store, &vault).unwrap().key, *key);
        assert_eq!(key_file(store), None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stores_opened_at_once_share_one_key() {
    let slow = Arc::new(FakeVault {
        slow: true,
        ..FakeVault::default()
    });
    for vault in [None, Some(slow as Arc<dyn KeyVault>)] {
        let dir = tempdir().unwrap();
        let store = dir.path().join("tokens.json");
        let openers = (0..8).map(|_| store_key::load(&store, vault.clone()));

        let keys: Vec<StoreKey> = futures::future::try_join_all(openers).await.unwrap();

        assert!(keys.iter().all(|k| *k == keys[0]), "2 keys were made");
        assert_eq!(store_key::load(&store, vault).await.unwrap(), keys[0]);
    }
}

#[tokio::test]
async fn a_store_whose_folder_cannot_be_made_is_an_error() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("not-a-folder");
    std::fs::write(&file, b"").unwrap();

    let opened = store_key::load(&file.join("tokens.json"), None).await;

    assert!(matches!(opened, Err(AgentError::Io(_))));
}

#[tokio::test]
async fn file_token_store_keeps_its_key_in_the_credential_store() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("auth").join("tokens.json");
    let vault = Arc::new(FakeVault::default());

    let store = FileTokenStore::open(&path, Some(vault.clone()))
        .await
        .unwrap();
    store
        .upsert(sample_credential("openai", "kept-in-vault"))
        .await
        .unwrap();

    assert_eq!(key_file(&path), None);
    assert!(vault.value(&store_key::entry_name(&path)).is_some());
    let reopened = FileTokenStore::open(&path, Some(vault)).await.unwrap();
    assert_eq!(
        reopened.get("openai").await.map(|c| c.access_token),
        Some("kept-in-vault".to_string())
    );
}

// 2 and 4: what is logged, in a process of its own so its subscriber sees everything.

#[tokio::test]
async fn a_fallback_is_logged_once_and_no_key_is_logged() {
    const CHILD: &str = "HERMES_TEST_STORE_KEY_LOG";
    const TEST: &str = "tests::store_key_tests::a_fallback_is_logged_once_and_no_key_is_logged";
    if !storage_contract_tests::enter_isolated(CHILD, TEST, |_| {}).await {
        return;
    }
    let dir = tempdir().unwrap();
    let log = dir.path().join("store-key.log");
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(std::fs::File::create(&log).unwrap())
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let store = sealed_store(dir.path(), &key(1));
    write_key_file(&store, &key(1));
    let locked: Arc<dyn KeyVault> = Arc::new(FakeVault {
        get_fails: Some("the keychain is locked"),
        ..FakeVault::default()
    });

    for _ in 0..2 {
        let opened = store_key::load(&store, Some(locked.clone())).await;
        assert_eq!(opened.unwrap(), key(1));
    }
    store_key::report(
        &[
            Notice::Migrated,
            Notice::KeyFileKept("read-only folder".into()),
            Notice::Conflict(KeySource::KeyFile),
        ],
        &AtomicBool::new(false),
    );

    let logged = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        logged.matches("using the owner-only key file").count(),
        1,
        "{logged}"
    );
    assert!(logged.contains("the keychain is locked"), "{logged}");
    assert!(logged.contains("moved the token store key"), "{logged}");
    assert!(logged.contains("could not be removed"), "{logged}");
    assert!(
        logged.contains("hold different token store keys"),
        "{logged}"
    );
    assert_no_key(&logged, &[key(1)]);
}

// 6. The opt-out.

#[tokio::test]
async fn the_key_file_opt_out_never_touches_the_credential_store() {
    const CHILD: &str = "HERMES_TEST_STORE_KEY_OPT_OUT";
    const TEST: &str =
        "tests::store_key_tests::the_key_file_opt_out_never_touches_the_credential_store";
    if !storage_contract_tests::enter_isolated(CHILD, TEST, |command| {
        command.env(store_key::KEY_FILE_ONLY_ENV, "1");
    })
    .await
    {
        return;
    }
    let dir = tempdir().unwrap();
    let store = dir.path().join("tokens.json");
    let vault = Arc::new(FakeVault::default());

    let created = store_key::load(&store, Some(vault.clone())).await.unwrap();

    assert_eq!(key_file(&store), Some(b64(&created)));
    assert_eq!(vault.gets.load(Ordering::SeqCst), 0);
    assert_eq!(vault.sets.load(Ordering::SeqCst), 0);

    // A key already moved into the credential store is not replaced by a new file key.
    let moved = sealed_store(&dir.path().join("moved"), &key(1));
    let holding = Arc::new(FakeVault::holding(
        &store_key::entry_name(&moved),
        &b64(&key(1)),
    ));
    let err = store_key::load(&moved, Some(holding)).await.err().unwrap();
    assert!(
        err.to_string().contains(store_key::KEY_FILE_ONLY_ENV),
        "{err}"
    );
    assert_eq!(key_file(&moved), None);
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
