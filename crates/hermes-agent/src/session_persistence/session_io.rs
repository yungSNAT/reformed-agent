// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[derive(Debug, PartialEq)]
pub(crate) enum ChatPrompt {
    Stored(String),
    LegacyInline(String),
}

// Old desktop sessions saved the assembled prompt without its settings. A
// section heading can be part of an inline instruction, even after a blank line.
fn legacy_chat_prompt(prompt: String, selected: Option<&str>) -> Option<ChatPrompt> {
    let selected = selected.unwrap_or_default().trim();
    let default = selected.is_empty() || selected.eq_ignore_ascii_case("default");
    let mut sections = std::iter::successors(Some(prompt.as_str()), |part| {
        part.split_once("\n\n")
            .map(|(_, rest)| rest.trim_start_matches('\n'))
    })
    .filter(|part| {
        part.starts_with("## Active Personality (") || part.starts_with("Personality: ")
    });
    let Some(section) = sections.next() else {
        return default.then_some(ChatPrompt::Stored(prompt));
    };
    if default || sections.next().is_some() {
        return None;
    }

    if let Some(inline) = section.strip_prefix("Personality: ") {
        let rest = inline.strip_prefix(selected)?;
        if rest.starts_with("\n\n") {
            return Some(ChatPrompt::LegacyInline(prompt));
        }
        return rest.is_empty().then_some(ChatPrompt::Stored(prompt));
    }
    let profile = section.strip_prefix("## Active Personality (")?;
    let (name, _) = profile.split_once(")\n")?;
    (name == selected).then_some(ChatPrompt::Stored(prompt))
}

// Only the builder's final start time may differ. Compare the instructions,
// model, provider and every other byte before reusing an old inline prompt.
pub(crate) fn same_inline_prompt(saved: &str, fresh: &str) -> bool {
    fn parts(text: &str) -> Option<(&str, &str)> {
        let (before, stamp) = text.rsplit_once("\n\nConversation started: ")?;
        let (_, after) = stamp.split_once('\n')?;
        Some((before, after))
    }

    parts(saved).is_some_and(|old| Some(old) == parts(fresh))
        && crate::context::is_built_system_prompt(&Message::system(saved))
}

