// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Where a token store's sealing key lives: in the operating system's credential store
//! (Credential Manager, or Keychain when the setting turns it on) where one is usable, otherwise
//! in an owner-only key file beside the store.
//!
//! Key changes run under the store's lock file, so 2 processes opening a new store at once
//! end up with one key. A key is only ever created for a store that holds no ciphertext, so a
//! key that cannot be found never turns into a second key that orphans the store.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use base64::Engine;
use hermes_core::AgentError;

use crate::{decode_store_key, decrypt_token_cache, TokenStoreEnvelope, TOKEN_STORE_KEY_BYTES};

mod target;
#[cfg(test)]
pub(crate) use target::{entry_name, resolve_with};
#[cfg(all(test, unix))]
pub(crate) use target::{legacy_entry_name, write_target};
pub(crate) use target::{open, StorePath};

/// `on` (`1`, `true`, `yes`) or `off` (`0`, `false`, `no`): whether the sealing key lives in the
/// credential store. Unset or empty means the credential store's own default.
pub(crate) const CREDENTIAL_STORE_ENV: &str = "HERMES_TOKEN_STORE_CREDENTIAL_STORE";

/// The service name of every credential-store entry; each entry's account names its store.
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
    #[cfg(test)]
    fn before_lock(&self);
}

/// The operating system's credential store: Credential Manager or the login keychain.
#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
pub(crate) struct OsKeyVault;

/// Keychain ties an item to the program's signature, and released macOS builds are not signed,
/// so each update would ask for access: on macOS the credential store waits for the setting.
/// Debug builds wait too, so test runs never write to the developer's real store.
#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
const OS_VAULT_ON_BY_DEFAULT: bool =
    vault_on_by_default(cfg!(target_os = "windows"), cfg!(debug_assertions));

