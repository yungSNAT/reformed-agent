//! An upstream Hermes home attached read-only (`REFORMED_ATTACH_HERMES_HOME`).
//!
//! Its skills are offered after this home's own and its sessions merged with
//! them; this home's win on a skill name or session ID both hold, and every
//! write goes to this home. Its
//! `state.db` is opened read-only and `immutable`, which takes no lock and
//! creates or writes no sidecar file. Unapplied journal or WAL changes are
//! refused, as only Hermes can apply them.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::OnceCell;

use async_trait::async_trait;
use hermes_core::{AgentError, Skill, SkillMeta, SkillProvider, ToolError};
use rusqlite::{config::DbConfig, Connection, OpenFlags};
use serde_json::{json, Value};

use super::session_search::SqliteSessionSearchBackend;
use crate::tools::session_search::SessionSearchBackend;

/// Upstream `state.db` schema versions (its `schema_version` table) whose
/// sessions are searched; Hermes Agent v1.0.3 writes 35.
pub const STATE_SCHEMA_VERSIONS: [i64; 1] = [35];

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// A sidecar's state: absent, an empty or non-empty regular file, or something
/// else (a link or special file), which SQLite would follow and is refused.
enum Sidecar {
    Absent,
    Empty,
    Full,
    Other,
}

fn sidecar_state(path: &Path) -> Result<Sidecar, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Sidecar::Absent),
        Err(_) => Err("a state.db sidecar could not be checked".into()),
        Ok(meta) if !meta.is_file() => Ok(Sidecar::Other),
        Ok(meta) if meta.len() == 0 => Ok(Sidecar::Empty),
        Ok(_) => Ok(Sidecar::Full),
    }
}

/// Opens a Hermes `state.db` read-only and `immutable`, refusing unapplied
/// changes and linked sidecars.
pub fn open_state_db(path: &Path) -> Result<Connection, String> {
    check_sidecars(path)?;
    open_sqlite_immutable(path)
}

fn check_sidecars(path: &Path) -> Result<(), String> {
    const RERUN: &str = "start and stop Hermes once, then run this again";
    let (journal, wal, shm) = (
        sidecar_state(&sidecar(path, "-journal"))?,
        sidecar_state(&sidecar(path, "-wal"))?,
        sidecar_state(&sidecar(path, "-shm"))?,
    );
    if [&journal, &wal, &shm]
        .iter()
        .any(|state| matches!(state, Sidecar::Other))
    {
        return Err("a state.db sidecar file is a link or special file".into());
    }
    if matches!(journal, Sidecar::Full) {
        return Err(format!(
            "an unfinished write is in state.db-journal; {RERUN}"
        ));
    }
    // A read-only open of a WAL database still writes, and can create,
    // state.db-shm; only the immutable open leaves the Hermes home as it is.
    if matches!(wal, Sidecar::Full) {
        return Err(format!(
            "unapplied changes are in state.db-wal; stop Hermes if it runs, else {RERUN}"
        ));
    }
    Ok(())
}

fn open_sqlite_immutable(path: &Path) -> Result<Connection, String> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        .union(OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .union(OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .union(OpenFlags::SQLITE_OPEN_URI);
    Connection::open_with_flags(immutable_uri(path)?, flags)
        .and_then(|conn| {
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
            conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
            Ok(conn)
        })
        .map_err(|e| state_db_failure(&e))
}

/// A fixed reason for an unreadable `state.db`, never a stored value.
pub fn state_db_failure(error: &rusqlite::Error) -> String {
    match error.sqlite_error_code() {
        Some(code) => format!("could not be read as a Hermes session database ({code:?})"),
        None => "could not be read as a Hermes session database".into(),
    }
}

/// `file:` URI with every byte outside the unreserved set percent-encoded.
fn immutable_uri(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or("its path is not valid Unicode")?;
    #[cfg(windows)]
    let text = windows_uri_path(text)?;
    let mut uri = String::from("file:");
    for byte in text.bytes() {
        if matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':')
        {
            uri.push(char::from(byte));
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri.push_str("?mode=ro&immutable=1");
    Ok(uri)
}

#[cfg(any(windows, test))]
fn windows_uri_path(text: &str) -> Result<String, String> {
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    match text.as_bytes() {
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\' | b'/', ..] => {
            Ok(format!("/{}", text.replace('\\', "/")))
        }
        _ => Err("it is not on a local drive; copy the Hermes home to one first".into()),
    }
}

/// Startup checks availability without copying the database. Search checks the schema.
pub fn check_attached_state_db(path: &Path) -> Result<(), String> {
    attached_state_file(path).map(drop)
}

fn attached_state_file(path: &Path) -> Result<fs::File, String> {
    if let Some(home) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if !hermes_config::paths::is_attachment_dir(home) {
            return Err("the attached home is not a regular directory".into());
        }
    }
    check_sidecars(path)?;
    #[cfg(not(unix))]
    fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| "not in the attached home".to_string())?;
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let src = opts
        .open(path)
        .map_err(|_| "not in the attached home".to_string())?;
    src.metadata()
        .ok()
        .filter(|m| m.is_file())
        .ok_or_else(|| "not in the attached home".to_string())?;
    Ok(src)
}

