// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use hermes_core::AgentError;
use sha2::{Digest, Sha256};

use super::{
    credential_store_on, read_key_file, report, sealed_envelope, write_key_file, KeyVault, Notice,
    Places, ResolvedKey, StoreKey, WriteKeyFile, FALLBACK_REPORTED,
};
use crate::{decode_store_key, decrypt_token_cache, lock_store_file, TOKEN_STORE_KEY_ENV};

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AgentError> + Send + 'static,
) -> Result<T, AgentError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| AgentError::Io(e.to_string()))?
}

enum Lookup {
    Ready(StoreKey),
    NeedsLock {
        legacy: Option<KeyLocations>,
        in_use: bool,
    },
}

/// Use the same target for the key, the lock and the token file.
pub(crate) async fn open(
    store: &Path,
    vault: Option<Arc<dyn KeyVault>>,
) -> Result<(Arc<StorePath>, StoreKey), AgentError> {
    let original = store.to_path_buf();
    let (path, lookup) = blocking(move || StorePath::prepare(original, vault)).await?;
    let (legacy, in_use) = match lookup {
        Lookup::Ready(key) => return Ok((path, key)),
        Lookup::NeedsLock { legacy, in_use } => (legacy, in_use),
    };
    let lock = path.acquire_lock().await?;
    // The lock goes with the lookup: if this future is dropped, the lookup still runs to its end,
    // and nothing else may open the store until it has.
    let (path, resolved) = blocking(move || {
        let _lock = lock;
        path.check()?;
        let resolved =
            resolve_pinned(&path, legacy, path.vault.as_deref(), in_use, write_key_file)?;
        path.check()?;
        Ok((path, resolved))
    })
    .await?;
    report(&resolved.notices, &FALLBACK_REPORTED);
    Ok((path, resolved.key))
}

pub(crate) struct StorePath {
    original: PathBuf,
    pub(crate) target: PathBuf,
    directory: OnceLock<hermes_config::FileIdentity>,
    present: AtomicBool,
    vault: Option<Arc<dyn KeyVault>>,
}

impl StorePath {
    fn prepare(
        original: PathBuf,
        vault: Option<Arc<dyn KeyVault>>,
    ) -> Result<(Arc<Self>, Lookup), AgentError> {
        let path = Arc::new(Self::resolve(original, vault)?);
        let lookup = path.lookup()?;
        if matches!(lookup, Lookup::Ready(_)) {
            path.check()?;
        }
        Ok((path, lookup))
    }

    fn resolve(original: PathBuf, vault: Option<Arc<dyn KeyVault>>) -> std::io::Result<Self> {
        let target = write_target(&original)?;
        let directory = target.parent().and_then(hermes_config::file_identity);
        Ok(Self {
            original,
            present: AtomicBool::new(target.try_exists()?),
            vault,
            target,
            directory: directory.map(OnceLock::from).unwrap_or_default(),
        })
    }

    fn lookup(&self) -> Result<Lookup, AgentError> {
        if let Ok(raw) = std::env::var(TOKEN_STORE_KEY_ENV) {
            return decode_store_key(raw.trim()).map(Lookup::Ready);
        }
        let legacy = KeyLocations::legacy(&self.original);
        let in_use = match &self.vault {
            Some(vault) => credential_store_on(vault.on_by_default())?,
            None => false,
        };
        if !in_use {
            if let Some(key) = self.available_file_key(legacy.as_ref())? {
                return Ok(Lookup::Ready(key));
            }
        }
        Ok(Lookup::NeedsLock { legacy, in_use })
    }

    fn has_entry(&self, entry: &str) -> bool {
        self.vault
            .as_ref()
            .is_some_and(|vault| matches!(vault.get(entry), Ok(Some(_))))
    }

    fn available_file_key(
        &self,
        legacy: Option<&KeyLocations>,
    ) -> Result<Option<StoreKey>, AgentError> {
        let store = &self.target;
        // The key file is where the key belongs, and an existing one with nothing in the
        // credential store to move or clear never changes: read it without writing or waiting
        // for the lock, so a read-only folder still opens.
        if let Some(key) = read_key_file(&store.with_extension("key"))? {
            if !self.has_entry(&entry_digest(store)) {
                let opened = legacy.and_then(|old| {
                    opening_legacy_key(store, old, self.vault.as_deref(), Some(key))
                });
                return Ok(Some(opened.unwrap_or(key)));
            }
        }
        let Some(legacy) = legacy else {
            return Ok(None);
        };
        // A link can outlive its old store. Its key must open this one.
        let Some(file) = read_key_file(&legacy.key_path).transpose() else {
            return Ok(None);
        };
        if self.has_entry(&legacy.entry) || self.has_entry(&entry_digest(store)) {
            return Ok(None);
        }
        let key = file?;
        Ok(sealed_envelope(store)?
            .filter(|sealed| decrypt_token_cache(&key, sealed).is_ok())
            .map(|_| key))
    }

