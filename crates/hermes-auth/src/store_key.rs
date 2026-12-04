//! Where a token store's sealing key lives: in the operating system's credential store
//! (Credential Manager, or Keychain when the setting turns it on) where one is usable, otherwise
//! in an owner-only key file beside the store.
//!
//! Every step runs under the store's lock file, so 2 processes opening a new store at once
//! end up with one key. A key is only ever created for a store that holds no ciphertext, so a
//! key that cannot be found never turns into a second key that orphans the store.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use base64::Engine;
use hermes_core::AgentError;
use sha2::{Digest, Sha256};

use crate::{
    decode_store_key, decrypt_token_cache, lock_store_file, TokenStoreEnvelope,
    TOKEN_STORE_KEY_BYTES, TOKEN_STORE_KEY_ENV,
};

/// `on` (`1`, `true`, `yes`) or `off` (`0`, `false`, `no`): whether the sealing key lives in the
/// credential store. Unset or empty means the credential store's own default.
pub(crate) const CREDENTIAL_STORE_ENV: &str = "HERMES_TOKEN_STORE_CREDENTIAL_STORE";

/// The service name of every credential-store entry; each entry's account names its store.
#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) const ENTRY_SERVICE: &str = "reformed-agent token store";

pub(crate) type StoreKey = [u8; TOKEN_STORE_KEY_BYTES];

/// A credential store that can hold sealing keys, each base64-encoded under an entry name.
/// Errors are descriptions safe to show: they never carry a stored value.
pub(crate) trait KeyVault: Send + Sync {
    /// The value saved under `entry`, or `None` when there is no such entry.
    fn get(&self, entry: &str) -> Result<Option<String>, String>;
    fn set(&self, entry: &str, value: &str) -> Result<(), String>;
    /// Removes `entry`; an entry that is already gone is not an error.
    fn delete(&self, entry: &str) -> Result<(), String>;
    /// Whether keys go here when [`CREDENTIAL_STORE_ENV`] is unset.
    fn on_by_default(&self) -> bool;
}

/// The operating system's credential store: Credential Manager or the login keychain.
#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) struct OsKeyVault;

/// Keychain ties an item to the program's signature, and released macOS builds are not signed,
/// so each update would ask for access: on macOS the credential store waits for the setting.
/// Debug builds wait too, so test runs never write to the developer's real store.
#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
const OS_VAULT_ON_BY_DEFAULT: bool = cfg!(target_os = "windows") && !cfg!(debug_assertions);

#[cfg(all(not(test), target_os = "macos"))]
fn os_entry(entry: &str) -> keyring_core::Result<keyring_core::Entry> {
    use keyring_core::api::CredentialStoreApi as _;
    apple_native_keyring_store::keychain::Store::new()?.build(ENTRY_SERVICE, entry, None)
}

/// `Local` keeps the key on this computer. The default, `Enterprise`, roams with a domain
/// profile to the user's other computers, where the ciphertext is not.
#[cfg(all(not(test), target_os = "windows"))]
fn os_entry(entry: &str) -> keyring_core::Result<keyring_core::Entry> {
    use keyring_core::api::CredentialStoreApi as _;
    let local = std::collections::HashMap::from([("persistence", "Local")]);
    windows_native_keyring_store::Store::new()?.build(ENTRY_SERVICE, entry, Some(&local))
}

#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
impl KeyVault for OsKeyVault {
    fn get(&self, entry: &str) -> Result<Option<String>, String> {
        match os_entry(entry).and_then(|e| e.get_password()) {
            Ok(value) => Ok(Some(value)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            // The store's messages name the failure, never the stored bytes.
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, entry: &str, value: &str) -> Result<(), String> {
        os_entry(entry)
            .and_then(|e| e.set_password(value))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, entry: &str) -> Result<(), String> {
        match os_entry(entry).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn on_by_default(&self) -> bool {
        OS_VAULT_ON_BY_DEFAULT
    }
}

/// The credential store this build uses. Unit tests never touch the real one.
#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) fn platform_vault() -> Option<Arc<dyn KeyVault>> {
    Some(Arc::new(OsKeyVault))
}

#[cfg(not(all(not(test), any(target_os = "macos", target_os = "windows"))))]
pub(crate) fn platform_vault() -> Option<Arc<dyn KeyVault>> {
    None
}

/// Where the key that opened a store came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeySource {
    CredentialStore,
    KeyFile,
}

/// Something the user should hear about. None of these carries a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The credential store could not be used, so the key file holds the key.
    Fallback(String),
    /// The key file's key now lives in the credential store and the file is gone.
    Migrated,
    /// The key is in the credential store, but its old key file could not be removed.
    KeyFileKept(String),
    /// The credential store and the key file hold different keys; neither was changed.
    Conflict(KeySource),
    /// The key moved from the credential store into the key file, as the setting asks.
    #[allow(dead_code)]
    MovedToKeyFile,
    /// The key could not be copied into the key file, so it stays in the credential store.
    #[allow(dead_code)]
    MoveFailed(String),
    /// The key is in the key file, but its old credential-store entry could not be removed.
    #[allow(dead_code)]
    EntryKept(String),
}