impl SessionPersistence {
    /// Persist a session's messages to SQLite.
    pub fn persist_session(
        &self,
        session_id: &str,
        messages: &[Message],
        model: Option<&str>,
        platform: Option<&str>,
        title: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<(), AgentError> {
        self.write_session(|tx| {
            Self::upsert_session(
                tx,
                session_id,
                messages,
                model,
                platform,
                title,
                system_prompt,
            )
        })
    }

    /// Persist a session whose context was compressed, keeping the turns the
    /// compression replaced searchable.
    ///
    /// Each transcript in `compressed`, oldest first, becomes its own row
    /// ended with `end_reason = 'compression'` and chained between the
    /// session's parent and the session, the shape of Hermes Agent's
    /// compression continuations. The session keeps its id, and
    /// `session_search` resolves hits in those rows to it.
    ///
    /// A `system_prompt` is stored for the session's continuation.
    pub fn persist_session_after_compression(
        &self,
        session_id: &str,
        compressed: &[Vec<Message>],
        messages: &[Message],
        model: Option<&str>,
        platform: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<(), AgentError> {
        self.persist_session_with_capture(
            session_id,
            compressed,
            messages,
            model,
            platform,
            system_prompt,
            |_, _| Ok(()),
        )
    }

    /// Save a transcript and its host-provided capture in the same transaction.
    /// A capture error rolls back both writes. The hook must not commit or do
    /// external I/O; it is invoked only after the transcript rows are written.
    #[allow(clippy::too_many_arguments)]
    pub fn persist_session_with_capture(
        &self,
        session_id: &str,
        compressed: &[Vec<Message>],
        messages: &[Message],
        model: Option<&str>,
        platform: Option<&str>,
        system_prompt: Option<&str>,
        capture: impl FnOnce(&rusqlite::Transaction<'_>, &str) -> Result<(), AgentError>,
    ) -> Result<(), AgentError> {
        self.write_session(|tx| {
            Self::upsert_session(
                tx,
                session_id,
                messages,
                model,
                platform,
                None,
                system_prompt,
            )?;
            for transcript in compressed {
                Self::insert_compressed_parent(tx, session_id, transcript)?;
            }
            capture(tx, session_id)
        })
    }

    /// Persist a finished agent run as session `session_id`: the session keeps
    /// the run's leading system prompt for continuation, and the turns its
    /// compressions replaced stay searchable as in
    /// [`Self::persist_session_after_compression`].
    pub fn persist_agent_result(
        &self,
        session_id: &str,
        result: &AgentResult,
        model: Option<&str>,
        platform: Option<&str>,
    ) -> Result<(), AgentError> {
        self.persist_session_after_compression(
            session_id,
            &result.compressed_transcripts,
            &result.messages,
            model,
            platform,
            leading_system_prompt_for_persist(&result.messages).as_deref(),
        )
    }

    /// Desktop sessions have a unique id, so a new conversation needs no row move.
    pub fn persist_desktop_result(
        &self,
        session_id: &str,
        result: &AgentResult,
        settings: PromptSettings<'_>,
    ) -> Result<(), AgentError> {
        self.persist_conversation_result(session_id, None, result, settings, "desktop")
    }

    /// Move a previous conversation out of the live row before saving the new
    /// one. Late replies go to the row already moved for that conversation.
    fn persist_conversation_result(
        &self,
        session_key: &str,
        conversation: Option<&str>,
        result: &AgentResult,
        settings: PromptSettings<'_>,
        platform: &str,
    ) -> Result<(), AgentError> {
        let system_prompt = leading_system_prompt_for_persist(&result.messages);
        let failed = |e: rusqlite::Error| {
            AgentError::Io(format!("Failed to keep the earlier conversation: {e}"))
        };
        self.write_session(|tx| {
            let session_id = match conversation {
                Some(id) => Self::conversation_row(tx, session_key, id).map_err(failed)?,
                None => session_key,
            };
            Self::upsert_session(
                tx,
                session_id,
                &result.messages,
                Some(settings.model),
                Some(platform),
                None,
                system_prompt.as_deref(),
            )?;
            for transcript in &result.compressed_transcripts {
                Self::insert_compressed_parent(tx, session_id, transcript)?;
            }
            // A desktop question can change sessions.model before the next
            // prompt loads. Record which settings actually built this prompt.
            let mut patch = serde_json::json!({
                "_legacy_prompt_model": null,
                "_prompt_model": system_prompt.as_ref().map(|_| settings.model),
                "_prompt_personality": settings.personality,
            });
            if let Some(id) = conversation {
                patch["_conversation"] = id.into();
            }
            tx.execute(
                "UPDATE sessions SET model_config = json_patch(
                     CASE WHEN json_valid(model_config) THEN model_config ELSE '{}' END, ?2)
                 WHERE id = ?1",
                rusqlite::params![session_id, patch.to_string()],
            )
            .map_err(|e| AgentError::Io(format!("Failed to save prompt settings: {e}")))?;
            Ok(())
        })
    }

    /// The session that holds `conversation`, after moving any other
    /// conversation out of the live session `session_key`.
    fn conversation_row<'a>(
        tx: &rusqlite::Transaction<'_>,
        session_key: &'a str,
        conversation: &'a str,
    ) -> rusqlite::Result<&'a str> {
        use rusqlite::OptionalExtension;
        if conversation != session_key && Self::holds_session(tx, conversation)? {
            return Ok(conversation);
        }
        let live = tx
            .query_row(
                "SELECT CASE WHEN json_valid(model_config)
                             THEN json_extract(model_config, '$._conversation') END
                 FROM sessions WHERE id = ?1",
                [session_key],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let Some(earlier) = live.filter(|id| id.as_deref() != Some(conversation)) else {
            return Ok(session_key);
        };
        // A row an older version saved names no conversation.
        let mut moved = earlier.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        if Self::holds_session(tx, &moved)? {
            moved = uuid::Uuid::new_v4().to_string();
        }
        // The messages reference the row being renamed, so the foreign key is
        // checked at commit, which also turns this setting off again.
        tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        for sql in [
            "UPDATE sessions SET id = ?1, end_reason = COALESCE(end_reason, 'session_reset'),
                 ended_at = COALESCE(ended_at, updated_at) WHERE id = ?2",
            "UPDATE messages SET session_id = ?1 WHERE session_id = ?2",
            "UPDATE sessions SET parent_session_id = ?1 WHERE parent_session_id = ?2",
        ] {
            tx.execute(sql, [moved.as_str(), session_key])?;
        }
        Ok(session_key)
    }

    /// Run `write` in one transaction: readers never see a half-written
    /// session, and each message insert skips its own sync.
    fn write_session(
        &self,
        write: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<(), AgentError>,
    ) -> Result<(), AgentError> {
        self.ensure_db()?;
        let mut conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| AgentError::Io(format!("Failed to begin session write: {e}")))?;
        write(&tx)?;
        tx.commit()
            .map_err(|e| AgentError::Io(format!("Failed to commit session write: {e}")))
    }

