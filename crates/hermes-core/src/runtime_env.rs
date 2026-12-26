//! Poison-safe in-process environment override store.
//!
//! Calling `std::env::set_var` or `std::env::remove_var` in a multi-threaded
//! process is undefined behaviour on POSIX and `unsafe` in Rust 2024. Production
//! code stores runtime overrides here instead, falling back to `std::env::var_os`
//! when a key has no in-process override.

use std::collections::HashMap;
use std::env::VarError;
use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

#[derive(Clone, Debug, PartialEq, Eq)]
struct OverrideEntry {
    version: u64,
    value: Option<OsString>,
}

#[derive(Default)]
struct KeyOverrides {
    base: Option<OverrideEntry>,
    scoped: Vec<OverrideEntry>,
}

impl KeyOverrides {
    fn effective(&self) -> Option<&Option<OsString>> {
        let best_scoped = self.scoped.iter().max_by_key(|e| e.version);
        match (&self.base, best_scoped) {
            (Some(b), Some(s)) => Some(if s.version > b.version {
                &s.value
            } else {
                &b.value
            }),
            (Some(b), None) => Some(&b.value),
            (None, Some(s)) => Some(&s.value),
            (None, None) => None,
        }
    }

    fn is_empty(&self) -> bool {
        self.base.is_none() && self.scoped.is_empty()
    }
}

type OverrideMap = HashMap<OsString, KeyOverrides>;

static OVERRIDES: OnceLock<RwLock<OverrideMap>> = OnceLock::new();
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

fn store() -> &'static RwLock<OverrideMap> {
    OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn next_version() -> u64 {
    NEXT_VERSION.fetch_add(1, Ordering::Relaxed)
}

fn normalize_key(key: &OsStr) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let mut wide = Vec::new();
        let mut buf = [0u16; 2];
        for decoded in char::decode_utf16(key.encode_wide()) {
            match decoded {
                Ok(ch) => {
                    // Windows compares names without multi-character case expansions.
                    let mut upper = ch.to_uppercase();
                    let first = upper.next().unwrap_or(ch);
                    let folded = if upper.next().is_none() { first } else { ch };
                    wide.extend_from_slice(folded.encode_utf16(&mut buf));
                }
                Err(unpaired) => wide.push(unpaired.unpaired_surrogate()),
            }
        }
        OsString::from_wide(&wide)
    }
    #[cfg(not(windows))]
    {
        key.to_os_string()
    }
}

fn effective_entry<'a>(map: &'a OverrideMap, norm: &OsStr) -> Option<&'a Option<OsString>> {
    map.get(norm).and_then(KeyOverrides::effective)
}

/// Reads `key` from the in-process override store first, falling back to `std::env::var_os`.
/// A tombstone (`None`) returns `None` even if the process environment has `key`.
#[must_use]
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    let raw = key.as_ref();
    let norm = normalize_key(raw);
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = effective_entry(&guard, &norm) {
        return entry.clone();
    }
    drop(guard);
    std::env::var_os(raw)
}

/// Reads `key` as UTF-8 from the in-process override store first, falling back to `std::env::var`.
pub fn var(key: impl AsRef<OsStr>) -> Result<String, VarError> {
    match var_os(key) {
        Some(val) => val.into_string().map_err(VarError::NotUnicode),
        None => Err(VarError::NotPresent),
    }
}

/// Sets an in-process override for `key` without mutating the OS process environment.
pub fn set(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let val = value.as_ref().to_os_string();
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.entry(norm).or_default().base = Some(OverrideEntry {
        version: next_version(),
        value: Some(val),
    });
}

/// Records a removal tombstone for `key` so subsequent [`var`] / [`var_os`] calls see it as absent.
pub fn remove(key: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.entry(norm).or_default().base = Some(OverrideEntry {
        version: next_version(),
        value: None,
    });
}

/// Clears any in-process override or tombstone for `key`, restoring pass-through to `std::env`.
pub fn clear_override(key: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.remove(&norm);
}