pub(crate) struct ResolvedKey {
    pub(crate) key: StoreKey,
    pub(crate) notices: Vec<Notice>,
}

static FALLBACK_REPORTED: AtomicBool = AtomicBool::new(false);

/// The sealing key for the store at `store`, from `HERMES_TOKEN_STORE_KEY_B64` when set,
/// otherwise from `vault` (when [`CREDENTIAL_STORE_ENV`] or its default turns it on) or the
/// key file.
pub(crate) async fn load(
    store: &Path,
    vault: Option<Arc<dyn KeyVault>>,
) -> Result<StoreKey, AgentError> {
    if let Ok(raw) = std::env::var(TOKEN_STORE_KEY_ENV) {
        return decode_store_key(raw.trim());
    }
    let in_use = match &vault {
        Some(vault) => credential_store_on(vault.on_by_default())?,
        None => false,
    };
    if !in_use {
        // The key file is the only place to look, and an existing one never changes: read it
        // without writing or waiting for the lock, so a read-only folder still opens.
        if let Some(key) = read_key_file(&store.with_extension("key"))? {
            return Ok(key);
        }
    }
    let parent = store
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(|e| AgentError::Io(e.to_string()))?;
    let _lock = lock_store_file(store).await?;
    let store = store.to_path_buf();
    let resolved = tokio::task::spawn_blocking(move || resolve(&store, vault.as_deref(), in_use))
        .await
        .map_err(|e| AgentError::Io(e.to_string()))??;
    report(&resolved.notices, &FALLBACK_REPORTED);
    Ok(resolved.key)
}

/// [`CREDENTIAL_STORE_ENV`] read strictly: a value that is neither on nor off is an error, not a
/// silent default.
fn credential_store_on(on_by_default: bool) -> Result<bool, AgentError> {
    let raw = std::env::var_os(CREDENTIAL_STORE_ENV).unwrap_or_default();
    match raw.to_string_lossy().trim().to_ascii_lowercase().as_str() {
        "" => Ok(on_by_default),
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(AgentError::Config(format!(
            "{CREDENTIAL_STORE_ENV} must be on or off (1, true, yes, on, 0, false, no or off), \
             not '{other}'"
        ))),
    }
}

pub(crate) fn report(notices: &[Notice], fallback_reported: &AtomicBool) {
    for notice in notices {
        match notice {
            Notice::Fallback(reason) => {
                if !fallback_reported.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        %reason,
                        "the credential store cannot hold the token store key; using the owner-only key file instead"
                    );
                }
            }
            Notice::Migrated => tracing::info!(
                "moved the token store key from its key file into the credential store"
            ),
            Notice::KeyFileKept(reason) => tracing::warn!(
                %reason,
                "the token store key is in the credential store, but its old key file could not be removed"
            ),
            Notice::MovedToKeyFile | Notice::MoveFailed(_) | Notice::EntryKept(_) => {}
            Notice::Conflict(source) => tracing::warn!(
                opened_with = ?source,
                "the credential store and the key file hold different token store keys; neither was changed"
            ),
        }
    }
}