    pub(super) fn check(&self) -> Result<(), AgentError> {
        // An explicit key permits creating the directory on the first save.
        let same_directory = match self.target.parent().and_then(hermes_config::file_identity) {
            Some(current) => self.directory.get_or_init(|| current).same_file(&current),
            None => self.directory.get().is_none(),
        };
        if !same_directory || write_target(&self.original)? != self.target {
            return Err(AgentError::Config(
                "Token store link changed. Reopen the store before saving.".to_string(),
            ));
        }
        Ok(())
    }

    // Recheck the pinned target on the blocking thread that first uses the lock.
    async fn acquire_lock(self: &Arc<Self>) -> Result<std::fs::File, AgentError> {
        let path = Arc::clone(self);
        let linked = blocking(move || {
            path.check()?;
            Ok(is_linked_store(&path.original))
        })
        .await?;
        #[cfg(test)]
        if let Some(vault) = &self.vault {
            vault.before_lock();
        }
        if linked {
            Ok(crate::lock_resolved_store(&self.target).await?)
        } else {
            lock_store_file(&self.target).await
        }
    }

    pub(crate) async fn lock(self: &Arc<Self>) -> Result<std::fs::File, AgentError> {
        let lock = self.acquire_lock().await?;
        let path = Arc::clone(self);
        blocking(move || {
            path.check()?;
            Ok(lock)
        })
        .await
    }

    fn key_available(&self, key: &StoreKey) -> Result<bool, AgentError> {
        if let Ok(raw) = std::env::var(TOKEN_STORE_KEY_ENV) {
            return Ok(decode_store_key(raw.trim())? == *key);
        }
        Ok(
            read_key_file(&self.target.with_extension("key"))? == Some(*key)
                || optional_vault_key(self.vault.as_deref(), &entry_digest(&self.target))
                    == Some(*key),
        )
    }

    fn unchanged(&self, format: crate::CacheFormat) -> Result<bool, AgentError> {
        use crate::CacheFormat;
        Ok(match format {
            CacheFormat::Missing => {
                !self.present.load(Ordering::Acquire) && !self.target.try_exists()?
            }
            CacheFormat::Empty(raw) | CacheFormat::Plaintext(raw) => {
                std::fs::read(&self.target)? == raw.as_bytes()
            }
            CacheFormat::Sealed => self.target.try_exists()?,
        })
    }

    pub(crate) fn save(
        &self,
        content: &[u8],
        key: &StoreKey,
        format: crate::CacheFormat,
    ) -> Result<(), AgentError> {
        use crate::CacheFormat;
        let changed = || {
            AgentError::Config(
                "Token store or key changed. Reopen the store before saving.".to_string(),
            )
        };
        if !matches!(format, CacheFormat::Sealed) && !self.key_available(key)? {
            return Err(changed());
        }
        // A credential store lookup can block whilst the directory or file changes.
        self.check()?;
        if !self.unchanged(format)? {
            return Err(changed());
        }
        hermes_config::atomic_write_owner_only_in_existing_dir(&self.target, content)
            .map_err(|e| AgentError::Io(e.to_string()))?;
        self.present.store(true, Ordering::Release);
        Ok(())
    }
}

// Pin the directory used for key lookup, including links in parent directories.
pub(crate) fn write_target(store: &Path) -> std::io::Result<PathBuf> {
    let target = hermes_config::resolve_credential_link_target(store)?;
    with_resolved_parent(&target)
}

