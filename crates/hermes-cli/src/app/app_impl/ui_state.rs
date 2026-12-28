// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

impl App {
    /// Attach a streaming handle (used by TUI mode).
    pub fn set_stream_handle(&mut self, handle: Option<StreamHandle>) {
        if let Ok(mut guard) = self.stream_handle_shared.lock() {
            *guard = handle.clone();
        }
        self.stream_handle = handle;
    }

    /// Enable/disable TUI mouse handling.
    pub fn set_mouse_enabled(&mut self, enabled: bool) {
        self.mouse_enabled = enabled;
    }

    /// Current TUI mouse handling state.
    pub fn mouse_enabled(&self) -> bool {
        self.mouse_enabled
    }

    /// Queue a TUI skin/theme change request to be applied in the UI loop.
    pub fn request_theme_change(&mut self, skin: &str) {
        let value = skin.trim();
        if value.is_empty() {
            return;
        }
        self.pending_theme = Some(value.to_string());
    }

    /// Queue an image hint for the next user prompt.
    pub fn set_pending_image_hint(&mut self, path: String) {
        let trimmed = path.trim();
        self.pending_image_hint = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }

    /// Read queued image hint without consuming it.
    pub fn pending_image_hint(&self) -> Option<&str> {
        self.pending_image_hint.as_deref()
    }

    /// Clear queued image hint.
    pub fn clear_pending_image_hint(&mut self) {
        self.pending_image_hint = None;
    }

    /// Submit text through the normal user-message path and run the agent.
    pub async fn submit_user_message(&mut self, raw: &str) -> Result<(), AgentError> {
        for note in std::mem::take(&mut self.pending_system_notes) {
            self.messages.push(hermes_core::Message::system(note));
        }
        let user_message = self.prepare_user_message(raw);
        self.messages.push(hermes_core::Message::user(user_message));
        self.run_agent().await
    }

    pub(crate) async fn submit_moa_oneshot(&mut self, raw: &str) -> Result<(), AgentError> {
        let prompt = raw.trim();
        if prompt.is_empty() {
            return Err(AgentError::Config("MoA prompt cannot be empty".to_string()));
        }

        let restore_model = self.current_model.clone();
        let moa_model = format!("{MOA_PROVIDER}:{MOA_DEFAULT_PRESET}");
        self.try_switch_model(&moa_model)?;
        Self::emit_lifecycle_event(
            &self.stream_handle_shared,
            format!("MoA one-shot armed via {moa_model}; prior model will be restored"),
        );

        let run_result = self.submit_user_message(prompt).await;
        let restore_result = if self.current_model != restore_model {
            self.try_switch_model(&restore_model)
        } else {
            Ok(())
        };

        combine_moa_oneshot_results(run_result, restore_result, &restore_model)
    }

    pub fn queue_next_turn_system_note(&mut self, note: String) {
        let trimmed = note.trim();
        if !trimmed.is_empty() {
            self.pending_system_notes.push(trimmed.to_string());
        }
    }

    #[cfg(test)]
    pub fn pending_system_note_count(&self) -> usize {
        self.pending_system_notes.len()
    }

    pub fn take_pending_input_prefill(&mut self) -> Option<String> {
        self.pending_input_prefill.take()
    }

    pub fn queue_pending_agent_seed(&mut self, value: impl Into<String>) {
        let value = value.into();
        if !value.trim().is_empty() {
            self.pending_agent_seed = Some(value);
        }
    }

    pub fn take_pending_agent_seed(&mut self) -> Option<String> {
        self.pending_agent_seed.take()
    }

    /// `text` as the unsent composer text of the active session.
    pub(crate) fn composer_draft(&self, text: String) -> ComposerDraft {
        ComposerDraft::new(self.state_root.clone(), &self.session_id, text)
    }

    /// Load unsent composer text for the active session.
    pub fn load_current_composer_draft(&self) -> Result<Option<String>, AgentError> {
        self.composer_draft(String::new()).saved()
    }

    /// Persist unsent composer text for the active session.
    #[cfg(test)]
    pub(crate) fn persist_current_composer_draft(&self, text: &str) -> Result<(), AgentError> {
        self.composer_draft(text.to_string()).persist()
    }

    /// Clear unsent composer text for the active session.
    #[cfg(test)]
    pub(crate) fn clear_current_composer_draft(&self) -> Result<(), AgentError> {
        self.persist_current_composer_draft("")
    }

    /// Prepare outbound user text, consuming any queued image hint. The picture of an
    /// `/image <file> <question>` message replaces that hint.
    pub fn prepare_user_message(&mut self, raw: &str) -> String {
        let queued = self
            .pending_image_hint
            .take()
            .filter(|value| !value.trim().is_empty());
        let (path, base) = match crate::commands::split_image_question(raw) {
            Some((path, question)) => (Some(path.to_string()), question),
            None => (queued, raw.trim()),
        };
        match path {
            Some(path) => format!("[IMAGE_HINT] path={path}\n{base}"),
            None => base.to_string(),
        }
    }

