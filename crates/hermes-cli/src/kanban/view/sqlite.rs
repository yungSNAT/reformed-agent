// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Strictly read-only SQLite Kanban database discovery and snapshot queries.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use hermes_core::AgentError;
use rusqlite::{ffi, types::ValueRef, Connection, ErrorCode, OpenFlags};

use super::source::{clean_opt, sanitize_text};
use super::{normalize_column_name, BoardSnapshot, SourceKind, ViewCard};

const MAX_CURRENT_SLUG_BYTES: u64 = 256;
const SQLITE_BUSY_TIMEOUT_MS: u64 = 500;

/// Discover upstream-layout SQLite boards (`<home>/kanban.db` and
/// `<home>/kanban/boards/*/kanban.db`) without touching lock files, returning
/// healthy boards plus warnings for any skipped corrupt/unreadable sources.
pub(super) fn discover_sqlite_boards(home: &Path) -> (Vec<BoardSnapshot>, Vec<String>) {
    let mut warnings = Vec::new();
    let current_slug = read_sqlite_current_slug(home, &mut warnings);
    let mut discovered: Vec<(String, PathBuf)> = Vec::new();
    let default_db = home.join("kanban.db");
    if default_db.is_file() {
        discovered.push(("default".to_string(), default_db));
    }
    let boards_dir = home.join("kanban").join("boards");
    for (name, dir) in list_sqlite_board_dirs_checked(&boards_dir, &mut warnings) {
        let db = dir.join("kanban.db");
        if db.is_file() {
            discovered.push((name, db));
        }
    }

    let mut out = Vec::with_capacity(discovered.len());
    for (slug, db_path) in discovered {
        let is_current = current_slug
            .as_deref()
            .map(|c| c.eq_ignore_ascii_case(&slug))
            .unwrap_or_else(|| slug == "default");
        match read_sqlite_board_readonly(&db_path, &slug, is_current) {
            Ok(board) => out.push(board),
            Err(err) => warnings.push(sanitize_text(&err.to_string())),
        }
    }
    (out, warnings)
}

pub(super) fn list_sqlite_board_dirs(boards_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut ignored = Vec::new();
    list_sqlite_board_dirs_checked(boards_dir, &mut ignored)
}

fn list_sqlite_board_dirs_checked(
    boards_dir: &Path,
    warnings: &mut Vec<String>,
) -> Vec<(String, PathBuf)> {
    let entries = match std::fs::read_dir(boards_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            warnings.push(sanitize_text(&format!(
                "read {} failed: {err}",
                boards_dir.display()
            )));
            return Vec::new();
        }
    };
    let mut dirs: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name.starts_with('_') {
                return None;
            }
            let path = entry.path();
            path.is_dir().then_some((name, path))
        })
        .collect();
    dirs.sort_by(|a, b| a.0.cmp(&b.0));
    dirs
}

fn read_sqlite_current_slug(home: &Path, warnings: &mut Vec<String>) -> Option<String> {
    let path = home.join("kanban").join("current");
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => {
            warnings.push(sanitize_text(&format!(
                "read {} failed: {err}",
                path.display()
            )));
            return None;
        }
    };
    let mut raw = String::new();
    if let Err(err) = file.take(MAX_CURRENT_SLUG_BYTES).read_to_string(&mut raw) {
        warnings.push(sanitize_text(&format!(
            "read {} failed: {err}",
            path.display()
        )));
        return None;
    }
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub(super) fn board_slug_from_db_path(path: &Path) -> String {
    path.parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .map(sanitize_text)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "board".to_string())
}

/// Build a SQLite `file:` URI for read-only opens across Unix, Windows drive and UNC paths.
pub(crate) fn sqlite_readonly_uri(path: &Path, immutable: bool) -> Result<String, AgentError> {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = abs.to_str().ok_or_else(|| {
        AgentError::Config(format!("SQLite path is not valid UTF-8: {}", abs.display()))
    })?;
    Ok(sqlite_readonly_uri_from_str(text, immutable, cfg!(windows)))
}

/// Pure SQLite `file:` URI builder handling Unix, `//`, Windows drives, `\\?\` and UNC shares.
pub(crate) fn sqlite_readonly_uri_from_str(
    raw: &str,
    immutable: bool,
    windows_paths: bool,
) -> String {
    let query = if immutable {
        "mode=ro&immutable=1"
    } else {
        "mode=ro"
    };
    if windows_paths {
        let normalized = raw.replace('\\', "/");
        if let Some(rest) = strip_unc_prefix(&normalized) {
            return format!("file:////{}?{query}", percent_encode_uri_path(rest));
        }
        let clean = normalized.strip_prefix("//?/").unwrap_or(&normalized);
        if is_windows_drive_path(clean) {
            return format!("file:///{}?{query}", percent_encode_uri_path(clean));
        }
        return format!("file:{}?{query}", percent_encode_uri_path(clean));
    }
    let unix_path = if raw.starts_with("//") {
        format!("/{}", raw.trim_start_matches('/'))
    } else {
        raw.to_string()
    };
    format!("file:{}?{query}", percent_encode_uri_path(&unix_path))
}