/// Only let SQLite open a private copy of the checked regular file.
fn copy_nofollow_state_db(path: &Path) -> Result<tempfile::TempDir, String> {
    // SQLite may put its temporary search index elsewhere than the private copy.
    let sqlite_temp = std::env::var_os("SQLITE_TMPDIR").filter(|dir| !dir.is_empty());
    copy_state_db_in(
        path,
        &std::env::temp_dir(),
        sqlite_temp.as_deref().map(Path::new),
    )
}

fn copy_state_db_in(
    path: &Path,
    temp: &Path,
    sqlite_temp: Option<&Path>,
) -> Result<tempfile::TempDir, String> {
    let mut src = attached_state_file(path)?;
    let home = path
        .parent()
        .ok_or("missing attached home")?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let outside_home = |dir: &Path| {
        let real = dir.canonicalize().map_err(|e| e.to_string())?;
        if real.starts_with(&home) {
            return Err("The temporary folder is inside the attached home.".to_string());
        }
        Ok(real)
    };
    let temp = outside_home(temp)?;
    if let Some(dir) = sqlite_temp {
        outside_home(dir)?;
    }
    // Restrict both at creation, before any session data reaches disk.
    let mut output = fs::OpenOptions::new();
    output.write(true).create_new(true);
    #[cfg(unix)]
    let dir = {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        output.mode(0o600);
        tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&temp)
    };
    #[cfg(not(unix))]
    let dir = tempfile::tempdir_in(&temp);
    let dir = dir.map_err(|e| e.to_string())?;
    let mut dst = output
        .open(dir.path().join("state.db"))
        .map_err(|e| e.to_string())?;
    std::io::copy(&mut src, &mut dst).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn validate_schema_on_copy(copy_path: &Path) -> Result<(), String> {
    let conn = open_sqlite_immutable(copy_path)?;
    let failed = |error: rusqlite::Error| state_db_failure(&error);
    let user_version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(failed)?;
    let version = conn
        .query_row("SELECT MAX(version) FROM schema_version", [], |row| {
            row.get::<_, Option<i64>>(0)
        })
        .unwrap_or(None);
    let pinned = STATE_SCHEMA_VERSIONS
        .map(|version| version.to_string())
        .join(", ");
    match version {
        _ if user_version != 0 => Err(format!(
            "its user_version is {user_version}, which Hermes never sets; this build reads schema version {pinned} only"
        )),
        Some(version) if STATE_SCHEMA_VERSIONS.contains(&version) => Ok(()),
        Some(version) => Err(format!(
            "schema version {version} found; this build reads version {pinned} only"
        )),
        None => Err(format!(
            "no Hermes schema version found; this build reads version {pinned} only"
        )),
    }
}

/// Validates an attached home's `state.db` via a private `O_NOFOLLOW` copy and checks that its
/// schema version is one of [`STATE_SCHEMA_VERSIONS`].
pub fn open_attached_state_db(path: &Path) -> Result<(), String> {
    let copy_dir = copy_nofollow_state_db(path)?;
    validate_schema_on_copy(&copy_dir.path().join("state.db"))
}

/// Upstream sessions and messages in this build's search schema: times as
/// RFC 3339, JSON-encoded content decoded (a string to its text, other JSON
/// kept as JSON text, invalid JSON as stored), metadata rows left out.
const COPY_SQL: &str = "
INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count,
                      parent_session_id, model_config, end_reason, ended_at)