/// The credential store is on when the setting is unset only on a Windows release build.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(crate) const fn vault_on_by_default(windows: bool, debug_build: bool) -> bool {
    windows && !debug_build
}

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

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn map_keyring_get(res: keyring_core::Result<String>) -> Result<Option<String>, String> {
    match res {
        Ok(value) => Ok(Some(value)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        // The store's messages name the failure, never the stored bytes.
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn map_keyring_delete(res: keyring_core::Result<()>) -> Result<(), String> {
    match res {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(all(not(test), any(target_os = "macos", target_os = "windows")))]
impl KeyVault for OsKeyVault {
    fn get(&self, entry: &str) -> Result<Option<String>, String> {
        map_keyring_get(os_entry(entry).and_then(|e| e.get_password()))
    }

    fn set(&self, entry: &str, value: &str) -> Result<(), String> {
        os_entry(entry)
            .and_then(|e| e.set_password(value))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, entry: &str) -> Result<(), String> {
        map_keyring_delete(os_entry(entry).and_then(|e| e.delete_credential()))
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
    /// The credential store and the key file held different keys; the one that opens the store
    /// stayed and the other went.
    Conflict(KeySource),
    /// The key moved from the credential store into the key file, as the setting asks.
    MovedToKeyFile,
    /// The key could not be copied into the key file, so it stays in the credential store.
    MoveFailed(String),
    /// The key is in the key file, but its old credential-store entry could not be removed.
    EntryKept(String),
    /// The 2 places hold different keys and no sealed store file shows which one opens it (it is
    /// absent, empty or damaged), so both stay.
    BothKept,
}

pub(crate) struct ResolvedKey {
    pub(crate) key: StoreKey,
    pub(crate) notices: Vec<Notice>,
}

static FALLBACK_REPORTED: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
pub(crate) async fn load(
    store: &Path,
    vault: Option<Arc<dyn KeyVault>>,
) -> Result<StoreKey, AgentError> {
    open(store, vault).await.map(|(_, key)| key)
}

/// [`CREDENTIAL_STORE_ENV`] read strictly: a value that is neither on nor off is an error, not a
/// silent default.
fn credential_store_on(on_by_default: bool) -> Result<bool, AgentError> {
    let raw = std::env::var_os(CREDENTIAL_STORE_ENV).unwrap_or_default();
    match raw.to_string_lossy().trim().to_ascii_lowercase().as_str() {
        "" => Ok(on_by_default),
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(AgentError::Config(format!(
            "{CREDENTIAL_STORE_ENV} must be on or off (1, true, yes, on, 0, false, no or off)"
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
            Notice::MovedToKeyFile => tracing::info!(
                "moved the token store key from the credential store into its key file, as the setting asks"
            ),
            Notice::MoveFailed(reason) => tracing::warn!(
                %reason,
                "the token store key could not be moved into its key file, so it stays in the credential store"
            ),
            Notice::EntryKept(reason) => tracing::warn!(
                %reason,
                "the token store key is in its key file, but its old credential store entry could not be removed"
            ),
            Notice::BothKept => tracing::warn!(
                "the credential store and the key file hold different token store keys, and no sealed token store file shows which opens it; both were kept"
            ),
            Notice::Conflict(source) => tracing::warn!(
                opened_with = ?source,
                "the credential store and the key file hold different token store keys; the one that opens the store was kept"
            ),
        }
    }
}

#[cfg(test)]
pub(crate) fn resolve(
    store: &Path,
    vault: Option<&dyn KeyVault>,
    in_use: bool,
) -> Result<ResolvedKey, AgentError> {
    resolve_with(store, vault, in_use, write_key_file)
}

/// How a key is written to the key file when it moves there; tests pass one that goes wrong.
pub(crate) type WriteKeyFile = fn(&Path, &StoreKey) -> Result<(), AgentError>;

/// Where a key can live, and which of the 2 places the setting uses.
struct Places<'a> {
    path: &'a StorePath,
    vault: Option<&'a dyn KeyVault>,
    entry: &'a str,
    key_path: &'a Path,
    in_use: bool,
    write_file: WriteKeyFile,
}

impl Places<'_> {
    fn stored_key(&self) -> Result<Option<StoreKey>, String> {
        let Some(vault) = self.vault else {
            return Ok(None);
        };
        vault
            .get(self.entry)?
            .map(|raw| {
                decode_store_key(raw.trim()).map_err(|_| {
                    "the credential store's entry is not a token store key".to_string()
                })
            })
            .transpose()
    }

    fn resolve(&self) -> Result<ResolvedKey, AgentError> {
        let store = &self.path.target;
        let file = read_key_file(self.key_path)?;
        let stored = match self.stored_key() {
            Ok(stored) => stored,
            Err(reason) if self.in_use => {
                self.path.check()?;
                let key = file_key_or_new(store, self.key_path, file, &unreadable(&reason))?;
                return Ok(ResolvedKey {
                    key,
                    notices: vec![Notice::Fallback(reason)],
                });
            }
            // With the vault off, a failed lookup cannot prevent reading an existing file.
            Err(reason) => {
                if file.is_none() {
                    refuse_if_sealed(store, self.key_path, &unreadable(&reason))?;
                }
                None
            }
        };
        self.choose_key(stored, file)
    }

    fn choose_key(
        &self,
        stored: Option<StoreKey>,
        file_key: Option<StoreKey>,
    ) -> Result<ResolvedKey, AgentError> {
        let mut notices = Vec::new();
        let store = &self.path.target;
        let key = match (stored, file_key) {
            (None, None) => return self.new_key(store),
            (Some(stored), Some(file)) if stored != file => {
                // Another process may seal with either key before this one does, so only a sealed
                // store that opens with one of them lets the other go.
                let Some(envelope) = sealed_envelope(store)? else {
                    notices.push(Notice::BothKept);
                    let key = if self.in_use { stored } else { file };
                    return Ok(ResolvedKey { key, notices });
                };
                let (key, source) = self.pick_opening_key(store, &envelope, stored, file)?;
                notices.push(Notice::Conflict(source));
                key
            }
            (Some(key), _) | (None, Some(key)) => key,
        };
        self.settle(key, stored, file_key, &mut notices)?;
        Ok(ResolvedKey { key, notices })
    }

    fn new_key(&self, store: &Path) -> Result<ResolvedKey, AgentError> {
        let mut notices = Vec::new();
        refuse_if_sealed(store, self.key_path, &no_key_anywhere(self.vault.is_some()))?;
        let key: StoreKey = rand::random();
        let mut in_file = !self.in_use;
        if let (true, Some(vault)) = (self.in_use, self.vault) {
            self.path.check()?;
            if let Err(reason) = store_and_confirm(vault, self.entry, &key) {
                notices.push(Notice::Fallback(reason));
                in_file = true;
            }
        }
        if in_file {
            self.path.check()?;
            write_key_file(self.key_path, &key)?;
        }
        Ok(ResolvedKey { key, notices })
    }

    fn copy_and_confirm(&self, key: &StoreKey) -> Result<(), Notice> {
        if self.in_use {
            self.vault
                .map_or_else(
                    || Err("no credential store".to_string()),
                    |vault| store_and_confirm(vault, self.entry, key),
                )
                .map_err(Notice::Fallback)
        } else {
            (self.write_file)(self.key_path, key)
                .and_then(|()| confirm_key_file(self.key_path, key))
                .map_err(|e| Notice::MoveFailed(e.to_string()))
        }
    }

    /// Leaves `key` in the place the setting uses and nowhere else. The other place held the same
    /// key or a stale one. A copy that fails (or does not read back) changes nothing, so the
    /// original stays where it was and the next open tries again.
    fn settle(
        &self,
        key: StoreKey,
        stored: Option<StoreKey>,
        file: Option<StoreKey>,
        notices: &mut Vec<Notice>,
    ) -> Result<(), AgentError> {
        let (here, there) = if self.in_use {
            (stored, file)
        } else {
            (file, stored)
        };
        if here != Some(key) {
            self.path.check()?;
            if let Err(notice) = self.copy_and_confirm(&key) {
                notices.push(notice);
                return Ok(());
            }
            notices.push(if self.in_use {
                Notice::Migrated
            } else {
                Notice::MovedToKeyFile
            });
        }
        if there.is_some() {
            // The directory may have moved whilst the vault confirmed the copy.
            self.path.check()?;
            if let Err(notice) = self.retire_other_key() {
                notices.push(notice);
            }
        }
        Ok(())
    }

    fn retire_other_key(&self) -> Result<(), Notice> {
        if self.in_use {
            std::fs::remove_file(self.key_path).map_err(|e| Notice::KeyFileKept(e.to_string()))
        } else {
            self.vault
                .map_or(Ok(()), |vault| vault.delete(self.entry))
                .map_err(Notice::EntryKept)
        }
    }

    /// With 2 different keys, the one that opens the sealed store.
    fn pick_opening_key(
        &self,
        store: &Path,
        envelope: &TokenStoreEnvelope,
        stored: StoreKey,
        file: StoreKey,
    ) -> Result<(StoreKey, KeySource), AgentError> {
        if decrypt_token_cache(&stored, envelope).is_ok() {
            Ok((stored, KeySource::CredentialStore))
        } else if decrypt_token_cache(&file, envelope).is_ok() {
            Ok((file, KeySource::KeyFile))
        } else {
            let (store, key_path) = (store.display(), self.key_path.display());
            Err(AgentError::AuthFailed(format!(
                "the credential store entry {entry} and {key_path} hold different token store \
                 keys, and neither opens {store}; nothing was changed. To keep the data, put back \
                 a copy of {store} that one of them opens. To start again, delete {store} and \
                 {key_path}, remove the credential store entry named {entry} under the service \
                 '{ENTRY_SERVICE}', and sign in again",
                entry = self.entry
            )))
        }
    }
}

/// Saves `key` under `entry`, then reads it back: only an equal read-back counts as stored.
fn store_and_confirm(vault: &dyn KeyVault, entry: &str, key: &StoreKey) -> Result<(), String> {
    vault.set(entry, &encode(key))?;
    match vault.get(entry)?.map(|raw| decode_store_key(raw.trim())) {
        Some(Ok(read)) if read == *key => Ok(()),
        _ => Err("the credential store did not return the key it was given".to_string()),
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

fn no_key_anywhere(has_credential_store: bool) -> String {
    let places = if has_credential_store {
        "the credential store has no entry for this path either"
    } else {
        "there is no key file"
    };
    format!(
        "{places}; if the folder was moved or renamed, move it back; otherwise delete the store          and sign in again"
    )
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
         it. {cause}",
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

/// Only a file that reads back as `key` counts as written.
fn confirm_key_file(key_path: &Path, key: &StoreKey) -> Result<(), AgentError> {
    match read_key_file(key_path)? {
        Some(read) if read == *key => Ok(()),
        _ => Err(AgentError::Io(format!(
            "{} did not read back as the key written to it",
            key_path.display()
        ))),
    }
}

fn encode(key: &StoreKey) -> String {
    base64::engine::general_purpose::STANDARD.encode(key)
}

#[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
mod keyring_map_tests {
    use super::{map_keyring_delete, map_keyring_get};

    #[test]
    fn map_keyring_helpers_cover_ok_no_entry_and_error() {
        assert_eq!(
            map_keyring_get(Ok("k".to_string())),
            Ok(Some("k".to_string()))
        );
        assert_eq!(map_keyring_get(Err(keyring_core::Error::NoEntry)), Ok(None));
        let get_err = map_keyring_get(Err(keyring_core::Error::NoDefaultStore)).unwrap_err();
        assert!(!get_err.is_empty());

        assert_eq!(map_keyring_delete(Ok(())), Ok(()));
        assert_eq!(
            map_keyring_delete(Err(keyring_core::Error::NoEntry)),
            Ok(())
        );
        let del_err = map_keyring_delete(Err(keyring_core::Error::NoDefaultStore)).unwrap_err();
        assert!(!del_err.is_empty());
    }
}
