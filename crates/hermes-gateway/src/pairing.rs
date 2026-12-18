//! DM pairing workflow helpers.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use hermes_config::paths::is_profile_name;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingState {
    Pending,
    Approved,
    Denied,
}

#[derive(Debug, Clone, Default)]
pub struct PairingManager {
    sessions: Arc<RwLock<HashMap<String, PairingState>>>,
}

impl PairingManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request(&self, user_id: impl Into<String>) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.insert(user_id.into(), PairingState::Pending);
        }
    }

    pub fn approve(&self, user_id: &str) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.insert(user_id.to_string(), PairingState::Approved);
        }
    }

    pub fn deny(&self, user_id: &str) {
        if let Ok(mut sessions) = self.sessions.write() {
            sessions.insert(user_id.to_string(), PairingState::Denied);
        }
    }

    pub fn state(&self, user_id: &str) -> Option<PairingState> {
        self.sessions
            .read()
            .ok()
            .and_then(|s| s.get(user_id).cloned())
    }

    /// Return whether `user_id` is explicitly approved in this pairing store.
    #[must_use]
    pub fn is_approved(&self, user_id: &str) -> bool {
        self.state(user_id) == Some(PairingState::Approved)
    }
}

/// Normalize and validate a profile identifier for per-profile pairing lookup.
///
/// Trims surrounding whitespace, lowercases ASCII letters, and enforces the
/// safe profile identifier grammar (`^[a-z0-9][a-z0-9_-]{0,63}$`). Returns
/// `None` for blank, overly long, or unsafe profile identifiers.
#[must_use]
pub fn normalize_profile_id(profile_id: &str) -> Option<String> {
    let normalized = profile_id.trim().to_ascii_lowercase();
    is_profile_name(&normalized).then_some(normalized)
}

/// Fail-closed registry storing an isolated [`PairingManager`] per profile.
///
/// Lookups for unregistered, blank, or invalid profile identifiers always
/// return `None` or `false` and never fall back to another profile's store
/// (such as `"default"`).
#[derive(Debug, Clone, Default)]
pub struct ProfilePairingRegistry {
    stores: Arc<RwLock<HashMap<String, PairingManager>>>,
}

impl ProfilePairingRegistry {
    /// Create an empty per-profile pairing registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `store` under the normalized `profile_id`.
    ///
    /// Returns `true` when `profile_id` is valid and stored, replacing any
    /// previous store for that profile. Returns `false` for blank or invalid
    /// profile identifiers without mutating the registry.
    #[must_use]
    pub fn register_profile(&self, profile_id: &str, store: PairingManager) -> bool {
        let Some(key) = normalize_profile_id(profile_id) else {
            return false;
        };
        self.stores
            .write()
            .map(|mut stores| {
                stores.insert(key, store);
            })
            .is_ok()
    }

    /// Remove and return the registered store for `profile_id`, if present.
    pub fn unregister_profile(&self, profile_id: &str) -> Option<PairingManager> {
        let key = normalize_profile_id(profile_id)?;
        self.stores
            .write()
            .ok()
            .and_then(|mut stores| stores.remove(&key))
    }

    /// Return the isolated [`PairingManager`] registered for `profile_id`.
    ///
    /// Always returns `None` for unregistered, blank, or invalid profile IDs.
    #[must_use]
    pub fn store_for(&self, profile_id: &str) -> Option<PairingManager> {
        let key = normalize_profile_id(profile_id)?;
        self.stores
            .read()
            .ok()
            .and_then(|stores| stores.get(&key).cloned())
    }

    /// Return `user_id`'s pairing state inside `profile_id`'s own store.
    ///
    /// Always returns `None` when `profile_id` is unregistered/invalid or
    /// `user_id` is blank.
    #[must_use]
    pub fn state_for(&self, profile_id: &str, user_id: &str) -> Option<PairingState> {
        let user_id = user_id.trim();
        if user_id.is_empty() {
            return None;
        }
        self.store_for(profile_id)?.state(user_id)
    }

    /// Return whether `user_id` is explicitly approved in `profile_id`'s store.
    ///
    /// Fails closed (`false`) for unregistered, blank, or invalid profiles,
    /// blank user IDs, and pending, denied, or unknown users.
    #[must_use]
    pub fn is_approved_for(&self, profile_id: &str, user_id: &str) -> bool {
        self.state_for(profile_id, user_id) == Some(PairingState::Approved)
    }

    /// Return the number of registered profiles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.stores.read().map_or(0, |stores| stores.len())
    }

    /// Return whether no profiles are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Return the sorted list of normalized registered profile identifiers.
    #[must_use]
    pub fn registered_profiles(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .stores
            .read()
            .map(|stores| stores.keys().cloned().collect())
            .unwrap_or_default();
        names.sort_unstable();
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_lifecycle_transitions_state() {
        let manager = PairingManager::new();
        assert_eq!(manager.state("u1"), None);
        assert!(!manager.is_approved("u1"));
        manager.request("u1");
        assert_eq!(manager.state("u1"), Some(PairingState::Pending));
        assert!(!manager.is_approved("u1"));
        manager.approve("u1");
        assert_eq!(manager.state("u1"), Some(PairingState::Approved));
        assert!(manager.is_approved("u1"));
        manager.deny("u1");
        assert_eq!(manager.state("u1"), Some(PairingState::Denied));
        assert!(!manager.is_approved("u1"));
    }
}

#[cfg(test)]
#[path = "pairing_registry_tests.rs"]
mod registry_tests;
