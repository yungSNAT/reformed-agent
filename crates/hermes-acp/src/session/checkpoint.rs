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
    pub fn with_checkpoints(store: impl CheckpointStore + 'static) -> Self {
        Self {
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
        let Some(mut state) = self.get_session(id).map_or_else(
            || store.read(Some(id)).map(|mut rows| rows.pop()),
            |value| Ok(Some(value)),
        )?
        else {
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
        let mut sessions = self.sessions.lock_or_recover();
        if self.closed_turns.contains(id) {
            return Ok(None);
        }
        // Preserve a live turn and its cancellation counters if one is running.
        let current = sessions.entry(id.to_owned()).or_insert_with(|| {
            state.phase = super::SessionPhase::Idle;
            state
        });
        super::apply_session_meta(current, meta);
        current.touch();
        let copy = current.clone();
        drop(sessions);
        drop(store);
        self.persist(&copy);
        Ok(Some(copy))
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
    fn a_closed_turn_cannot_resurrect_a_session_or_overwrite_its_checkpoint() {
        let manager = SessionManager::with_checkpoints(Store::default());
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
