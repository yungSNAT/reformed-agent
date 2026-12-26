//! Strictly read-only loaders for Reformed Agent JSON stores and SQLite Kanban DBs.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use hermes_core::AgentError;
use rusqlite::{types::Value, Connection, ErrorCode, OpenFlags};

use super::{normalize_column_name, BoardSnapshot, LoadedView, SourceKind, ViewCard, ViewOptions};
use crate::kanban::{kanban_store_path_in, KanbanBoard, KanbanStore, KanbanTask};

const MAX_JSON_STORE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CURRENT_SLUG_BYTES: u64 = 256;
const SQLITE_BUSY_TIMEOUT_MS: u64 = 500;

/// Load all discovered boards strictly read-only without creating files or locks.
pub(crate) fn load_view(home: &Path, opts: &ViewOptions) -> Result<LoadedView, AgentError> {
    if let Some(db_path) = opts.db.as_deref() {
        return load_explicit_source(db_path, opts);
    }

    let mut boards = Vec::new();
    let mut preferred_idx: Option<usize> = None;
    let json_path = kanban_store_path_in(home);
    if let Some(store) = read_json_store_readonly(&json_path)? {
        for board in store.boards {
            let is_current = board.id == store.current_board_id;
            if is_current {
                preferred_idx = Some(boards.len());
            }
            boards.push(snapshot_from_json_board(board, &json_path, is_current));
        }
    }

    for board in discover_sqlite_boards(home)? {
        if preferred_idx.is_none() && board.is_current {
            preferred_idx = Some(boards.len());
        }
        boards.push(board);
    }

    finalize_loaded_view(boards, preferred_idx.unwrap_or(0), opts)
}

fn load_explicit_source(path: &Path, opts: &ViewOptions) -> Result<LoadedView, AgentError> {
    if !path.is_file() {
        return Err(AgentError::Config(format!(
            "Kanban source file does not exist: {}",
            path.display()
        )));
    }
    let is_json = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if is_json {
        let file = File::open(path)
            .map_err(|err| AgentError::Io(format!("read {} failed: {err}", path.display())))?;
        let store = parse_json_file(file, path, MAX_JSON_STORE_BYTES)?;
        let mut preferred_idx = 0usize;
        let boards: Vec<BoardSnapshot> = store
            .boards
            .into_iter()
            .enumerate()
            .map(|(i, board)| {
                let is_current = board.id == store.current_board_id;
                if is_current {
                    preferred_idx = i;
                }
                snapshot_from_json_board(board, path, is_current)
            })
            .collect();
        return finalize_loaded_view(boards, preferred_idx, opts);
    }

    let slug = board_slug_from_db_path(path);
    let board = read_sqlite_board_readonly(path, &slug, true)?;
    finalize_loaded_view(vec![board], 0, opts)
}

fn finalize_loaded_view(
    boards: Vec<BoardSnapshot>,
    default_idx: usize,
    opts: &ViewOptions,
) -> Result<LoadedView, AgentError> {
    if boards.is_empty() {
        return Ok(LoadedView {
            boards,
            current_index: 0,
            all_boards_mode: opts.all_boards,
        });
    }
    if let Some(requested) = opts.board.as_deref() {
        let Some(idx) = find_board_index(&boards, requested, opts.board_source) else {
            let names: Vec<&str> = boards.iter().map(|b| b.id.as_str()).collect();
            return Err(AgentError::Config(format!(
                "Board `{requested}` not found. Available boards: {}",
                names.join(", ")
            )));
        };
        return Ok(LoadedView {
            boards,
            current_index: idx,
            all_boards_mode: false,
        });
    }
    let preferred = opts
        .env_board
        .as_deref()
        .and_then(|wanted| find_board_index(&boards, wanted, None))
        .unwrap_or(default_idx);
    Ok(LoadedView {
        current_index: preferred.min(boards.len() - 1),
        boards,
        all_boards_mode: opts.all_boards,
    })
}

