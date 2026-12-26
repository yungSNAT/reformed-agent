//! Only an explicit load or resume may activate a saved ACP conversation.
use super::{SessionManager, SessionMetaUpdate, SessionState};
use hermes_core::sync::MutexExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// The host supplies a store scoped to one runtime profile. Closing a live
/// session releases its resources without deleting its last completed turn.
pub trait CheckpointStore: Send {
    /// Read one checkpoint by ID, or all checkpoints for session/list.
    fn read(&self, id: Option<&str>) -> Result<Vec<SessionState>, String>;
    fn save(&self, state: SessionState) -> Result<(), String>;
}

pub(super) struct Checkpoints {
    store: Mutex<Box<dyn CheckpointStore>>,
    failed: AtomicBool,
}

impl SessionManager {
    pub fn with_checkpoints(
        store: impl CheckpointStore + 'static,
        default_model: Option<String>,
    ) -> Self {
        Self {
            default_model,
            checkpoints: Some(Checkpoints {
                store: Mutex::new(Box::new(store)),
                failed: AtomicBool::new(false),
            }),
            ..Self::default()
        }
    }

    pub(crate) fn checkpoint_failed(&self) -> bool {
        self.checkpoints
            .as_ref()
            .is_some_and(|c| c.failed.load(Ordering::Acquire))
    }

    pub(super) fn checkpoint(&self, id: &str) {
        let Some(cp) = &self.checkpoints else { return };
        // Re-read under the writer lock. Late callbacks must never overwrite a newer turn.
        let store = cp.store.lock_or_recover();
        if self.checkpoint_failed() {
            return;
        }
        let Some(mut state) = self.get_session(id) else {
            return;
        };
        // A metadata update can arrive between a prompt and its reply.
        if state.history.last().is_some_and(|m| m["role"] == "user") {
            state.history.pop();
        }
        if let Err(error) = store.save(state) {
            cp.failed.store(true, Ordering::Release);
            tracing::error!("ACP checkpoint failed: {error}");
        }
    }

    pub(crate) fn available_sessions(&self) -> Result<Vec<SessionState>, String> {
        let Some(cp) = &self.checkpoints else {
            return Ok(self.list_session_states());
        };
        let store = cp.store.lock_or_recover();
        let mut saved = store.read(None)?;
        let active = self.sessions.lock_or_recover();
        saved.retain(|s| !active.contains_key(&s.session_id));
        saved.extend(active.values().cloned());
        Ok(saved)
    }

