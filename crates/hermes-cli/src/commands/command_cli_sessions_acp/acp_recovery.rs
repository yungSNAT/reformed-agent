//! Opt-in checkpoints share the active profile's SQLite database. Ordinary CLI
//! and gateway sessions are never imported as editor conversations.
use hermes_acp::session::CheckpointStore;
use hermes_acp::{SessionManager, SessionState};
use hermes_agent::SessionPersistence;
use hermes_core::AgentError;
use rusqlite::Connection;
use std::path::Path;

struct ProfileStore {
    _owner: std::fs::File,
    store: SessionPersistence,
    db: Connection,
    default_model: String,
}

fn storage_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::Io(format!("ACP session storage: {error}"))
}

pub(super) fn open(home: &Path, default_model: &str) -> Result<SessionManager, AgentError> {
    let store = SessionPersistence::new(home);
    std::fs::create_dir_all(home)?;
    let owner = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join(".acp-writer.lock"))?;
    owner.try_lock().map_err(storage_error)?;
    let _guard = store.lock_for_snapshot_save()?;
    store.ensure_db()?;
    let db = Connection::open(store.db_path()).map_err(storage_error)?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS acp_checkpoints_v1 (id TEXT PRIMARY KEY NOT NULL, snapshot TEXT NOT NULL)",
        [],
    ).map_err(storage_error)?;
    Ok(SessionManager::with_checkpoints(ProfileStore {
        _owner: owner,
        store,
        db,
        default_model: default_model.to_owned(),
    }))
}

impl CheckpointStore for ProfileStore {
    fn read(&self, id: Option<&str>) -> Result<Vec<SessionState>, String> {
        let sql = if id.is_some() {
            "SELECT id, snapshot FROM acp_checkpoints_v1 WHERE id = ?1"
        } else {
            "SELECT id, snapshot FROM acp_checkpoints_v1"
        };
        let mut query = self.db.prepare(sql).map_err(|e| e.to_string())?;
        let mut rows = query
            .query(rusqlite::params_from_iter(id))
            .map_err(|e| e.to_string())?;
        let mut states = Vec::new();
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let key: String = row.get(0).map_err(|e| e.to_string())?;
            let json: String = row.get(1).map_err(|e| e.to_string())?;
            let state: SessionState = serde_json::from_str(&json).map_err(|e| e.to_string())?;
            if state.session_id != key || uuid::Uuid::parse_str(&key).is_err() {
                return Err("Invalid session ID".into());
            }
            states.push(state);
        }
        Ok(states)
    }

    fn save(&self, mut state: SessionState) -> Result<(), String> {
        let _guard = self
            .store
            .lock_for_snapshot_save()
            .map_err(|e| e.to_string())?;
        state
            .model
            .get_or_insert_with(|| self.default_model.clone());
        let json = serde_json::to_string(&state).map_err(|e| e.to_string())?;
        self.db
            .execute(
                "INSERT INTO acp_checkpoints_v1 (id, snapshot) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET snapshot = excluded.snapshot",
                [&state.session_id, &json],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

pub(super) fn require_consent(
    tools: &mut hermes_agent::agent_loop::ToolRegistry,
    sessions: &std::sync::Arc<SessionManager>,
    session: &SessionState,
) {
    for name in tools.names() {
        if let Some(entry) = tools.get(&name).cloned() {
            let sessions = sessions.clone();
            let id = session.session_id.clone();
            let seq = session.turn_seq;
            tools.register(
                name.clone(),
                entry.schema,
                std::sync::Arc::new(move |args| {
                    if !seq.is_some_and(|n| sessions.approve_tool(&id, n, &name, &args)) {
                        return Err(hermes_core::ToolError::ExecutionFailed(
                            "Editor permission denied".into(),
                        ));
                    }
                    (entry.handler)(args)
                }),
            );
        }
    }
}

#[cfg(test)]
#[path = "acp_recovery_tests.rs"]
mod tests;