fn find_board_index(
    boards: &[BoardSnapshot],
    wanted: &str,
    preferred_kind: Option<SourceKind>,
) -> Option<usize> {
    let matches_name = |b: &BoardSnapshot| {
        b.id.eq_ignore_ascii_case(wanted) || b.name.eq_ignore_ascii_case(wanted)
    };
    preferred_kind
        .and_then(|kind| {
            boards
                .iter()
                .position(|b| b.source_kind == kind && matches_name(b))
        })
        .or_else(|| boards.iter().position(matches_name))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime_nanos: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PathStamp {
    path: PathBuf,
    stamp: Option<FileStamp>,
}

/// Cheap metadata fingerprint for skipping idle reloads when files did not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceFingerprint(Vec<PathStamp>);

/// Compute a read-only metadata fingerprint across all watched JSON and SQLite paths.
pub(crate) fn compute_source_fingerprint(home: &Path, opts: &ViewOptions) -> SourceFingerprint {
    let mut entries = Vec::new();
    if let Some(db_path) = opts.db.as_deref() {
        push_file_stamp(&mut entries, db_path.to_path_buf());
        push_file_stamp(&mut entries, sqlite_sidecar_path(db_path, "-wal"));
        return SourceFingerprint(entries);
    }
    push_file_stamp(&mut entries, kanban_store_path_in(home));
    let default_db = home.join("kanban.db");
    push_file_stamp(&mut entries, default_db.clone());
    push_file_stamp(&mut entries, sqlite_sidecar_path(&default_db, "-wal"));
    push_file_stamp(&mut entries, home.join("kanban").join("current"));
    let boards_dir = home.join("kanban").join("boards");
    push_file_stamp(&mut entries, boards_dir.clone());
    for (_, child_dir) in list_sqlite_board_dirs(&boards_dir) {
        push_file_stamp(&mut entries, child_dir.clone());
        let db_path = child_dir.join("kanban.db");
        if db_path.is_file() {
            push_file_stamp(&mut entries, db_path.clone());
            push_file_stamp(&mut entries, sqlite_sidecar_path(&db_path, "-wal"));
        }
    }
    SourceFingerprint(entries)
}

fn push_file_stamp(entries: &mut Vec<PathStamp>, path: PathBuf) {
    let stamp = std::fs::metadata(&path).ok().map(|meta| {
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        FileStamp {
            len: meta.len(),
            mtime_nanos,
        }
    });
    entries.push(PathStamp { path, stamp });
}

fn sqlite_sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut raw = db_path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

/// Read `boards.json` strictly read-only without acquiring `boards.lock`,
/// creating missing files or writing `.corrupt.*` backups.
pub(crate) fn read_json_store_readonly(path: &Path) -> Result<Option<KanbanStore>, AgentError> {
    read_json_store_readonly_bounded(path, MAX_JSON_STORE_BYTES)
}

/// Read `boards.json` strictly read-only up to `max_bytes`.
pub(crate) fn read_json_store_readonly_bounded(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<KanbanStore>, AgentError> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AgentError::Io(format!(
                "read {} failed: {err}",
                path.display()
            )));
        }
    };
    parse_json_file(file, path, max_bytes).map(Some)
}

fn parse_json_file(file: File, path: &Path, max_bytes: u64) -> Result<KanbanStore, AgentError> {
    let mut raw = String::new();
    let limit = max_bytes.saturating_add(1);
    file.take(limit)
        .read_to_string(&mut raw)
        .map_err(|err| AgentError::Io(format!("read {} failed: {err}", path.display())))?;
    if raw.len() as u64 > max_bytes {
        return Err(AgentError::Config(format!(
            "Kanban store at {} exceeds {max_bytes}-byte read limit.",
            path.display(),
        )));
    }
    serde_json::from_str::<KanbanStore>(&raw)
        .map_err(|err| AgentError::Config(format!("parse {} failed: {err}", path.display())))
}

fn snapshot_from_json_board(board: KanbanBoard, path: &Path, is_current: bool) -> BoardSnapshot {
    let mut cards: Vec<ViewCard> = board
        .tasks
        .into_iter()
        .map(|task| card_from_json_task(task, false))
        .collect();
    cards.extend(
        board
            .archived
            .into_iter()
            .map(|task| card_from_json_task(task, true)),
    );
    BoardSnapshot {
        id: sanitize_text(&board.id),
        name: sanitize_text(&board.name),
        source_label: sanitize_text(&path.display().to_string()),
        source_kind: SourceKind::Json,
        is_current,
        cards,
    }
}

fn card_from_json_task(task: KanbanTask, archived: bool) -> ViewCard {
    let column = if archived {
        "archived".to_string()
    } else {
        task.lane.as_str().to_string()
    };
    ViewCard {
        id: sanitize_text(&task.id),
        title: sanitize_text(&task.title),
        column,
        priority: Some(task.priority),
        assignee: clean_opt(task.assignee.as_deref()),
        tenant: clean_opt(task.tenant.as_deref()),
        blocked_reason: clean_opt(task.blocked_reason.as_deref()),
        depends_count: task.depends_on.len(),
        has_active_run: task.background_job_id.is_some(),
        board_label: None,
    }
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(sanitize_text).filter(|s| !s.is_empty())
}

/// Discover upstream-layout SQLite boards (`<home>/kanban.db` and
/// `<home>/kanban/boards/*/kanban.db`) without touching lock files.
fn discover_sqlite_boards(home: &Path) -> Result<Vec<BoardSnapshot>, AgentError> {
    let current_slug = read_sqlite_current_slug(home);
    let mut discovered: Vec<(String, PathBuf)> = Vec::new();
    let default_db = home.join("kanban.db");
    if default_db.is_file() {
        discovered.push(("default".to_string(), default_db));
    }
    let boards_dir = home.join("kanban").join("boards");
    discovered.extend(list_sqlite_board_paths(&boards_dir));

    let mut out = Vec::with_capacity(discovered.len());
    for (slug, db_path) in discovered {
        let is_current = current_slug
            .as_deref()
            .map(|c| c.eq_ignore_ascii_case(&slug))
            .unwrap_or_else(|| slug == "default");
        out.push(read_sqlite_board_readonly(&db_path, &slug, is_current)?);
    }
    Ok(out)
}