/// Atomically sets `key` to `value` if it is currently absent or blank (whitespace-only).
/// Returns `true` if the override was written.
pub fn set_if_blank(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> bool {
    set_default(key.as_ref(), value.as_ref(), true)
}

/// Sets a default only if the key is absent. An explicit empty value wins.
pub fn set_if_absent(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> bool {
    set_default(key.as_ref(), value.as_ref(), false)
}

fn set_default(raw: &OsStr, value: &OsStr, replace_blank: bool) -> bool {
    let norm = normalize_key(raw);
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    let current = match effective_entry(&guard, &norm) {
        Some(entry) => entry.clone(),
        None => std::env::var_os(raw),
    };
    if current.is_none_or(|v| replace_blank && v.to_str().is_some_and(|s| s.trim().is_empty())) {
        guard.entry(norm).or_default().base = Some(OverrideEntry {
            version: next_version(),
            value: Some(value.to_os_string()),
        });
        true
    } else {
        false
    }
}

/// Snapshots only the overrides and tombstones explicitly listed by the caller.
#[must_use]
pub fn snapshot_for_child(allowed_keys: &[&str]) -> Vec<(OsString, Option<OsString>)> {
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for &key in allowed_keys {
        let norm = normalize_key(OsStr::new(key));
        if let Some(entry) = effective_entry(&guard, &norm) {
            out.push((OsString::from(key), entry.clone()));
        }
    }
    out
}

/// Publishes a batch of overrides and tombstones under one write lock.
pub fn apply_batch<I, K, V>(updates: I)
where
    I: IntoIterator<Item = (K, Option<V>)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    // An iterator may read this store or panic. Finish evaluating it before any write.
    let updates: Vec<_> = updates
        .into_iter()
        .map(|(key, value)| {
            (
                normalize_key(key.as_ref()),
                value.map(|v| v.as_ref().to_owned()),
            )
        })
        .collect();
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    for (norm, value) in updates {
        guard.entry(norm).or_default().base = Some(OverrideEntry {
            version: next_version(),
            value,
        });
    }
}

/// Removes only its own override on drop, preserving newer writes and other guards.
pub struct ScopedOverride {
    norm_key: OsString,
    version: u64,
}

impl ScopedOverride {
    /// Sets `key` to `value` until the returned guard is dropped.
    #[must_use]
    pub fn set(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        let norm_key = normalize_key(key.as_ref());
        let val = value.as_ref().to_os_string();
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        let version = next_version();
        guard
            .entry(norm_key.clone())
            .or_default()
            .scoped
            .push(OverrideEntry {
                version,
                value: Some(val),
            });
        Self { norm_key, version }
    }
}

impl Drop for ScopedOverride {
    fn drop(&mut self) {
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = guard.get_mut(&self.norm_key) {
            slot.scoped.retain(|entry| entry.version != self.version);
            if slot.is_empty() {
                guard.remove(&self.norm_key);
            }
        }
    }
}

/// Applies allowlisted in-process override deltas and tombstones onto a child
/// [`std::process::Command`] without clearing inherited OS environment variables.
pub fn apply_to_command(cmd: &mut std::process::Command, allowed_keys: &[&str]) {
    for (key, value) in snapshot_for_child(allowed_keys) {
        match value {
            Some(val) => {
                cmd.env(key, val);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
}

/// Clears the child [`std::process::Command`]'s inherited OS environment and
/// populates strictly the keys listed in `allowed_keys` using [`var_os`]
/// (honouring in-process overrides and tombstones so unlisted OS or runtime
/// secrets are never inherited).
pub fn apply_allowlisted_to_command(cmd: &mut std::process::Command, allowed_keys: &[&str]) {
    cmd.env_clear();
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    for &key in allowed_keys {
        let norm = normalize_key(OsStr::new(key));
        let current = effective_entry(&guard, &norm)
            .cloned()
            .unwrap_or_else(|| std::env::var_os(key));
        if let Some(val) = current {
            cmd.env(key, val);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_remove_tombstone_and_clear_override_precedence() {
        let key = "HERMES_RUNTIME_ENV_TEST_PRECEDENCE_KEY";
        clear_override(key);
        assert_eq!(var(key), Err(VarError::NotPresent));
        assert!(var_os(key).is_none());

        assert!(set_if_absent(key, ""));
        assert!(!set_if_absent(key, "replacement"));
        assert_eq!(var(key).as_deref(), Ok(""));

        set(key, "alpha");
        assert_eq!(var(key).as_deref(), Ok("alpha"));
        assert_eq!(var_os(key), Some(OsString::from("alpha")));

        assert!(!set_if_blank(key, "beta"));
        assert_eq!(var(key).as_deref(), Ok("alpha"));

        set(key, "   ");
        assert!(set_if_blank(key, "beta"));
        assert_eq!(var(key).as_deref(), Ok("beta"));

        remove(key);
        assert_eq!(var(key), Err(VarError::NotPresent));
        assert!(var_os(key).is_none());
        assert!(set_if_blank(key, "gamma"));
        assert_eq!(var(key).as_deref(), Ok("gamma"));

        clear_override(key);
        assert_eq!(var(key), Err(VarError::NotPresent));
    }

    #[test]
    fn failed_batch_never_publishes_a_partial_profile() {
        let key = "HERMES_RUNTIME_ENV_BATCH_INPUT";
        let _guard = ScopedOverride::set(key, "previous");
        let result = std::panic::catch_unwind(|| {
            apply_batch([1, 2].into_iter().map(|i| {
                assert_eq!(i, 1, "synthetic input failure");
                (key, Some("partial"))
            }));
        });
        assert!(result.is_err());
        assert_eq!(var(key).as_deref(), Ok("previous"));
    }

    #[cfg(unix)]
    #[test]
    fn a_non_unicode_value_is_not_blank() {
        use std::os::unix::ffi::OsStringExt;
        let key = "HERMES_RUNTIME_ENV_OS_VALUE";
        let value = OsString::from_vec(vec![0xff]);
        let _guard = ScopedOverride::set(key, &value);
        assert!(!set_if_blank(key, "replacement"));
        assert_eq!(var_os(key), Some(value));
    }

    #[test]
    fn snapshot_and_strict_allowlist_command_block_unlisted_os_and_runtime_secrets() {
        let allowed = "HERMES_RUNTIME_ENV_TEST_ALLOWED";
        let tomb = "HERMES_RUNTIME_ENV_TEST_TOMBSTONE";
        let secret = "HERMES_RUNTIME_ENV_TEST_SECRET_KEY";
        set(allowed, "1");
        remove(tomb);
        set(secret, "sk-must-not-leak");

        let snap = snapshot_for_child(&[allowed, tomb, "HERMES_RUNTIME_ENV_TEST_UNSET"]);
        assert_eq!(
            snap,
            vec![
                (OsString::from(allowed), Some(OsString::from("1"))),
                (OsString::from(tomb), None),
            ]
        );

        let mut delta_cmd = std::process::Command::new("echo");
        apply_to_command(&mut delta_cmd, &[allowed, tomb]);
        let envs: Vec<_> = delta_cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new(allowed), Some(OsStr::new("1")))));
        assert!(envs.contains(&(OsStr::new(tomb), None)));
        assert!(!envs.iter().any(|(k, _)| *k == OsStr::new(secret)));

        // Verify an actual inherited OS variable (PATH) is excluded when env_clear() is applied.
        assert!(std::env::var_os("PATH").is_some());
        let mut strict_cmd = std::process::Command::new("echo");
        apply_allowlisted_to_command(&mut strict_cmd, &[allowed, tomb]);
        let strict_envs: Vec<_> = strict_cmd.get_envs().collect();
        assert_eq!(
            strict_envs,
            vec![(OsStr::new(allowed), Some(OsStr::new("1")))]
        );
        assert!(!strict_envs.iter().any(|(k, _)| *k == OsStr::new("PATH")));

        clear_override(allowed);
        clear_override(tomb);
        clear_override(secret);
    }

    #[test]
    fn concurrent_updates_and_poisoned_lock_recovery_work() {
        let key = "HERMES_RUNTIME_ENV_TEST_CONCURRENT";
        let handles: Vec<_> = (0..4)
            .map(|i| {
                std::thread::spawn(move || {
                    for j in 0..25 {
                        set(key, format!("{i}-{j}"));
                        let _ = var(key);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert!(var(key).is_ok());

        let before = var_os(key);
        let _ = std::panic::catch_unwind(|| {
            let _guard = store().write().unwrap();
            panic!("intentional poison");
        });
        assert!(store().is_poisoned());
        assert_eq!(var_os(key), before);
        set(key, "recovered");
        assert_eq!(var(key).as_deref(), Ok("recovered"));
        store().clear_poison();
        clear_override(key);
    }

    #[test]
    fn scoped_override_handles_out_of_order_drops_concurrent_writes_and_batch() {
        let k1 = "HERMES_RUNTIME_ENV_TEST_SCOPED_1";
        let k2 = "HERMES_RUNTIME_ENV_TEST_SCOPED_2";
        clear_override(k1);
        clear_override(k2);

        // Out-of-order drop: outer drops first, inner drops second -> never restores outer's stale value.
        let outer = ScopedOverride::set(k1, "outer");
        let inner = ScopedOverride::set(k1, "inner");
        assert_eq!(var(k1).as_deref(), Ok("inner"));
        drop(outer);
        assert_eq!(var(k1).as_deref(), Ok("inner"));
        drop(inner);
        assert_eq!(var(k1), Err(VarError::NotPresent));

        // Dropping an older ScopedOverride must NOT clobber a newer concurrent write.
        {
            let _older = ScopedOverride::set(k1, "older");
            set(k1, "newer-concurrent-write");
        }
        assert_eq!(var(k1).as_deref(), Ok("newer-concurrent-write"));

        apply_batch([(k1, Some("profile-a")), (k2, Some("mode-a"))]);
        assert_eq!(var(k1).as_deref(), Ok("profile-a"));
        assert_eq!(var(k2).as_deref(), Ok("mode-a"));

        apply_batch([(k1, Some("profile-b")), (k2, None::<&str>)]);
        assert_eq!(var(k1).as_deref(), Ok("profile-b"));
        assert_eq!(var(k2), Err(VarError::NotPresent));

        // Repeated permanent writes stay O(1) (base overwritten, scoped stays empty).
        for i in 0..200 {
            set(k1, format!("v-{i}"));
        }
        {
            let guard = store().read().unwrap_or_else(|e| e.into_inner());
            let slot = guard.get(&normalize_key(OsStr::new(k1))).unwrap();
            assert!(slot.scoped.is_empty());
            assert_eq!(
                slot.base.as_ref().unwrap().value,
                Some(OsString::from("v-199"))
            );
        }

        // Verify effective() selects the highest version even if scoped entries are reversed.
        let reversed = KeyOverrides {
            base: Some(OverrideEntry {
                version: 5,
                value: Some(OsString::from("base")),
            }),
            scoped: vec![
                OverrideEntry {
                    version: 10,
                    value: Some(OsString::from("newer")),
                },
                OverrideEntry {
                    version: 7,
                    value: Some(OsString::from("older")),
                },
            ],
        };
        assert_eq!(reversed.effective(), Some(&Some(OsString::from("newer"))));

        clear_override(k1);
        clear_override(k2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_normalize_key_preserves_unpaired_surrogates_and_folds_unicode() {
        use std::os::windows::ffi::OsStringExt;
        let k_a = OsString::from_wide(&[0xD800, b'a' as u16]);
        let k_b = OsString::from_wide(&[0xD801, b'a' as u16]);
        assert_ne!(normalize_key(&k_a), normalize_key(&k_b));
        assert_ne!(
            normalize_key(OsStr::new("ß")),
            normalize_key(OsStr::new("SS"))
        );
        assert_eq!(
            normalize_key(&OsString::from_wide(&[0xD800, 0x00E9])), // é
            normalize_key(&OsString::from_wide(&[0xD800, 0x00C9]))  // É
        );
    }
}