SELECT s.id, s.model, s.source,
       strftime('%Y-%m-%dT%H:%M:%fZ', s.started_at, 'unixepoch'),
       strftime('%Y-%m-%dT%H:%M:%fZ', COALESCE(s.last_activity_at, s.ended_at, s.started_at), 'unixepoch'),
       s.title,
       (SELECT COUNT(*) FROM upstream.messages m WHERE m.session_id = s.id AND m.active = 1),
       s.parent_session_id, s.model_config, s.end_reason,
       strftime('%Y-%m-%dT%H:%M:%fZ', s.ended_at, 'unixepoch')
FROM upstream.sessions s;
INSERT INTO messages (session_id, role, content, tool_call_id, tool_calls, created_at, active)
SELECT m.session_id, m.role,
       CASE WHEN substr(CAST(m.content AS BLOB), 1, 6) = x'006a736f6e3a'
            THEN (SELECT CASE WHEN NOT json_valid(j) THEN j
                               WHEN json_type(j) = 'text' THEN json_extract(j, '$')
                               ELSE j END
                  FROM (SELECT CAST(substr(CAST(m.content AS BLOB), 7) AS TEXT) AS j))
            ELSE m.content END,
       m.tool_call_id, m.tool_calls,
       strftime('%Y-%m-%dT%H:%M:%fZ', m.timestamp, 'unixepoch'), m.active
FROM upstream.messages m WHERE m.role <> 'session_meta' ORDER BY m.id;
DETACH DATABASE upstream;";

/// Searches the attached `state.db` through a private `O_NOFOLLOW` copy so SQLite never opens
/// or attaches the untrusted path directly.
fn search_copy(state_db: &Path) -> Result<Box<dyn SessionSearchBackend>, String> {
    let copy_dir = copy_nofollow_state_db(state_db)?;
    let copy_path = copy_dir.path().join("state.db");
    validate_schema_on_copy(&copy_path)?;
    let uri = immutable_uri(&copy_path)?;
    SqliteSessionSearchBackend::temporary(|copy| {
        copy.execute("ATTACH DATABASE ?1 AS upstream", [&uri])?;
        copy.execute_batch(COPY_SQL)
    })
    .map(|copy| Box::new(copy.with_max_limit(10)) as Box<dyn SessionSearchBackend>)
    .map_err(|error| error.to_string())
}

/// This home's session search merged with the attached home's.
pub struct AttachedSessionSearch {
    own: Arc<dyn SessionSearchBackend>,
    state_db: PathBuf,
    attached: OnceCell<Box<dyn SessionSearchBackend>>,
}

/// `own` with the attached home's sessions added, when a home is attached.
pub fn with_attached_sessions(
    own: Arc<dyn SessionSearchBackend>,
    home: Option<PathBuf>,
) -> Arc<dyn SessionSearchBackend> {
    match home {
        Some(home) => Arc::new(AttachedSessionSearch {
            own,
            state_db: home.join("state.db"),
            attached: OnceCell::new(),
        }),
        None => own,
    }
}

fn payload(text: &str) -> Result<Value, ToolError> {
    let value: Value =
        serde_json::from_str(text).map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
    if !value.is_object()
        || value.get("results").is_some_and(|rows| {
            !rows
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_object))
        })
    {
        return Err(ToolError::ExecutionFailed(
            "Invalid session search results".into(),
        ));
    }
    Ok(value)
}

fn results(payload: &Value) -> Vec<Value> {
    payload["results"].as_array().cloned().unwrap_or_default()
}

/// Both homes' results cut to `limit`, so neither crowds the other out:
/// recent sessions newest first by last activity, this home's first on a tie;
/// query results, which carry no comparable score, alternate from this
/// home's. A session ID both homes hold keeps this home's result only.
fn merge_results(own: Vec<Value>, attached: Vec<Value>, recent: bool, limit: usize) -> Vec<Value> {
    let attached = attached
        .into_iter()
        .filter(|result| {
            !own.iter()
                .any(|own| own["session_id"] == result["session_id"])
        })
        .map(|mut result| {
            result["home"] = json!("attached");
            result
        })
        .collect::<Vec<_>>();
    let mut merged = Vec::new();
    if recent {
        merged.extend(own);
        merged.extend(attached);
        merged.sort_by_key(|result| {
            std::cmp::Reverse(SqliteSessionSearchBackend::parse_timestamp_utc(
                result["last_active"].as_str(),
            ))
        });
    } else {
        let (mut own, mut attached) = (own.into_iter(), attached.into_iter());
        loop {
            let pair: Vec<_> = own.next().into_iter().chain(attached.next()).collect();
            if pair.is_empty() {
                break;
            }
            merged.extend(pair);
        }
    }
    merged.truncate(limit);
    merged
}