fn strip_unc_prefix(normalized: &str) -> Option<&str> {
    if normalized
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("//?/UNC/"))
    {
        return normalized.get(8..);
    }
    if normalized.starts_with("//") && !normalized.starts_with("//?/") {
        return Some(normalized.trim_start_matches('/'));
    }
    None
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes.get(1) == Some(&b':')
        && matches!(bytes.get(2), None | Some(b'/'))
}

fn percent_encode_uri_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3F"),
            '#' => out.push_str("%23"),
            ' ' => out.push_str("%20"),
            _ => out.push(ch),
        }
    }
    out
}

enum SqliteReadErr {
    RetryImmutable(String),
    Fatal(AgentError),
}

impl SqliteReadErr {
    fn into_agent_error(self) -> AgentError {
        match self {
            Self::RetryImmutable(msg) => AgentError::Io(msg),
            Self::Fatal(err) => err,
        }
    }
}

/// Whether `immutable=1` may be tried: only when SQLite cannot open or use the `-shm` file, or
/// cannot create a missing `-wal` file because the folder is read-only.
/// Every other failure is reported, above all `SQLITE_READONLY_ROLLBACK`: an immutable open
/// ignores a hot rollback journal and would show half-committed rows.
pub(super) fn is_retryable_sqlite_err(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == ErrorCode::CannotOpen
                || matches!(
                    failure.extended_code,
                    ffi::SQLITE_READONLY_RECOVERY
                        | ffi::SQLITE_READONLY_CANTLOCK
                        | ffi::SQLITE_READONLY_CANTINIT
                        | ffi::SQLITE_READONLY_DIRECTORY
                )
    )
}

fn map_sqlite_err(op: &str, path: &Path, err: rusqlite::Error) -> SqliteReadErr {
    let msg = format!("{op} {} failed: {err}", path.display());
    if is_retryable_sqlite_err(&err) {
        SqliteReadErr::RetryImmutable(msg)
    } else {
        SqliteReadErr::Fatal(AgentError::Io(msg))
    }
}

/// Read a SQLite Kanban board inside a short `BEGIN DEFERRED` / `ROLLBACK` snapshot,
/// retrying the full snapshot with `?mode=ro&immutable=1` if SQLite cannot use `-shm`
/// on an unwritable WAL directory, and closing the connection immediately afterwards.
pub(crate) fn read_sqlite_board_readonly(
    path: &Path,
    slug: &str,
    is_current: bool,
) -> Result<BoardSnapshot, AgentError> {
    let mut immutable_fallback = false;
    let cards = read_sqlite_snapshot(path, false)
        .or_else(|err| match err {
            SqliteReadErr::RetryImmutable(_) => {
                immutable_fallback = true;
                read_sqlite_snapshot(path, true)
            }
            SqliteReadErr::Fatal(fatal) => Err(SqliteReadErr::Fatal(fatal)),
        })
        .map_err(SqliteReadErr::into_agent_error)?;
    Ok(BoardSnapshot {
        id: sanitize_text(slug),
        name: sanitize_text(slug),
        source_label: sanitize_text(&path.display().to_string()),
        source_kind: SourceKind::Sqlite,
        is_current,
        immutable_fallback,
        cards,
    })
}

fn read_sqlite_snapshot(path: &Path, immutable: bool) -> Result<Vec<ViewCard>, SqliteReadErr> {
    let uri = sqlite_readonly_uri(path, immutable).map_err(SqliteReadErr::Fatal)?;
    let conn = open_readonly_snapshot(&uri).map_err(|err| map_sqlite_err("open", path, err))?;
    let result = query_sqlite_cards(&conn, path);
    let _ = conn.execute_batch("ROLLBACK;");
    drop(conn);
    result
}

/// Open `uri` so that it cannot write (read-only flags and `query_only`) and begin a snapshot.
pub(super) fn open_readonly_snapshot(uri: &str) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        .union(OpenFlags::SQLITE_OPEN_URI)
        .union(OpenFlags::SQLITE_OPEN_NO_MUTEX);
    let conn = Connection::open_with_flags(uri, flags)?;
    conn.execute_batch(&format!(
        "PRAGMA query_only = ON; PRAGMA busy_timeout = {SQLITE_BUSY_TIMEOUT_MS}; BEGIN DEFERRED;"
    ))?;
    Ok(conn)
}