    pub(crate) fn reconnect(
        &self,
        id: &str,
        meta: SessionMetaUpdate,
    ) -> Result<Option<SessionState>, String> {
        let Some(cp) = &self.checkpoints else {
            return Ok(self.update_session_meta(id, meta));
        };
        let store = cp.store.lock_or_recover();
        let saved = if self.sessions.lock_or_recover().contains_key(id) {
            None
        } else {
            store.read(Some(id))?.pop().map(|mut state| {
                state.phase = super::SessionPhase::Idle;
                state
            })
        };
        // Never hold the sessions lock during I/O. Validate and update the live
        // entry in one critical section, including a model change during the read.
        let mut sessions = self.sessions.lock_or_recover();
        if self.closed_turns.contains(id) {
            return Ok(None);
        }
        let Some(mut state) = sessions.get(id).cloned().or(saved) else {
            return Ok(None);
        };
        // The profile's physical database is chosen by the host, never by request fields.
        if state.session_id != id
            || meta.cwd.as_ref().is_some_and(|cwd| cwd != &state.cwd)
            || meta.profile.is_some() && meta.profile != state.profile
            || meta.model.is_some() && meta.model != state.model
            || meta.provider.is_some() && meta.provider != state.provider
            || meta.api_mode.is_some() && meta.api_mode != state.api_mode
            || meta.home.is_some()
            || meta.base_url.is_some()
        {
            return Ok(None);
        }
        super::apply_session_meta(&mut state, meta);
        state.touch();
        sessions.insert(id.to_owned(), state.clone());
        drop(sessions);
        drop(store);
        self.persist(&state);
        Ok(Some(state))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Store(Mutex<Option<SessionState>>);

    impl CheckpointStore for Store {
        fn read(&self, _: Option<&str>) -> Result<Vec<SessionState>, String> {
            Ok(self.0.lock_or_recover().iter().cloned().collect())
        }

        fn save(&self, state: SessionState) -> Result<(), String> {
            *self.0.lock_or_recover() = Some(state);
            Ok(())
        }
    }

    #[test]
    fn listing_prefers_the_live_session_to_its_checkpoint() {
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        manager.set_history(
            &id,
            vec![serde_json::json!({"role":"assistant","content":"live"})],
        );
        let rows = manager.available_sessions().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_id, id);
        assert_eq!(rows[0].history[0]["content"], "live");
        manager.remove_session(&id);
        let saved = manager.available_sessions().unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].session_id, id);
        assert!(saved[0].history.is_empty());
    }

    #[test]
    fn a_failed_write_disables_further_checkpoints() {
        struct Broken;
        impl CheckpointStore for Broken {
            fn read(&self, _: Option<&str>) -> Result<Vec<SessionState>, String> {
                Err("read failed".into())
            }
            fn save(&self, _: SessionState) -> Result<(), String> {
                Err("write failed".into())
            }
        }
        let manager = SessionManager::with_checkpoints(Broken, None);
        assert!(!manager.checkpoint_failed());
        assert!(manager.available_sessions().is_err());
        assert!(manager.reconnect("absent", Default::default()).is_err());
        let id = manager.create_session("/fixture").session_id;
        assert!(manager.checkpoint_failed());
        manager.save_session(&id);
        assert!(manager.checkpoint_failed());
    }

    #[test]
    fn reconnect_validates_each_profile_field_and_preserves_the_live_model() {
        let manager = SessionManager::with_checkpoints(Store::default(), Some("default".into()));
        let meta = SessionMetaUpdate {
            cwd: Some("/fixture".into()),
            profile: Some("profile".into()),
            provider: Some("provider".into()),
            api_mode: Some("mode".into()),
            ..Default::default()
        };
        let state = manager.create_session_with_meta("/fixture", meta.clone());
        let id = &state.session_id;
        let resume = |meta| manager.reconnect(id, meta).unwrap();
        let matching = SessionMetaUpdate {
            model: Some("default".into()),
            ..meta
        };
        assert!(resume(matching.clone()).is_some());
        for invalid in [
            SessionMetaUpdate {
                cwd: Some("/other".into()),
                ..Default::default()
            },
            SessionMetaUpdate {
                model: Some("other".into()),
                ..Default::default()
            },
            SessionMetaUpdate {
                provider: Some("other".into()),
                ..Default::default()
            },
            SessionMetaUpdate {
                profile: Some("other".into()),
                ..Default::default()
            },
            SessionMetaUpdate {
                api_mode: Some("other".into()),
                ..Default::default()
            },
            SessionMetaUpdate {
                home: Some("/other".into()),
                ..Default::default()
            },
            SessionMetaUpdate {
                base_url: Some("other".into()),
                ..Default::default()
            },
        ] {
            assert!(resume(invalid).is_none());
        }
        manager.update_model(id, "new").unwrap();
        assert!(resume(matching).is_none());
        assert_eq!(
            resume(Default::default()).unwrap().model.as_deref(),
            Some("new")
        );
    }

    #[test]
    fn checkpoints_keep_only_completed_messages_and_respect_intervening_edits() {
        use serde_json::json;
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        let user = json!({"role":"user","content":"question"});
        let reply = json!({"role":"assistant","content":"reply"});
        let prompt = manager.start_prompt(&id, user.clone()).unwrap();
        manager.finish_prompt(&prompt, Some(reply.clone()));
        let completed = vec![user.clone(), reply.clone()];
        manager.save_session(&id);
        manager.remove_session(&id);
        assert_eq!(
            manager
                .reconnect(&id, Default::default())
                .unwrap()
                .unwrap()
                .history,
            completed
        );
        let pending = manager.start_prompt(&id, user.clone()).unwrap();
        manager.save_session(&id);
        manager.finish_prompt(&pending, None);
        assert_eq!(manager.get_session(&id).unwrap().history, completed);
        manager.remove_session(&id);
        assert_eq!(
            manager
                .reconnect(&id, Default::default())
                .unwrap()
                .unwrap()
                .history,
            completed
        );
        for result in [None, Some(reply)] {
            let prompt = manager.start_prompt(&id, user.clone()).unwrap();
            manager.set_history(&id, vec![]);
            manager.finish_prompt(&prompt, result);
            assert!(manager.get_session(&id).unwrap().history.is_empty());
        }
        manager.remove_session(&id);
        assert!(manager.start_prompt(&id, user).is_none());
        manager.finish_prompt(&pending, None);
        assert!(manager.get_session(&id).is_none());
    }

    #[test]
    fn a_closed_turn_cannot_resurrect_a_session_or_overwrite_its_checkpoint() {
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let reconnect = |id: &str| manager.reconnect(id, SessionMetaUpdate::default()).unwrap();
        assert!(reconnect("unknown").is_none());
        let id = manager.create_session("/fixture").session_id;
        assert!(reconnect("different").is_none());
        let seq = 7;
        assert_eq!(
            manager.begin_turn(&id, Some(seq)),
            crate::TurnStart::Started(seq)
        );
        manager.close_session(&id).unwrap();
        manager.checkpoint(&id);
        assert!(reconnect(&id).is_none());
        assert!(manager.finish_turn(&id, seq, crate::SessionPhase::Idle));
        assert_eq!(reconnect(&id).unwrap().session_id, id);
    }
}
