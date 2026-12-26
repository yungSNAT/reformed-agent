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

impl Checkpoints {
    fn save(&self, store: &dyn CheckpointStore, mut state: SessionState) {
        if self.failed.load(Ordering::Acquire) {
            return;
        }
        state.clear_transient();
        if let Err(error) = store.save(state) {
            self.failed.store(true, Ordering::Release);
            tracing::error!("ACP checkpoint failed: {error}");
        }
    }
}

impl SessionState {
    // A host can store snapshots in memory without going through serde.
    fn clear_transient(&mut self) {
        // Older hosts and legacy clients can append several unanswered messages.
        while self.history.last().is_some_and(|m| m["role"] == "user") {
            self.history.pop();
        }
        self.phase = super::SessionPhase::Idle;
        self.home = None;
        self.base_url = None;
        self.pending_input = None;
        self.after_cancel = None;
        self.turn_seq = None;
        self.cancel_through = 0;
        self.prompts_received = 0;
        self.queued_prompts.clear();
        self.interrupted_prompt_text = None;
    }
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
        if let Some(state) = self.get_session(id) {
            cp.save(store.as_ref(), state);
        }
    }

    /// Save the cleared snapshot before a close or the executor's cancellation
    /// hook can remove the live session. Never hold the sessions lock during I/O.
    pub(crate) fn reset_history(&self, id: &str) -> Option<SessionState> {
        let state = if let Some(cp) = &self.checkpoints {
            let store = cp.store.lock_or_recover();
            let state = self.clear_history(id)?;
            cp.save(store.as_ref(), state.clone());
            state
        } else {
            self.clear_history(id)?
        };
        if let Some(callback) = &self.on_persist {
            callback(&state);
        }
        Some(state)
    }

    pub(crate) fn available_sessions(&self) -> Result<Vec<SessionState>, String> {
        let Some(cp) = &self.checkpoints else {
            return Ok(self.list_session_states());
        };
        let store = cp.store.lock_or_recover();
        let mut saved = store.read(None)?;
        for state in &mut saved {
            state.clear_transient();
        }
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
                state.clear_transient();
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
    fn compaction_preserves_successful_turns_and_discards_cancelled_input() {
        use crate::{SessionPhase, TurnStart};
        use serde_json::json;
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        let user = json!({"role":"user","content":"question"});
        let reply = json!({"role":"assistant","content":"reply"});
        let summary = json!({"role":"system","content":"summary"});
        manager.set_history(&id, vec![user.clone(), reply.clone()]);
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(1));
        let cancelled = json!({"role":"user","content":"cancelled"});
        let pending = manager.start_prompt(&id, cancelled.clone()).unwrap();
        assert_eq!(pending.history.last(), Some(&cancelled));
        assert_eq!(manager.get_session(&id).unwrap().history.len(), 2);
        manager.set_history(&id, vec![summary.clone()]);
        manager.save_session(&id);
        let before = manager.request_cancel(&id).unwrap();
        assert_eq!(before.history, vec![summary.clone(), cancelled]);
        assert!(!manager.commit_prompt(&id, reply.clone()));
        assert!(manager.finish_turn(&id, 1, SessionPhase::Idle));
        assert_eq!(
            manager.get_session(&id).unwrap().history,
            vec![summary.clone()]
        );

        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(2));
        manager.start_prompt(&id, user.clone()).unwrap();
        manager.set_history(&id, vec![reply.clone(), summary.clone()]);
        assert!(manager.commit_prompt(&id, reply.clone()));
        assert!(!manager.commit_prompt(&id, reply.clone()));
        assert!(!manager.finish_turn(&id, 2, SessionPhase::Idle));
        manager.save_session(&id);
        manager.remove_session(&id);
        let saved = manager.reconnect(&id, Default::default()).unwrap().unwrap();
        assert_eq!(saved.history, vec![reply.clone(), summary, user, reply]);
    }

    #[test]
    fn reset_survives_close_before_the_cancellation_hook_returns() {
        use crate::{SessionPhase, TurnStart};
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        manager.set_history(
            &id,
            vec![serde_json::json!({"role":"assistant","content":"old"})],
        );
        manager.save_session(&id);
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(1));
        let interrupted = manager.reset_history(&id).unwrap();
        assert_eq!(interrupted.turn_seq, Some(1));
        manager.close_session(&id).unwrap();
        assert!(manager.finish_turn(&id, 1, SessionPhase::Idle));
        manager.save_session(&id);
        let saved = manager.reconnect(&id, Default::default()).unwrap().unwrap();
        assert!(saved.history.is_empty());
    }

    #[test]
    fn idle_reset_persists_once_and_notifies_the_callback() {
        use std::sync::Arc;
        let saved = Arc::new(Mutex::new(Vec::new()));
        let records = saved.clone();
        let manager = SessionManager::with_checkpoints(Store::default(), None)
            .with_persist_callback(move |state| {
                records.lock_or_recover().push(state.history.len())
            });
        let id = manager.create_session("/fixture").session_id;
        manager.set_history(&id, vec![serde_json::json!({"role":"assistant"})]);
        manager.save_session(&id);
        assert!(manager.reset_history("missing").is_none());
        assert!(manager.reset_history(&id).unwrap().turn_seq.is_none());
        assert_eq!(*saved.lock_or_recover(), [0, 1, 0]);
        manager.remove_session(&id);
        assert!(manager.available_sessions().unwrap()[0].history.is_empty());
    }

    #[test]
    fn two_restarts_keep_only_answered_history_even_for_an_older_store() {
        use serde_json::json;
        let question = json!({"role":"user","content":"complete"});
        let answer = json!({"role":"assistant","content":"answer"});
        let completed = vec![question, answer];
        let mut history = completed.clone();
        history.push(json!({"role":"user","content":"draft one"}));
        history.push(json!({"role":"user","content":"draft two"}));

        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        manager.set_history(&id, history.clone());
        manager.save_session(&id);
        manager.remove_session(&id);
        assert_eq!(manager.available_sessions().unwrap()[0].history, completed);
        let mut legacy = manager.reconnect(&id, Default::default()).unwrap().unwrap();
        assert_eq!(legacy.history, completed);
        legacy.history = history;
        let manager = SessionManager::with_checkpoints(Store(Mutex::new(Some(legacy))), None);
        for _ in 0..2 {
            assert_eq!(manager.available_sessions().unwrap()[0].history, completed);
            let loaded = manager.reconnect(&id, Default::default()).unwrap().unwrap();
            assert_eq!(loaded.history, completed);
            manager.remove_session(&id);
        }
    }

    #[test]
    fn ordinary_compaction_keeps_the_running_question_once() {
        use crate::TurnStart;
        use serde_json::json;
        let manager = SessionManager::new();
        let id = manager.create_session("/fixture").session_id;
        let question = json!({"role":"user","content":"question"});
        let reply = json!({"role":"assistant","content":"answer"});
        let summary = json!({"role":"system","content":"summary"});
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(1));
        manager.start_prompt(&id, question.clone()).unwrap();
        assert_eq!(
            manager.get_session(&id).unwrap().history.last(),
            Some(&question)
        );
        manager.set_history(&id, vec![summary.clone(), question.clone()]);
        let compacted = manager.get_session(&id).unwrap().history;
        assert_eq!(compacted, vec![summary.clone(), question.clone()]);
        let legacy = json!({"id":"later","role":"user","content":"legacy"});
        manager
            .edit_history(&id, |h| h.push(legacy.clone()))
            .unwrap();
        manager.set_history(&id, vec![summary.clone(), question.clone(), legacy.clone()]);
        assert_eq!(
            manager.get_session(&id).unwrap().history,
            vec![summary.clone(), question.clone(), legacy]
        );
        manager.set_history(&id, vec![question.clone(), reply.clone()]);
        assert_eq!(
            manager.get_session(&id).unwrap().history,
            vec![question.clone(), reply.clone(), question.clone()]
        );
        manager.set_history(&id, vec![summary.clone()]);
        assert!(manager.commit_prompt(&id, reply.clone()));
        assert_eq!(
            manager.get_session(&id).unwrap().history,
            vec![summary, question, reply]
        );
    }

    #[test]
    fn reset_stops_an_ordinary_reply_and_allows_a_fresh_turn() {
        use crate::{SessionPhase, TurnStart};
        use serde_json::json;
        let manager = SessionManager::new();
        let id = manager.create_session("/fixture").session_id;
        let user = json!({"role":"user","content":"request"});
        let reply = json!({"role":"assistant","content":"answer"});
        assert!(manager.reset_history("missing").is_none());
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(1));
        manager.start_prompt(&id, user.clone()).unwrap();
        manager.push_queued_prompt(&id, "queued");
        manager.set_interrupted_prompt_text(&id, Some("earlier".into()));
        manager.set_history(&id, vec![]);
        assert!(manager.cancel_pending(&id));
        assert!(!manager.commit_prompt(&id, reply.clone()));
        assert!(manager.start_prompt(&id, user.clone()).is_none());
        assert!(manager.finish_turn(&id, 1, SessionPhase::Idle));
        assert!(!manager.commit_prompt(&id, reply.clone()));
        let reset = manager.get_session(&id).unwrap();
        assert!(reset.history.is_empty() && reset.queued_prompts.is_empty());
        assert!(reset.interrupted_prompt_text.is_none());
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(2));
        manager.start_prompt(&id, user.clone()).unwrap();
        assert!(manager.commit_prompt(&id, reply.clone()));
        assert_eq!(manager.get_session(&id).unwrap().history, vec![user, reply]);
    }

    #[test]
    fn reset_failure_and_close_discard_pending_input() {
        use serde_json::json;
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        let user = json!({"role":"user","content":"question"});
        let reply = json!({"role":"assistant","content":"reply"});
        manager.start_prompt(&id, user.clone()).unwrap();
        manager.set_history(&id, vec![]);
        assert!(!manager.commit_prompt(&id, reply.clone()));
        assert_eq!(manager.begin_turn(&id, None), crate::TurnStart::Started(1));
        manager.start_prompt(&id, user.clone()).unwrap();
        assert!(!manager.finish_turn(&id, 1, crate::SessionPhase::Failed));
        assert!(!manager.commit_prompt(&id, reply.clone()));
        assert!(manager.get_session(&id).unwrap().history.is_empty());
        manager.remove_session(&id);
        assert!(manager.start_prompt(&id, user).is_none());
        assert!(!manager.commit_prompt(&id, reply));
        assert!(manager.get_session(&id).is_none());
    }

    #[test]
    fn even_in_memory_checkpoints_exclude_runtime_state_in_both_directions() {
        use crate::{SessionPhase, TurnStart};
        let manager = SessionManager::with_checkpoints(Store::default(), None);
        let id = manager.create_session("/fixture").session_id;
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(1));
        manager
            .start_prompt(&id, serde_json::json!({"role":"user"}))
            .unwrap();
        manager.request_cancel(&id);
        manager.push_queued_prompt(&id, "later");
        manager.set_interrupted_prompt_text(&id, Some("interrupted".into()));
        {
            let mut sessions = manager.sessions.lock_or_recover();
            let state = sessions.get_mut(&id).unwrap();
            state.home = Some("/private".into());
            state.base_url = Some("https://example.invalid".into());
            state.after_cancel = Some(2);
        }
        let running = manager.get_session(&id).unwrap();
        manager.save_session(&id);
        assert_eq!(manager.get_session(&id).unwrap().turn_seq, Some(1));
        manager.close_session(&id).unwrap();
        assert!(manager.finish_turn(&id, 1, SessionPhase::Idle));
        let check = |state: &SessionState| {
            assert_eq!(state.phase, SessionPhase::Idle);
            assert!(state.base_url.is_none() && state.home.is_none());
            assert!(state.history.is_empty() && state.pending_input.is_none());
            assert!(state.turn_seq.is_none() && state.after_cancel.is_none());
            assert_eq!((state.cancel_through, state.prompts_received), (0, 0));
            assert!(state.queued_prompts.is_empty() && state.interrupted_prompt_text.is_none());
        };
        let store = &manager.checkpoints.as_ref().unwrap().store;
        check(&store.lock_or_recover().read(Some(&id)).unwrap()[0]);
        store.lock_or_recover().save(running).unwrap();
        check(&manager.reconnect(&id, Default::default()).unwrap().unwrap());
        assert_eq!(manager.begin_turn(&id, None), TurnStart::Started(1));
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