fn with_resolved_parent(path: &Path) -> std::io::Result<PathBuf> {
    let full = std::path::absolute(path)?;
    // An explicit key allows opening a store before its directory exists.
    for dir in full.ancestors().skip(1) {
        match std::fs::canonicalize(dir) {
            Ok(base) => {
                let tail = full.strip_prefix(dir).map_err(std::io::Error::other)?;
                return Ok(base.join(tail));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(full)
}

fn full_store_path(path: &Path) -> PathBuf {
    with_resolved_parent(path)
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn is_linked_store(store: &Path) -> bool {
    hermes_config::resolve_symlink_target(store) != store
}

fn entry_digest(full: &Path) -> String {
    let digest = Sha256::digest(full.as_os_str().as_encoded_bytes());
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// The credential-store entry for the store at `store`: a digest of its full path, so 2
/// profiles or installations never share an entry and one store always finds its own.
#[cfg(test)]
pub(crate) fn entry_name(store: &Path) -> String {
    let target = write_target(store).unwrap_or_else(|_| full_store_path(store));
    entry_digest(&target)
}

/// The entry used before a store path was resolved through a symbolic link.
#[cfg(all(test, unix))]
pub(crate) fn legacy_entry_name(store: &Path) -> String {
    entry_digest(&full_store_path(store))
}

struct KeyLocations {
    key_path: PathBuf,
    entry: String,
}

impl KeyLocations {
    fn at(store: &Path) -> Self {
        Self {
            key_path: store.with_extension("key"),
            entry: entry_digest(store),
        }
    }

    fn legacy(store: &Path) -> Option<Self> {
        is_linked_store(store).then(|| Self::at(&full_store_path(store)))
    }
}

#[cfg(test)]
pub(crate) fn resolve_with(
    store: &Path,
    vault: Option<&dyn KeyVault>,
    in_use: bool,
    write_file: WriteKeyFile,
) -> Result<ResolvedKey, AgentError> {
    resolve_pinned(
        &StorePath::resolve(store.to_path_buf(), None)?,
        KeyLocations::legacy(store),
        vault,
        in_use,
        write_file,
    )
}

/// The caller holds the target's lock. Never resolve a different store whilst migrating its key.
fn resolve_pinned(
    path: &StorePath,
    legacy: Option<KeyLocations>,
    vault: Option<&dyn KeyVault>,
    in_use: bool,
    write_file: WriteKeyFile,
) -> Result<ResolvedKey, AgentError> {
    let store = &path.target;
    let target = KeyLocations::at(store);
    let places = Places {
        path,
        vault,
        entry: &target.entry,
        key_path: &target.key_path,
        in_use,
        write_file,
    };
    let result = places.resolve();
    let Some(legacy) = legacy else {
        return result;
    };

    let current = match &result {
        Ok(resolved) => Some(resolved.key),
        Err(AgentError::AuthFailed(_)) => None,
        Err(_) => return result,
    };
    let Some(key) = opening_legacy_key(store, &legacy, vault, current) else {
        return result;
    };
    let mut resolved = ResolvedKey {
        key,
        notices: Vec::new(),
    };
    // A failed copy may have left an unusable entry. Leave both locations intact
    // unless we can confirm the destination is empty.
    if result.is_ok() || read_key_file(&target.key_path)?.is_some() {
        return Ok(resolved);
    }
    if places.entry_empty(&mut resolved.notices) {
        places.migrate_legacy_key(&legacy, &mut resolved)?;
    }
    Ok(resolved)
}

fn optional_vault_key(vault: Option<&dyn KeyVault>, entry: &str) -> Option<StoreKey> {
    let raw = vault?.get(entry).ok()??;
    decode_store_key(raw.trim()).ok()
}

fn opening_legacy_key(
    store: &Path,
    legacy: &KeyLocations,
    vault: Option<&dyn KeyVault>,
    current: Option<StoreKey>,
) -> Option<StoreKey> {
    let file = read_key_file(&legacy.key_path).ok().flatten();
    let stored = optional_vault_key(vault, &legacy.entry);
    let mut candidates = file
        .into_iter()
        .chain(stored)
        .filter(|key| Some(*key) != current)
        .peekable();
    candidates.peek()?;
    let envelope = sealed_envelope(store).ok()??;
    candidates.find(|key| decrypt_token_cache(key, &envelope).is_ok())
}

impl Places<'_> {
    fn entry_empty(&self, notices: &mut Vec<Notice>) -> bool {
        let Some(vault) = self.vault else {
            return true;
        };
        match vault.get(self.entry) {
            Ok(None) => true,
            Ok(Some(_)) => false,
            Err(reason) => {
                if self.in_use {
                    notices.push(Notice::Fallback(reason));
                }
                false
            }
        }
    }

    fn migrate_legacy_key(
        &self,
        legacy: &KeyLocations,
        resolved: &mut ResolvedKey,
    ) -> Result<(), AgentError> {
        let key = resolved.key;
        // The link and target can share a sidecar. Remove only a file that predates the copy.
        let original_file = hermes_config::file_identity(&legacy.key_path);
        self.settle(key, None, None, &mut resolved.notices)?;

        let target_key = if self.in_use {
            optional_vault_key(self.vault, self.entry)
        } else {
            read_key_file(self.key_path).ok().flatten()
        };
        if target_key != Some(key) {
            return Ok(());
        }

        if let Some(original) = original_file {
            self.path.check()?;
            legacy.retire_file(original, resolved);
        }
        if let Some(vault) = self.vault {
            if optional_vault_key(Some(vault), &legacy.entry) == Some(key) {
                self.path.check()?;
                if let Err(error) = vault.delete(&legacy.entry) {
                    resolved.notices.push(Notice::EntryKept(error));
                }
            }
        }
        Ok(())
    }
}

impl KeyLocations {
    fn retire_file(&self, original: hermes_config::FileIdentity, resolved: &mut ResolvedKey) {
        let unchanged = hermes_config::file_identity(&self.key_path)
            .is_some_and(|current| current.same_file(&original));
        if unchanged && read_key_file(&self.key_path).ok().flatten() == Some(resolved.key) {
            if let Err(error) = std::fs::remove_file(&self.key_path) {
                resolved
                    .notices
                    .push(Notice::KeyFileKept(error.to_string()));
            }
        }
    }
}