/// The credential-store entry for the store at `store`: a digest of its full path, so 2
/// profiles or installations never share an entry and one store always finds its own.
pub(crate) fn entry_name(store: &Path) -> String {
    let parent = store.parent().filter(|p| !p.as_os_str().is_empty());
    let full: PathBuf = match (parent.map(std::fs::canonicalize), store.file_name()) {
        (Some(Ok(dir)), Some(name)) => dir.join(name),
        _ => std::path::absolute(store).unwrap_or_else(|_| store.to_path_buf()),
    };
    let digest = Sha256::digest(full.as_os_str().as_encoded_bytes());
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// Finds or creates the key for `store`. The caller holds the store's lock.
pub(crate) fn resolve(
    store: &Path,
    vault: Option<&dyn KeyVault>,
    in_use: bool,
) -> Result<ResolvedKey, AgentError> {
    let vault = vault.filter(|_| in_use);
    let key_path = store.with_extension("key");
    let file_key = read_key_file(&key_path)?;
    let mut notices = Vec::new();
    let Some(vault) = vault else {
        let key = file_key_or_new(store, &key_path, file_key, &not_in_use())?;
        return Ok(ResolvedKey { key, notices });
    };
    let entry = entry_name(store);
    let stored = vault.get(&entry).and_then(|value| {
        value
            .map(|raw| {
                decode_store_key(raw.trim()).map_err(|_| {
                    "the credential store's entry is not a token store key".to_string()
                })
            })
            .transpose()
    });
    let key = match (stored, file_key) {
        (Err(reason), file_key) => {
            let key = file_key_or_new(store, &key_path, file_key, &unreadable(&reason))?;
            notices.push(Notice::Fallback(reason));
            key
        }
        (Ok(Some(stored)), None) => stored,
        (Ok(Some(stored)), Some(file)) if stored == file => {
            // An earlier move stopped before removing the file.
            remove_key_file(&key_path, &mut notices);
            stored
        }
        (Ok(Some(stored)), Some(file)) => {
            let (key, source) = pick_opening_key(store, stored, file)?;
            notices.push(Notice::Conflict(source));
            key
        }
        (Ok(None), Some(file)) => {
            match store_and_confirm(vault, &entry, &file) {
                Ok(()) => {
                    notices.push(Notice::Migrated);
                    remove_key_file(&key_path, &mut notices);
                }
                Err(reason) => notices.push(Notice::Fallback(reason)),
            }
            file
        }
        (Ok(None), None) => {
            refuse_if_sealed(
                store,
                &key_path,
                "the credential store has no entry for this path either; if the folder was \
                 moved or renamed, move it back",
            )?;
            let key: StoreKey = rand::random();
            if let Err(reason) = store_and_confirm(vault, &entry, &key) {
                notices.push(Notice::Fallback(reason));
                write_key_file(&key_path, &key)?;
            }
            key
        }
    };
    Ok(ResolvedKey { key, notices })
}

/// Saves `key` under `entry`, then reads it back: only an equal read-back counts as stored.
fn store_and_confirm(vault: &dyn KeyVault, entry: &str, key: &StoreKey) -> Result<(), String> {
    vault.set(entry, &encode(key))?;
    match vault.get(entry)?.map(|raw| decode_store_key(raw.trim())) {
        Some(Ok(read)) if read == *key => Ok(()),
        _ => Err("the credential store did not return the key it was given".to_string()),
    }
}

fn remove_key_file(key_path: &Path, notices: &mut Vec<Notice>) {
    if let Err(e) = std::fs::remove_file(key_path) {
        notices.push(Notice::KeyFileKept(e.to_string()));
    }
}

/// With 2 different keys, the one that opens the sealed store; the credential store's when
/// there is nothing sealed to test them on.
fn pick_opening_key(
    store: &Path,
    stored: StoreKey,
    file: StoreKey,
) -> Result<(StoreKey, KeySource), AgentError> {
    let Some(envelope) = sealed_envelope(store)? else {
        return Ok((stored, KeySource::CredentialStore));
    };
    if decrypt_token_cache(&stored, &envelope).is_ok() {
        Ok((stored, KeySource::CredentialStore))
    } else if decrypt_token_cache(&file, &envelope).is_ok() {
        Ok((file, KeySource::KeyFile))
    } else {
        Err(AgentError::AuthFailed(format!(
            "the credential store and {} hold different token store keys, and neither opens {}",
            store.with_extension("key").display(),
            store.display()
        )))
    }
}

fn file_key_or_new(
    store: &Path,
    key_path: &Path,
    file_key: Option<StoreKey>,
    cause: &str,
) -> Result<StoreKey, AgentError> {
    if let Some(key) = file_key {
        return Ok(key);
    }
    refuse_if_sealed(store, key_path, cause)?;
    let key: StoreKey = rand::random();
    write_key_file(key_path, &key)?;
    Ok(key)
}

fn not_in_use() -> String {
    format!("if it was moved into the credential store, set {CREDENTIAL_STORE_ENV}=on")
}

fn unreadable(reason: &str) -> String {
    format!(
        "the credential store, which may hold it, could not be read: {reason}. Run again where \
         the credential store can be read (a desktop session with it unlocked)"
    )
}

/// A new key cannot open a store that is already sealed, so finding no key for one is an error.
/// `cause` says where else the key might be.
fn refuse_if_sealed(store: &Path, key_path: &Path, cause: &str) -> Result<(), AgentError> {
    if sealed_envelope(store)?.is_none() {
        return Ok(());
    }
    Err(AgentError::AuthFailed(format!(
        "{} is sealed, but its key is not in {}; not creating a new key that could not open \
         it. {cause}; otherwise delete the store and sign in again",
        store.display(),
        key_path.display()
    )))
}

fn sealed_envelope(store: &Path) -> Result<Option<TokenStoreEnvelope>, AgentError> {
    match std::fs::read_to_string(store) {
        Ok(raw) => Ok(serde_json::from_str(&raw).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AgentError::Io(format!(
            "cannot read {}: {e}",
            store.display()
        ))),
    }
}

fn read_key_file(key_path: &Path) -> Result<Option<StoreKey>, AgentError> {
    match std::fs::read_to_string(key_path) {
        Ok(raw) => decode_store_key(raw.trim()).map(Some).map_err(|_| {
            AgentError::Config(format!(
                "{} does not hold a token store key",
                key_path.display()
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(AgentError::Io(format!(
            "cannot read {}: {e}",
            key_path.display()
        ))),
    }
}

fn write_key_file(key_path: &Path, key: &StoreKey) -> Result<(), AgentError> {
    hermes_config::atomic_write_owner_only(key_path, encode(key).as_bytes())
        .map_err(|e| AgentError::Io(e.to_string()))
}

fn encode(key: &StoreKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}