    /// Upsert a session row and replace its active transcript.
    fn upsert_session(
        conn: &rusqlite::Connection,
        session_id: &str,
        messages: &[Message],
        model: Option<&str>,
        platform: Option<&str>,
        title: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<(), AgentError> {
        let now = hermes_core::time::now_rfc3339();
        conn.execute(
            "INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count, system_prompt)
             VALUES (?1, COALESCE(?2, 'unknown'), COALESCE(?3, 'cli'), ?4, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                updated_at = ?4,
                model_config = CASE
                    WHEN sessions.model_config IS NULL
                        AND sessions.platform = 'desktop'
                        AND sessions.system_prompt IS NOT NULL
                        AND ?7 IS NULL
                    THEN json_object('_legacy_prompt_model', sessions.model)
                    ELSE sessions.model_config
                END,
                model = COALESCE(?2, sessions.model),
                platform = COALESCE(?3, sessions.platform),
                message_count = ?6,
                title = COALESCE(?5, sessions.title),
                system_prompt = COALESCE(?7, sessions.system_prompt)",
            rusqlite::params![
                session_id,
                model,
                platform,
                now,
                title,
                messages.len() as i64,
                system_prompt,
            ],
        )
        .map_err(|e| AgentError::Io(format!("Failed to upsert session: {e}")))?;
        Self::flush_messages_to_session_db(conn, session_id, messages)
    }

    /// Store `transcript` as a new row that ended with compression, between
    /// session `session_id` and its parent. The new row takes the session's
    /// lineage markers, which belong at the root of a compression chain.
    fn insert_compressed_parent(
        conn: &rusqlite::Connection,
        session_id: &str,
        transcript: &[Message],
    ) -> Result<(), AgentError> {
        let parent_id = uuid::Uuid::new_v4().to_string();
        let now = hermes_core::time::now_rfc3339();
        conn.execute(
            "INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count,
                                   system_prompt, parent_session_id, model_config, end_reason, ended_at)
             SELECT ?1, model, platform, created_at, ?2, title, ?3,
                    system_prompt, parent_session_id, model_config, 'compression', ?2
             FROM sessions WHERE id = ?4",
            rusqlite::params![parent_id, now, transcript.len() as i64, session_id],
        )
        .map_err(|e| AgentError::Io(format!("Failed to record compressed turns: {e}")))?;
        Self::insert_messages(
            conn,
            &parent_id,
            transcript.iter().map(|msg| (msg, now.as_str())),
        )?;
        // Restricted desktop turns keep the pinned prompt. Keep its settings
        // on the live row whilst moving the lineage markers to the parent.
        conn.execute(
            "UPDATE sessions SET parent_session_id = ?1, model_config =
                CASE WHEN platform = 'desktop' AND json_valid(model_config) THEN
                    NULLIF(json_patch('{}', json_object(
                        '_legacy_prompt_model', json_extract(model_config, '$._legacy_prompt_model'),
                        '_prompt_model', json_extract(model_config, '$._prompt_model'),
                        '_prompt_personality', json_extract(model_config, '$._prompt_personality')
                    )), '{}')
                END
             WHERE id = ?2",
            rusqlite::params![parent_id, session_id],
        )
        .map_err(|e| AgentError::Io(format!("Failed to link compressed turns: {e}")))?;
        Ok(())
    }

    /// Write sessions recorded elsewhere in one transaction, committed only
    /// when `write` succeeds.
    pub fn import_sessions<T>(
        &self,
        write: impl FnOnce(&SessionImport<'_>) -> Result<T, AgentError>,
    ) -> Result<T, AgentError> {
        self.ensure_db()?;
        let mut conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let tx = conn
            .transaction()
            .map_err(|e| AgentError::Io(format!("Failed to open import transaction: {e}")))?;
        let written = write(&SessionImport { conn: &tx })?;
        tx.commit()
            .map_err(|e| AgentError::Io(format!("Failed to commit import transaction: {e}")))?;
        Ok(written)
    }

    /// Update the persisted model for an existing session after a mid-session switch.
    ///
    /// This intentionally does not create a new session row: callers use it as a
    /// best-effort dashboard/search metadata refresh for sessions that have
    /// already been persisted.
    pub fn update_session_model(&self, session_id: &str, model: &str) -> Result<bool, AgentError> {
        let model = model.trim();
        if session_id.trim().is_empty() || model.is_empty() {
            return Ok(false);
        }
        if !self.db_path.exists() {
            return Ok(false);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        match conn.execute(
            "UPDATE sessions SET model = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![model, hermes_core::time::now_rfc3339(), session_id],
        ) {
            Ok(changed) => Ok(changed > 0),
            Err(rusqlite::Error::SqliteFailure(_, Some(message)))
                if message.contains("no such table") =>
            {
                Ok(false)
            }
            Err(e) => Err(AgentError::Io(format!(
                "Failed to update session model: {e}"
            ))),
        }
    }

    /// Update lineage/end-state metadata for an existing session row.
    pub fn update_session_lineage(
        &self,
        session_id: &str,
        parent_session_id: Option<&str>,
        end_reason: Option<&str>,
        created_at: Option<&str>,
        ended_at: Option<&str>,
    ) -> Result<bool, AgentError> {
        let session_id = session_id.trim();
        if session_id.is_empty() || !self.db_path.exists() {
            return Ok(false);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let changed = conn
            .execute(
                "UPDATE sessions
                 SET parent_session_id = ?1,
                     end_reason = ?2,
                     created_at = COALESCE(?3, created_at),
                     updated_at = COALESCE(?3, updated_at),
                     ended_at = ?4
                 WHERE id = ?5",
                rusqlite::params![
                    parent_session_id,
                    end_reason,
                    created_at,
                    ended_at,
                    session_id
                ],
            )
            .map_err(|e| AgentError::Io(format!("Failed to update session lineage: {e}")))?;
        Ok(changed > 0)
    }

    /// Set a stored session's title; false when no row has `session_id`.
    pub fn update_session_title(&self, session_id: &str, title: &str) -> Result<bool, AgentError> {
        if session_id.trim().is_empty() || !self.db_path.exists() {
            return Ok(false);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        match conn.execute(
            "UPDATE sessions SET title = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![title, hermes_core::time::now_rfc3339(), session_id],
        ) {
            Ok(changed) => Ok(changed > 0),
            Err(rusqlite::Error::SqliteFailure(_, Some(message)))
                if message.contains("no such table") =>
            {
                Ok(false)
            }
            Err(e) => Err(AgentError::Io(format!(
                "Failed to update session title: {e}"
            ))),
        }
    }

    /// Read a stored session's title without creating a database; `None` when the session has
    /// no row or no title.
    pub fn get_session_title(&self, session_id: &str) -> Result<Option<String>, AgentError> {
        if session_id.trim().is_empty() || !self.db_path.exists() {
            return Ok(None);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        match conn.query_row(
            "SELECT title FROM sessions WHERE id = ?1",
            rusqlite::params![session_id],
            |r| r.get::<_, Option<String>>(0),
        ) {
            Ok(title) => Ok(title.filter(|value| !value.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(rusqlite::Error::SqliteFailure(_, Some(message)))
                if message.contains("no such table") =>
            {
                Ok(None)
            }
            Err(e) => Err(AgentError::Io(format!("Failed to read session title: {e}"))),
        }
    }

    /// Read the persisted model metadata for a session without creating a database.
    pub fn get_session_model(&self, session_id: &str) -> Result<Option<String>, AgentError> {
        if session_id.trim().is_empty() || !self.db_path.exists() {
            return Ok(None);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut stmt = match conn.prepare("SELECT model FROM sessions WHERE id = ?1") {
            Ok(stmt) => stmt,
            Err(rusqlite::Error::SqliteFailure(_, Some(message)))
                if message.contains("no such table") =>
            {
                return Ok(None);
            }
            Err(e) => {
                return Err(AgentError::Io(format!(
                    "Failed to prepare session model query: {e}"
                )));
            }
        };
        match stmt.query_row(rusqlite::params![session_id], |r| {
            r.get::<_, Option<String>>(0)
        }) {
            Ok(model) => Ok(model.filter(|value| !value.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(AgentError::Io(format!("Failed to read session model: {e}"))),
        }
    }

    /// Follow compression-continuation children to the live resume tip.
    ///
    /// Auto-compression ends the current session with `end_reason='compression'`
    /// and forks a child. The parent can still contain flushed messages, so a
    /// naive resume of the parent id misses turns written to the continuation.
    pub fn get_compression_tip(&self, session_id: &str) -> Result<String, AgentError> {
        let mut current = session_id.trim().to_string();
        if current.is_empty() || !self.db_path.exists() {
            return Ok(current);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..128 {
            if !seen.insert(current.clone()) {
                break;
            }
            let mut stmt = match conn.prepare(
                "SELECT c.id, c.model_config, c.platform
                 FROM sessions c
                 JOIN sessions p ON p.id = c.parent_session_id
                 WHERE c.parent_session_id = ?1
                   AND p.end_reason = 'compression'
                 ORDER BY
                   CASE
                     WHEN c.end_reason = 'compression' THEN 0
                     WHEN NULLIF(TRIM(c.ended_at), '') IS NULL THEN 1
                     ELSE 2
                   END,
                   COALESCE(
                     (SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = c.id),
                     c.updated_at,
                     c.created_at
                   ) DESC,
                   c.created_at DESC,
                   c.id DESC",
            ) {
                Ok(stmt) => stmt,
                Err(
                    rusqlite::Error::SqliteFailure(_, Some(message))
                    | rusqlite::Error::SqlInputError { msg: message, .. },
                ) if message.contains("no such table") || message.contains("no such column") => {
                    return Ok(current);
                }
                Err(e) => {
                    return Err(AgentError::Io(format!(
                        "Failed to prepare compression-tip query: {e}"
                    )));
                }
            };
            let candidates = stmt
                .query_map(rusqlite::params![current.as_str()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(|e| AgentError::Io(format!("Failed to resolve compression tip: {e}")))?;
            let mut next = None;
            for candidate in candidates {
                let (child_id, model_config, platform) = candidate.map_err(|e| {
                    AgentError::Io(format!("Failed to read compression-tip candidate: {e}"))
                })?;
                let child_id = child_id.trim().to_string();
                if child_id.is_empty()
                    || Self::is_explicit_non_compression_child(
                        model_config.as_deref(),
                        platform.as_deref(),
                    )
                {
                    continue;
                }
                next = Some(child_id);
                break;
            }
            let Some(next) = next else {
                break;
            };
            current = next;
        }
        Ok(current)
    }

    /// Resolve a resume target through compression continuations when present.
    pub fn resolve_resume_session_id(&self, session_id: &str) -> Result<String, AgentError> {
        self.get_compression_tip(session_id)
    }

    /// Soft-delete the target user turn and all later active rows.
    ///
    /// `user_turns_back = 1` targets the latest active user message. Larger
    /// counts walk farther back and clamp to the oldest active user turn.
    pub fn rewind_active_user_turns(
        &self,
        session_id: &str,
        user_turns_back: usize,
    ) -> Result<Option<RewindOutcome>, AgentError> {
        self.rewind_active_user_turns_with(session_id, user_turns_back, |_, _, _| Ok(()))
    }

    /// Record the host's rewind alongside the transcript edit in a single
    /// `IMMEDIATE` write transaction. The hook sees the logical session and
    /// target row before that row is made inactive. A hook error rolls back
    /// both writes. The hook must not commit, issue transaction-control SQL,
    /// re-enter the session manager, or perform external I/O.
    pub fn rewind_active_user_turns_with(
        &self,
        session_id: &str,
        user_turns_back: usize,
        record: impl FnOnce(&rusqlite::Transaction<'_>, &str, i64) -> Result<(), AgentError>,
    ) -> Result<Option<RewindOutcome>, AgentError> {
        self.rewind_active_user_turns_checked_with(session_id, None, None, user_turns_back, record)
    }

    /// Record the host's rewind alongside the transcript edit, optionally
    /// requiring the durable active user-turn count and target turn content to
    /// match inside the same `IMMEDIATE` transaction before mutating or
    /// invoking `record`. Pass `Some(req.expected_target_content.as_deref())`
    /// so `Some(None)` enforces SQL `NULL` rather than disabling the check.
    pub fn rewind_active_user_turns_checked_with(
        &self,
        session_id: &str,
        expected_active_user_turns: Option<usize>,
        expected_target_content: Option<Option<&str>>,
        user_turns_back: usize,
        record: impl FnOnce(&rusqlite::Transaction<'_>, &str, i64) -> Result<(), AgentError>,
    ) -> Result<Option<RewindOutcome>, AgentError> {
        let session_id = session_id.trim();
        if session_id.is_empty() || !self.db_path.exists() {
            return Ok(None);
        }
        self.ensure_db()?;
        let mut conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;

        Self::rewind_active_user_turns_on_conn(
            &mut conn,
            session_id,
            expected_active_user_turns,
            expected_target_content,
            user_turns_back,
            record,
        )
    }

    pub(super) fn rewind_active_user_turns_on_conn(
        conn: &mut rusqlite::Connection,
        session_id: &str,
        expected_active_user_turns: Option<usize>,
        expected_target_content: Option<Option<&str>>,
        user_turns_back: usize,
        record: impl FnOnce(&rusqlite::Transaction<'_>, &str, i64) -> Result<(), AgentError>,
    ) -> Result<Option<RewindOutcome>, AgentError> {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| AgentError::Io(format!("Failed to open rewind transaction: {e}")))?;

        let active_user_rows = {
            let mut stmt = tx
                .prepare(
                    "SELECT id, content FROM messages
                     WHERE session_id = ?1 AND role = 'user' AND active = 1
                     ORDER BY id ASC",
                )
                .map_err(|e| {
                    AgentError::Io(format!("Failed to prepare rewind target query: {e}"))
                })?;
            let rows = stmt
                .query_map(rusqlite::params![session_id], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(|e| AgentError::Io(format!("Failed to query rewind targets: {e}")))?;
            let mut rows_out = Vec::new();
            for row in rows {
                rows_out.push(row.map_err(|e| {
                    AgentError::Io(format!("Failed to read rewind target row: {e}"))
                })?);
            }
            rows_out
        };
        if active_user_rows.is_empty() {
            return Ok(None);
        }
        if let Some(expected) = expected_active_user_turns {
            if active_user_rows.len() != expected {
                return Ok(None);
            }
        }
        let count = user_turns_back.max(1);
        let target_index = active_user_rows.len().saturating_sub(count);
        let (target_message_id, target_content) = active_user_rows[target_index].clone();
        if let Some(expected_content) = expected_target_content {
            if target_content.as_deref() != expected_content {
                return Ok(None);
            }
        }

        record(&tx, session_id, target_message_id)?;
        let inactive_count = tx
            .execute(
                "UPDATE messages
                 SET active = 0
                 WHERE session_id = ?1 AND active = 1 AND id >= ?2",
                rusqlite::params![session_id, target_message_id],
            )
            .map_err(|e| AgentError::Io(format!("Failed to soft-delete rewound rows: {e}")))?
            as u64;
        let active_message_count: u64 = tx
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1",
                rusqlite::params![session_id],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| AgentError::Io(format!("Failed to count active messages: {e}")))?
            .max(0) as u64;
        let rewind_count: u64 = tx
            .query_row(
                "SELECT COALESCE(rewind_count, 0) + 1 FROM sessions WHERE id = ?1",
                rusqlite::params![session_id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(1)
            .max(0) as u64;
        tx.execute(
            "UPDATE sessions
             SET rewind_count = ?1, message_count = ?2, updated_at = ?3
             WHERE id = ?4",
            rusqlite::params![
                rewind_count as i64,
                active_message_count as i64,
                hermes_core::time::now_rfc3339(),
                session_id
            ],
        )
        .map_err(|e| AgentError::Io(format!("Failed to update rewound session row: {e}")))?;
        tx.commit()
            .map_err(|e| AgentError::Io(format!("Failed to commit rewind transaction: {e}")))?;

        Ok(Some(RewindOutcome {
            target_message_id,
            target_content,
            inactive_count,
            active_message_count,
            rewind_count,
        }))
    }

    /// List active user messages newest-first for rewind picker surfaces.
    pub fn list_recent_user_messages(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<UserMessageRef>, AgentError> {
        let session_id = session_id.trim();
        if session_id.is_empty() || limit == 0 || !self.db_path.exists() {
            return Ok(Vec::new());
        }
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut stmt = conn
            .prepare(
                "SELECT id, content FROM messages
                 WHERE session_id = ?1 AND role = 'user' AND active = 1
                 ORDER BY id DESC
                 LIMIT ?2",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare recent user query: {e}")))?;
        let rows = stmt
            .query_map(rusqlite::params![session_id, limit as i64], |row| {
                Ok(UserMessageRef {
                    id: row.get(0)?,
                    content: row.get(1)?,
                })
            })
            .map_err(|e| AgentError::Io(format!("Failed to query recent user messages: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                row.map_err(|e| {
                    AgentError::Io(format!("Failed to read recent user message: {e}"))
                })?,
            );
        }
        Ok(out)
    }

    /// Restore inactive rows at or after a message id.
    pub fn restore_rewound_since(
        &self,
        session_id: &str,
        since_message_id: i64,
    ) -> Result<u64, AgentError> {
        let session_id = session_id.trim();
        if session_id.is_empty() || since_message_id <= 0 || !self.db_path.exists() {
            return Ok(0);
        }
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let restored = conn
            .execute(
                "UPDATE messages
                 SET active = 1
                 WHERE session_id = ?1 AND active = 0 AND id >= ?2",
                rusqlite::params![session_id, since_message_id],
            )
            .map_err(|e| AgentError::Io(format!("Failed to restore rewound rows: {e}")))?
            as u64;
        let active_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND active = 1",
                rusqlite::params![session_id],
                |row| row.get(0),
            )
            .unwrap_or(0);
        conn.execute(
            "UPDATE sessions SET message_count = ?1, updated_at = ?2 WHERE id = ?3",
            rusqlite::params![active_count, hermes_core::time::now_rfc3339(), session_id],
        )
        .map_err(|e| AgentError::Io(format!("Failed to update restored session row: {e}")))?;
        Ok(restored)
    }

    /// Incrementally sync active session messages, preserving any matching prefix.
    fn flush_messages_to_session_db(
        conn: &rusqlite::Connection,
        session_id: &str,
        messages: &[Message],
    ) -> Result<(), AgentError> {
        // Replace only the diverged active tail while preserving inactive rewind audit rows.
        let matched = Self::trim_diverged_active_messages(conn, session_id, messages)
            .map_err(|e| AgentError::Io(format!("Failed to sync session messages: {e}")))?;
        if matched == messages.len() {
            return Ok(());
        }

        let now = hermes_core::time::now_rfc3339();
        Self::insert_messages(
            conn,
            session_id,
            messages[matched..].iter().map(|msg| (msg, now.as_str())),
        )
    }

    fn trim_diverged_active_messages(
        conn: &rusqlite::Connection,
        session_id: &str,
        messages: &[Message],
    ) -> rusqlite::Result<usize> {
        let (mut matched, mut delete_from_id) =
            Self::active_message_prefix(conn, session_id, messages)?;
        // A prompt edit must not give retained turns new IDs and timestamps.
        // Recheck the full prefix so other changes still replace the divergent tail.
        if let (0, Some(id), [prompt, ..]) = (matched, delete_from_id, messages) {
            if prompt.role == MessageRole::System
                && conn.execute(
                    "UPDATE messages SET content = ?1
                     WHERE id = ?2 AND role = 'system' AND content IS NOT ?1",
                    rusqlite::params![prompt.content, id],
                )? == 1
            {
                (matched, delete_from_id) =
                    Self::active_message_prefix(conn, session_id, messages)?;
            }
        }
        if let Some(first_diverged_id) = delete_from_id {
            conn.execute(
                "DELETE FROM messages WHERE session_id = ?1 AND active = 1 AND id >= ?2",
                rusqlite::params![session_id, first_diverged_id],
            )?;
        }
        Ok(matched)
    }

    fn stored_role(role: MessageRole) -> &'static str {
        match role {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        }
    }

    fn serialize_tool_calls(message: &Message) -> serde_json::Result<Option<String>> {
        message
            .tool_calls
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
    }

    fn row_matches_message(
        row: &rusqlite::Row<'_>,
        message: Option<&Message>,
    ) -> rusqlite::Result<bool> {
        // Validate every field before replacing a row, even after the first mismatch.
        let mut stored = [None; 7];
        for (offset, value) in stored.iter_mut().enumerate() {
            let index = offset + 1;
            let cell = row.get_ref(index)?;
            let text = match index {
                1 | 7 => cell.as_str().map(Some), // role and created_at are required
                _ => cell.as_str_or_null(),
            };
            *value = match text {
                Ok(text) => text,
                Err(error) => {
                    // Report where to repair the record without exposing its contents.
                    let id = row.get::<_, i64>(0)?;
                    let column = row.as_ref().column_name(index)?;
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        index,
                        cell.data_type(),
                        format!("message {id}, column {column}: {error}").into(),
                    ));
                }
            };
        }
        let Some(message) = message else {
            return Ok(false);
        };
        let calls = Self::serialize_tool_calls(message)
            .map_err(|err| rusqlite::Error::ToSqlConversionFailure(Box::new(err)))?;
        let expected = [
            Some(Self::stored_role(message.role)),
            message.content.as_deref(),
            message.tool_call_id.as_deref(),
            message.name.as_deref(),
            calls.as_deref(),
            message.reasoning_content.as_deref(),
        ];
        // Paging needs a readable timestamp, but the caller supplies no replacement time.
        let [fields @ .., _created_at] = stored;
        Ok(fields == expected)
    }

    /// Return `(matched_prefix_len, first_diverged_active_row_id)` in `id` order.
    fn active_message_prefix(
        conn: &rusqlite::Connection,
        session_id: &str,
        messages: &[Message],
    ) -> rusqlite::Result<(usize, Option<i64>)> {
        let mut stmt = conn.prepare(
            "SELECT id, role, content, tool_call_id, name, tool_calls, reasoning_content, created_at
             FROM messages WHERE session_id = ?1 AND active = 1 ORDER BY id",
        )?;
        let mut rows = stmt.query([session_id])?;
        let mut matched = 0;
        let mut diverged = None;
        while let Some(row) = rows.next()? {
            let message = messages.get(matched).filter(|_| diverged.is_none());
            if Self::row_matches_message(row, message)? {
                matched += 1;
            } else if diverged.is_none() {
                diverged = Some(row.get(0)?);
            }
        }
        Ok((matched, diverged))
    }

    /// Compare every persisted field in the same transaction that archives the rows.
    pub fn active_history_matches(
        tx: &rusqlite::Transaction<'_>,
        session_id: &str,
        messages: &[Message],
    ) -> rusqlite::Result<bool> {
        let (matched, diverged_id) = Self::active_message_prefix(tx, session_id, messages)?;
        Ok(matched == messages.len() && diverged_id.is_none())
    }

    /// Insert active messages, each with the time it was recorded.
    fn insert_messages<'m>(
        conn: &rusqlite::Connection,
        session_id: &str,
        messages: impl IntoIterator<Item = (&'m Message, &'m str)>,
    ) -> Result<(), AgentError> {
        let mut stmt = conn
            .prepare(
                "INSERT INTO messages (session_id, role, content, tool_call_id, name, tool_calls, reasoning_content, created_at, active)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare insert: {e}")))?;

        for (msg, created_at) in messages {
            let role = Self::stored_role(msg.role);
            let tool_calls_json = Self::serialize_tool_calls(msg)?;

            stmt.execute(rusqlite::params![
                session_id,
                role,
                msg.content.as_deref(),
                msg.tool_call_id.as_deref(),
                msg.name.as_deref(),
                tool_calls_json.as_deref(),
                msg.reasoning_content.as_deref(),
                created_at,
            ])
            .map_err(|e| AgentError::Io(format!("Failed to insert message: {e}")))?;
        }

        Ok(())
    }

    /// Save a human-readable session log as markdown.
    pub fn save_session_log(
        &self,
        session_id: &str,
        messages: &[Message],
        model: Option<&str>,
    ) -> Result<PathBuf, AgentError> {
        hermes_config::create_dir_owner_only(&self.sessions_dir)
            .map_err(|e| AgentError::Io(format!("Failed to create sessions dir: {e}")))?;

        let timestamp = jiff::Timestamp::now().strftime("%Y-%m-%d_%H%M%S");
        let filename = format!("{timestamp}-{session_id}.md");
        let path = self.sessions_dir.join(&filename);

        let mut content = String::new();
        content.push_str(&format!("# Session: {session_id}\n\n"));
        if let Some(m) = model {
            content.push_str(&format!("Model: {m}\n"));
        }
        content.push_str(&format!(
            "Date: {}\n\n---\n\n",
            jiff::Timestamp::now().strftime("%Y-%m-%d %H:%M:%S UTC")
        ));

        for msg in messages {
            let role_label = match msg.role {
                MessageRole::System => "🔧 System",
                MessageRole::User => "👤 User",
                MessageRole::Assistant => "🤖 Assistant",
                MessageRole::Tool => "🔨 Tool",
            };

            content.push_str(&format!("### {role_label}\n\n"));

            if let Some(ref text) = msg.content {
                content.push_str(text);
                content.push_str("\n\n");
            }

            if let Some(ref tool_calls) = msg.tool_calls {
                for tc in tool_calls {
                    content.push_str(&format!(
                        "**Tool call:** `{}({})`\n\n",
                        tc.function.name, tc.function.arguments
                    ));
                }
            }
        }

        std::fs::write(&path, &content)
            .map_err(|e| AgentError::Io(format!("Failed to write session log: {e}")))?;

        Ok(path)
    }

    /// Save messages in trajectory format for RL training.
    pub fn save_trajectory(
        &self,
        session_id: &str,
        messages: &[Message],
        user_query: &str,
        completed: bool,
    ) -> Result<PathBuf, AgentError> {
        hermes_config::create_dir_owner_only(&self.trajectories_dir)
            .map_err(|e| AgentError::Io(format!("Failed to create trajectories dir: {e}")))?;

        let timestamp = jiff::Timestamp::now().strftime("%Y-%m-%d_%H%M%S");
        let filename = format!("{timestamp}-{session_id}.json");
        let path = self.trajectories_dir.join(&filename);

        let trajectory = serde_json::json!({
            "session_id": session_id,
            "user_query": user_query,
            "completed": completed,
            "timestamp": hermes_core::time::now_rfc3339(),
            "messages": messages,
            "turn_count": messages.iter().filter(|m| m.role == MessageRole::Assistant).count(),
        });

        let json_str = serde_json::to_string_pretty(&trajectory)
            .map_err(|e| AgentError::Io(format!("Failed to serialize trajectory: {e}")))?;

        std::fs::write(&path, &json_str)
            .map_err(|e| AgentError::Io(format!("Failed to write trajectory: {e}")))?;

        Ok(path)
    }

    /// Load persisted full system prompt for prefix-cache continuity (Python `sessions.system_prompt`).
    pub fn get_system_prompt(&self, session_id: &str) -> Result<Option<String>, AgentError> {
        self.query_system_prompt(
            "SELECT system_prompt FROM sessions WHERE id = ?1",
            [session_id],
            |row| row.get(0),
        )
    }

    pub(crate) fn chat_system_prompt(
        &self,
        session_id: &str,
        conversation: Option<&str>,
        settings: PromptSettings<'_>,
    ) -> Result<Option<ChatPrompt>, AgentError> {
        let mut legacy = false;
        let prompt = self.query_system_prompt(
            "SELECT system_prompt,
                 CASE WHEN model_config IS NULL THEN model
                      WHEN json_valid(model_config)
                      THEN json_extract(model_config, '$._legacy_prompt_model')
                 END AS legacy_model
             FROM sessions WHERE id = ?1
             AND CASE WHEN legacy_model IS NOT NULL THEN
                 platform = 'desktop' AND ?2 IS NULL AND legacy_model = ?3
             WHEN json_valid(model_config) THEN
                 json_extract(model_config, '$._conversation') IS ?2
                 AND json_extract(model_config, '$._prompt_model') = ?3
                 AND json_extract(model_config, '$._prompt_personality') IS ?4
             END",
            rusqlite::params![
                session_id,
                conversation,
                settings.model,
                settings.personality
            ],
            |row| {
                legacy = !matches!(row.get_ref(1)?, rusqlite::types::ValueRef::Null);
                row.get(0)
            },
        )?;
        Ok(if legacy {
            prompt.and_then(|text| legacy_chat_prompt(text, settings.personality))
        } else {
            prompt.map(ChatPrompt::Stored)
        })
    }

    fn query_system_prompt(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        read: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<Option<String>>,
    ) -> Result<Option<String>, AgentError> {
        self.ensure_db()?;
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        match conn.query_row(sql, params, read) {
            Ok(s) => Ok(s.filter(|t| !t.trim().is_empty())),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(AgentError::Io(format!("Failed to read system_prompt: {e}"))),
        }
    }

    /// Load a previous session from SQLite.
    pub fn load_session(&self, session_id: &str) -> Result<Vec<Message>, AgentError> {
        let mut messages = Vec::new();
        self.visit_session_rows(session_id, |role, row| {
            let content = row.get(1)?;
            let tool_call_id = row.get(2)?;
            let name = row.get(3)?;
            let tool_calls_json: Option<String> = row.get(4)?;
            let reasoning_content = row.get(5)?;
            messages.push(Message {
                role,
                content,
                tool_calls: tool_calls_json.and_then(|json| serde_json::from_str(&json).ok()),
                tool_call_id,
                name,
                reasoning_content,
                anthropic_content_blocks: None,
                cache_control: None,
            });
            Ok(())
        })?;
        Ok(messages)
    }
}

impl SessionImport<'_> {
    /// Add one session as recorded, with each message's own time.
    pub fn add_session(&self, session: &ImportedSession<'_>) -> Result<(), AgentError> {
        self.conn
            .execute(
                "INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count,
                     system_prompt, parent_session_id, model_config, end_reason, ended_at)
                 VALUES (?1, COALESCE(?2, 'unknown'), COALESCE(?3, 'cli'), ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                rusqlite::params![
                    session.id,
                    session.model,
                    session.platform,
                    session.created_at,
                    session.updated_at,
                    session.title,
                    session.messages.len() as i64,
                    session.system_prompt,
                    session.parent_session_id,
                    session.model_config,
                    session.end_reason,
                    session.ended_at,
                ],
            )
            .map_err(|e| AgentError::Io(format!("Failed to insert imported session: {e}")))?;
        SessionPersistence::insert_messages(
            self.conn,
            session.id,
            session
                .messages
                .iter()
                .map(|(message, time)| (message, time.as_str())),
        )
    }
}
