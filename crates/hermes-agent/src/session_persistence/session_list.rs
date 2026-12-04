/// A stored session as a sidebar lists it: its own row's fields, nothing from its messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionListing {
    pub id: String,
    pub title: Option<String>,
    pub platform: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: u64,
    /// The start of the first user message's text, at most [`PREVIEW_CHARS`] characters; empty
    /// when the session has none.
    pub preview: String,
}

/// How much of a session's first user message a listing keeps.
pub const PREVIEW_CHARS: i64 = 120;

/// One page of [`SessionPersistence::list_session_page`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPage {
    pub sessions: Vec<SessionListing>,
    /// Where the next page starts, or `None` when this one reached the last row.
    pub next_offset: Option<usize>,
}

impl SessionPersistence {
    /// Up to `limit` sessions after the first `offset`, newest start first. It reads the
    /// `sessions` table for the rows and, for the rows of the page only, the start of each
    /// session's first user message (an index lookup on `session_id`, then the rows of that one
    /// session up to its first user message, never every transcript), so a page costs a sort of
    /// the session rows and `offset + limit` of them read. Tool-run sessions
    /// are left out. A row whose fields cannot be read is skipped but still counted in
    /// `next_offset`, so a page can hold fewer than `limit`. No database, or none with a
    /// `sessions` table, is an empty page and is not created.
    pub fn list_session_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<SessionPage, AgentError> {
        let empty = SessionPage {
            sessions: Vec::new(),
            next_offset: None,
        };
        if !self.db_path.exists() {
            return Ok(empty);
        }
        let conn = Self::connect(&self.db_path)
            .map_err(|e| AgentError::Io(format!("Failed to open sessions db: {e}")))?;
        let mut stmt = match conn.prepare(
            "SELECT p.id, p.title, p.platform, p.created_at, p.updated_at, p.message_count,
                    (SELECT substr(m.content, 1, ?3) FROM messages m
                     WHERE m.session_id = p.id AND m.role = 'user' AND m.active = 1
                     ORDER BY m.id LIMIT 1)
             FROM (SELECT * FROM sessions WHERE COALESCE(platform, '') <> 'tool'
                   ORDER BY created_at DESC, id DESC LIMIT ?1 OFFSET ?2) p
             ORDER BY p.created_at DESC, p.id DESC",
        ) {
            Ok(stmt) => stmt,
            Err(rusqlite::Error::SqliteFailure(_, Some(message)))
                if message.contains("no such table") =>
            {
                return Ok(empty);
            }
            Err(e) => return Err(AgentError::Io(format!("Failed to list sessions: {e}"))),
        };
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let rows = stmt
            .query_map(
                rusqlite::params![count(limit.saturating_add(1)), count(offset), PREVIEW_CHARS],
                |row| {
                    Ok(SessionListing {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        platform: row.get(2)?,
                        created_at: row.get(3)?,
                        updated_at: row.get(4)?,
                        message_count: u64::try_from(row.get::<_, Option<i64>>(5)?.unwrap_or(0))
                            .unwrap_or(0),
                        preview: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
                    })
                },
            )
            .map_err(|e| AgentError::Io(format!("Failed to list sessions: {e}")))?
            .collect::<Vec<_>>();
        let more = rows.len() > limit;
        Ok(SessionPage {
            sessions: rows.into_iter().take(limit).filter_map(Result::ok).collect(),
            next_offset: more.then(|| offset.saturating_add(limit)),
        })
    }
}