    /// Drain any queued skin/theme change request.
    pub fn take_pending_theme_change(&mut self) -> Option<String> {
        self.pending_theme.take()
    }

    /// Retrieve current companion pet settings.
    pub fn pet_settings(&self) -> &PetSettings {
        &self.pet_settings
    }

    /// Update and persist companion pet settings.
    pub fn set_pet_settings(&mut self, settings: PetSettings) -> Result<(), AgentError> {
        let normalized = settings.normalized();
        persist_pet_settings(&normalized)?;
        self.pet_settings = normalized;
        Ok(())
    }
}

impl ComposerDraft {
    pub(crate) fn new(state_root: PathBuf, session_id: &str, text: String) -> Self {
        let session_id = match session_id.trim() {
            "" => "__new__",
            id => id,
        };
        Self {
            state_root,
            session_id: session_id.to_string(),
            text,
        }
    }

    /// The saved text of this draft's conversation.
    pub(crate) fn saved(&self) -> Result<Option<String>, AgentError> {
        Ok(self
            .load_store()?
            .drafts
            .into_iter()
            .rev()
            .find(|draft| draft.session_id == self.session_id && !draft.text.trim().is_empty())
            .map(|draft| draft.text))
    }

    /// Whether this clears the saved text.
    pub(crate) fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Whether `other` belongs to the same conversation, and so replaces this one.
    pub(crate) fn is_of_same_conversation(&self, other: &Self) -> bool {
        self.session_id == other.session_id && self.state_root == other.state_root
    }

    /// Saves the draft, or clears the saved one when there is no text. Logs a failure and returns
    /// whether it worked.
    pub(crate) fn save(&self) -> bool {
        self.persist()
            .inspect_err(|err| tracing::warn!(error = %err, "failed to persist composer draft"))
            .is_ok()
    }

    fn persist(&self) -> Result<(), AgentError> {
        let mut store = self.load_store()?;
        store
            .drafts
            .retain(|draft| draft.session_id != self.session_id);
        if !self.text.trim().is_empty() {
            store.drafts.push(ComposerDraftRecord {
                session_id: self.session_id.clone(),
                text: self.text.clone(),
                updated_at: hermes_core::time::now_rfc3339(),
            });
        }
        let extra = store.drafts.len().saturating_sub(MAX_COMPOSER_DRAFTS);
        store.drafts.drain(..extra);
        store.version = 1;
        self.write_store(&store)
    }

    fn path(&self) -> PathBuf {
        self.state_root.join(COMPOSER_DRAFTS_FILE)
    }

    fn load_store(&self) -> Result<ComposerDraftStore, AgentError> {
        let path = self.path();
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ComposerDraftStore {
                    version: 1,
                    drafts: Vec::new(),
                });
            }
            Err(err) => {
                return Err(AgentError::Io(format!(
                    "Failed to read composer drafts {}: {}",
                    path.display(),
                    err
                )));
            }
        };
        let mut store: ComposerDraftStore = serde_json::from_str(&raw).map_err(|err| {
            AgentError::Config(format!(
                "Failed to parse composer drafts {}: {}",
                path.display(),
                err
            ))
        })?;
        store.version = 1;
        Ok(store)
    }

    fn write_store(&self, store: &ComposerDraftStore) -> Result<(), AgentError> {
        let path = self.path();
        if store.drafts.is_empty() {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(AgentError::Io(format!(
                        "Failed to remove composer drafts {}: {}",
                        path.display(),
                        err
                    )));
                }
            }
            return Ok(());
        }

        std::fs::create_dir_all(&self.state_root).map_err(|err| {
            AgentError::Io(format!(
                "Failed to create composer draft dir {}: {}",
                self.state_root.display(),
                err
            ))
        })?;
        let raw = serialize_composer_drafts(store)?;
        hermes_config::atomic_write_bytes(&path, raw.as_bytes()).map_err(|err| {
            AgentError::Io(format!(
                "Failed to write composer drafts {}: {}",
                path.display(),
                err
            ))
        })
    }
}

fn serialize_composer_drafts(store: &impl serde::Serialize) -> Result<String, AgentError> {
    serde_json::to_string_pretty(store)
        .map_err(|err| AgentError::Config(format!("Failed to serialize composer drafts: {err}")))
}

fn combine_moa_oneshot_results(
    run_result: Result<(), AgentError>,
    restore_result: Result<(), AgentError>,
    restore_model: &str,
) -> Result<(), AgentError> {
    match (run_result, restore_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(run_err), Ok(())) => Err(run_err),
        (Ok(()), Err(restore_err)) => Err(AgentError::Config(format!(
            "MoA one-shot completed but failed to restore prior model `{restore_model}`: {restore_err}"
        ))),
        (Err(run_err), Err(restore_err)) => Err(AgentError::Config(format!(
            "MoA one-shot failed: {run_err}; also failed to restore prior model `{restore_model}`: {restore_err}"
        ))),
    }
}