#[async_trait]
impl SessionSearchBackend for AttachedSessionSearch {
    async fn search(
        &self,
        query: Option<&str>,
        role_filter: Option<&str>,
        limit: usize,
        current_session_id: Option<&str>,
    ) -> Result<String, ToolError> {
        let effective_limit = limit.clamp(1, 5);
        let own = self
            .own
            .search(query, role_filter, effective_limit, current_session_id)
            .await?;
        let mut merged = payload(&own)?;
        let own_results = results(&merged);
        let attached_limit = effective_limit.saturating_add(own_results.len());
        // Share a successful index. A temporary journal or read error can clear.
        let index = self
            .attached
            .get_or_try_init(|| async {
                let state_db = self.state_db.clone();
                tokio::task::spawn_blocking(move || search_copy(&state_db))
                    .await
                    .map_err(|e| e.to_string())?
            })
            .await;
        let attached = match index {
            Ok(backend) => backend
                .search(query, role_filter, attached_limit, current_session_id)
                .await
                .and_then(|text| payload(&text))
                .map_err(|error| error.to_string()),
            Err(reason) => Err(reason),
        };
        let attached = match attached {
            Ok(attached) => attached,
            Err(reason) => {
                merged["attached_home_error"] = json!(format!("state.db: {reason}"));
                return Ok(merged.to_string());
            }
        };
        let recent = query.map_or("", str::trim).is_empty();
        let results = merge_results(own_results, results(&attached), recent, effective_limit);
        merged["count"] = json!(results.len());
        merged["results"] = Value::Array(results);
        if let Some(searched) = attached["sessions_searched"].as_u64() {
            let own = merged["sessions_searched"].as_u64().unwrap_or(0);
            merged["sessions_searched"] = json!(own.saturating_add(searched));
        }
        Ok(merged.to_string())
    }
}

/// This home's skills, then the attached home's under names this home lacks.
pub struct AttachedSkills {
    own: Arc<dyn SkillProvider>,
    attached: hermes_skills::SkillManager,
}

/// `own` with the attached home's skills added, when that home has a
/// `skills` folder; a missing one is never created.
pub fn with_attached_skills(
    own: Arc<dyn SkillProvider>,
    home: Option<PathBuf>,
) -> Arc<dyn SkillProvider> {
    match home.and_then(|home| hermes_config::paths::attached_skills_dir(&home)) {
        Some(dir) => Arc::new(AttachedSkills {
            own,
            attached: hermes_skills::SkillManager::new(Arc::new(
                hermes_skills::FileSkillStore::new(dir),
            )),
        }),
        None => own,
    }
}

#[async_trait]
impl SkillProvider for AttachedSkills {
    async fn create_skill(
        &self,
        name: &str,
        content: &str,
        category: Option<&str>,
    ) -> Result<Skill, AgentError> {
        self.own.create_skill(name, content, category).await
    }

    async fn get_skill(&self, name: &str) -> Result<Option<Skill>, AgentError> {
        match self.own.get_skill(name).await? {
            Some(skill) => Ok(Some(skill)),
            None => self.attached.get_skill(name).await,
        }
    }

    async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError> {
        let mut skills = self.own.list_skills().await?;
        for skill in self.attached.list_skills().await? {
            if !skills.iter().any(|own| own.name == skill.name) {
                skills.push(skill);
            }
        }
        Ok(skills)
    }

    /// An attached skill this home lacks is edited as a new copy in this home.
    async fn update_skill(&self, name: &str, content: &str) -> Result<Skill, AgentError> {
        if self.own.get_skill(name).await?.is_none() {
            if let Some(skill) = self.attached.get_skill(name).await? {
                return self
                    .own
                    .create_skill(name, content, skill.category.as_deref())
                    .await;
            }
        }
        self.own.update_skill(name, content).await
    }

    async fn delete_skill(&self, name: &str) -> Result<(), AgentError> {
        self.own.delete_skill(name).await
    }
}

#[cfg(test)]
#[path = "attached_home_tests.rs"]
mod tests;