fn list_sqlite_board_dirs(boards_dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(boards_dir) else {
        return Vec::new();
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

fn list_sqlite_board_paths(boards_dir: &Path) -> Vec<(String, PathBuf)> {
    list_sqlite_board_dirs(boards_dir)
        .into_iter()
        .filter_map(|(name, dir)| {
            let db = dir.join("kanban.db");
            db.is_file().then_some((name, db))
        })
        .collect()
}

fn read_sqlite_current_slug(home: &Path) -> Option<String> {
    let file = File::open(home.join("kanban").join("current")).ok()?;
    let mut raw = String::new();
    file.take(MAX_CURRENT_SLUG_BYTES)
        .read_to_string(&mut raw)
        .ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn board_slug_from_db_path(path: &Path) -> String {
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

fn is_retryable_sqlite_err(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(ffi, _)
            if matches!(
                ffi.code,
                ErrorCode::CannotOpen | ErrorCode::ReadOnly | ErrorCode::SystemIoFailure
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
/// retrying the full snapshot with `?mode=ro&immutable=1` if SQLite cannot open `-shm`
/// on an unwritable WAL directory, and closing the connection immediately afterwards.
pub(crate) fn read_sqlite_board_readonly(
    path: &Path,
    slug: &str,
    is_current: bool,
) -> Result<BoardSnapshot, AgentError> {
    let cards = read_sqlite_snapshot(path, false)
        .or_else(|err| match err {
            SqliteReadErr::RetryImmutable(_) => read_sqlite_snapshot(path, true),
            SqliteReadErr::Fatal(fatal) => Err(SqliteReadErr::Fatal(fatal)),
        })
        .map_err(SqliteReadErr::into_agent_error)?;
    Ok(BoardSnapshot {
        id: sanitize_text(slug),
        name: sanitize_text(slug),
        source_label: sanitize_text(&path.display().to_string()),
        source_kind: SourceKind::Sqlite,
        is_current,
        cards,
    })
}

fn read_sqlite_snapshot(path: &Path, immutable: bool) -> Result<Vec<ViewCard>, SqliteReadErr> {
    let uri = sqlite_readonly_uri(path, immutable).map_err(SqliteReadErr::Fatal)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(&uri, flags)
        .map_err(|err| map_sqlite_err("open", path, err))?;
    conn.execute_batch(&format!(
        "PRAGMA query_only = ON; PRAGMA busy_timeout = {SQLITE_BUSY_TIMEOUT_MS}; BEGIN DEFERRED;"
    ))
    .map_err(|err| map_sqlite_err("begin snapshot on", path, err))?;
    let result = query_sqlite_cards(&conn, path);
    let _ = conn.execute_batch("ROLLBACK;");
    drop(conn);
    result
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
    let id = row.get::<_, Option<String>>(0)?.unwrap_or_default();
    let title = row.get::<_, Option<String>>(1)?.unwrap_or_default();
    let status = row.get::<_, Option<String>>(2)?.unwrap_or_default();
    let priority = match row.get::<_, Value>(3)? {
        Value::Integer(p) => u8::try_from(p).ok(),
        _ => None,
    };
    let assignee: Option<String> = row.get(4)?;
    let tenant: Option<String> = row.get(5)?;
    let blocked: Option<String> = row.get(6)?;
    let run_id: Option<String> = row.get(7)?;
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

fn build_tasks_select_sql(cols: &BTreeSet<String>) -> String {
    let opt = |name: &'static str| if cols.contains(name) { name } else { "NULL" };
    format!(
        "SELECT id, title, status, {}, {}, {}, {}, {} FROM tasks",
        opt("priority"),
        opt("assignee"),
        opt("tenant"),
        opt("blocked_reason"),
        opt("current_run_id"),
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

/// Strip ANSI CSI/OSC escape sequences, C0/C1 controls, invisible formatters and bidi overrides.
pub(crate) fn sanitize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    let mut prev_space = true;
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            skip_escape_sequence(&mut chars);
            continue;
        }
        if is_disallowed_terminal_char(ch) {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn skip_escape_sequence(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.peek().copied() {
        Some('[') => {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        }
        Some(']') => {
            chars.next();
            while let Some(next) = chars.next() {
                if next == '\x07'
                    || next == '\u{009c}'
                    || (next == '\x1b' && chars.next_if_eq(&'\\').is_some())
                {
                    break;
                }
            }
        }
        _ => {}
    }
}

fn is_disallowed_terminal_char(ch: char) -> bool {
    (ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
        || matches!(
            ch,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
                | '\u{e0000}'..='\u{e007f}'
        )
}