fn query_sqlite_cards(conn: &Connection, path: &Path) -> Result<Vec<ViewCard>, SqliteReadErr> {
    let cols = sqlite_table_columns(conn, "tasks", path)?;
    if !cols.contains("id") || !cols.contains("title") || !cols.contains("status") {
        return Err(SqliteReadErr::Fatal(AgentError::Config(format!(
            "SQLite database {} lacks required `tasks` columns (id, title, status).",
            path.display()
        ))));
    }
    let dep_counts = query_sqlite_dep_counts(conn);
    let select = build_tasks_select_sql(&cols);
    let mut stmt = conn
        .prepare(&select)
        .map_err(|err| map_sqlite_err("prepare tasks query on", path, err))?;
    let rows = stmt
        .query_map([], |row| read_sqlite_task_row(row, &dep_counts))
        .map_err(|err| map_sqlite_err("query tasks on", path, err))?;
    let mut cards = Vec::new();
    for row in rows {
        cards.push(row.map_err(|err| map_sqlite_err("read task row on", path, err))?);
    }
    Ok(cards)
}

fn read_sqlite_task_row(
    row: &rusqlite::Row<'_>,
    dep_counts: &HashMap<String, usize>,
) -> rusqlite::Result<ViewCard> {
    let id = cell_text(row, 0)?.unwrap_or_default();
    let title = cell_text(row, 1)?.unwrap_or_default();
    let status = cell_text(row, 2)?.unwrap_or_default();
    let priority = match row.get_ref(3)? {
        ValueRef::Integer(p) => Some(p),
        _ => None,
    };
    let assignee = cell_text(row, 4)?;
    let tenant = cell_text(row, 5)?;
    let blocked = cell_text(row, 6)?;
    let run_id = cell_text(row, 7)?;
    let clean_col = normalize_column_name(&status);
    Ok(ViewCard {
        depends_count: dep_counts.get(&id).copied().unwrap_or(0),
        id: sanitize_text(&id),
        title: sanitize_text(&title),
        column: if clean_col.is_empty() {
            "todo".to_string()
        } else {
            clean_col
        },
        priority,
        assignee: clean_opt(assignee.as_deref()),
        tenant: clean_opt(tenant.as_deref()),
        blocked_reason: clean_opt(blocked.as_deref()),
        has_active_run: run_id.as_deref().is_some_and(|s| !s.trim().is_empty()),
        board_label: None,
    })
}

/// Read any cell as text. SQLite does not enforce declared types, and like upstream's
/// `_lossy_text` 1 odd cell must not stop the whole board loading.
fn cell_text(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<String>> {
    Ok(match row.get_ref(idx)? {
        ValueRef::Null => None,
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(n) => Some(n.to_string()),
        ValueRef::Text(raw) | ValueRef::Blob(raw) => {
            Some(String::from_utf8_lossy(raw).into_owned())
        }
    })
}

fn sqlite_table_columns(
    conn: &Connection,
    table: &str,
    path: &Path,
) -> Result<BTreeSet<String>, SqliteReadErr> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|err| map_sqlite_err("inspect schema on", path, err))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| map_sqlite_err("read schema on", path, err))?;
    let mut cols = BTreeSet::new();
    for col in rows {
        let name = col.map_err(|err| map_sqlite_err("read column on", path, err))?;
        cols.insert(name.to_ascii_lowercase());
    }
    Ok(cols)
}

/// Oldest first, which `visible_columns` keeps among cards of equal priority.
fn build_tasks_select_sql(cols: &BTreeSet<String>) -> String {
    let opt = |name: &'static str| if cols.contains(name) { name } else { "NULL" };
    format!(
        "SELECT id, title, status, {}, {}, {}, {}, {} FROM tasks ORDER BY {}, id",
        opt("priority"),
        opt("assignee"),
        opt("tenant"),
        opt("blocked_reason"),
        opt("current_run_id"),
        opt("created_at"),
    )
}

fn query_sqlite_dep_counts(conn: &Connection) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    let Ok(mut stmt) = conn.prepare("SELECT child_id, COUNT(*) FROM task_links GROUP BY child_id")
    else {
        return counts;
    };
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .into_iter()
        .flatten();
    for (child, n) in rows.flatten() {
        if let Ok(count) = usize::try_from(n) {
            counts.insert(child, count);
        }
    }
    counts
}
