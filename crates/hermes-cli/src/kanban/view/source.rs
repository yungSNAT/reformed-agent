// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Strictly read-only loaders for Reformed Agent JSON stores and SQLite Kanban DBs.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use hermes_core::AgentError;

use super::sqlite::{
    board_slug_from_db_path, discover_sqlite_boards, list_sqlite_board_dirs,
    read_sqlite_board_readonly,
};
#[cfg(test)]
pub(crate) use super::sqlite::{sqlite_readonly_uri, sqlite_readonly_uri_from_str};
use super::{BoardSnapshot, LoadedView, SourceKind, ViewCard, ViewOptions};
use crate::kanban::{kanban_store_path_in, KanbanBoard, KanbanLane, KanbanStore, KanbanTask};

pub(super) const MAX_JSON_STORE_BYTES: u64 = 16 * 1024 * 1024;

/// Load all discovered boards strictly read-only without creating files or locks.
pub(crate) fn load_view(home: &Path, opts: &ViewOptions) -> Result<LoadedView, AgentError> {
    if let Some(db_path) = opts.db.as_deref() {
        return load_explicit_source(db_path, opts);
    }

    let mut boards = Vec::new();
    let mut warnings = Vec::new();
    let mut preferred_idx: Option<usize> = None;
    let json_path = kanban_store_path_in(home);
    match read_json_store_readonly(&json_path) {
        Ok(Some(store)) => {
            for board in store.boards {
                let is_current = board.id == store.current_board_id;
                if is_current {
                    preferred_idx = Some(boards.len());
                }
                boards.push(snapshot_from_json_board(board, &json_path, is_current));
            }
        }
        Ok(None) => {}
        Err(err) => warnings.push(sanitize_text(&err.to_string())),
    }

    let (sqlite_boards, sqlite_warnings) = discover_sqlite_boards(home);
    warnings.extend(sqlite_warnings);
    for board in sqlite_boards {
        if preferred_idx.is_none() && board.is_current {
            preferred_idx = Some(boards.len());
        }
        boards.push(board);
    }

    if boards.is_empty() && !warnings.is_empty() {
        return Err(AgentError::Io(warnings.join("; ")));
    }
    finalize_loaded_view(boards, preferred_idx.unwrap_or(0), warnings, opts)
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
        return finalize_loaded_view(boards, preferred_idx, Vec::new(), opts);
    }

    let slug = board_slug_from_db_path(path);
    let board = read_sqlite_board_readonly(path, &slug, true)?;
    finalize_loaded_view(vec![board], 0, Vec::new(), opts)
}

fn finalize_loaded_view(
    boards: Vec<BoardSnapshot>,
    default_idx: usize,
    warnings: Vec<String>,
    opts: &ViewOptions,
) -> Result<LoadedView, AgentError> {
    if boards.is_empty() {
        return Ok(LoadedView {
            boards,
            current_index: 0,
            all_boards_mode: opts.all_boards,
            warnings,
        });
    }
    if let Some(requested) = opts.board.as_deref() {
        let Some(idx) = find_board_index(&boards, requested, opts.board_source) else {
            let names: Vec<&str> = boards.iter().map(|b| b.id.as_str()).collect();
            let note = if warnings.is_empty() {
                String::new()
            } else {
                format!(" (skipped sources: {})", warnings.join("; "))
            };
            return Err(AgentError::Config(format!(
                "Board `{requested}` not found. Available boards: {}{note}",
                names.join(", ")
            )));
        };
        return Ok(LoadedView {
            boards,
            current_index: idx,
            all_boards_mode: false,
            warnings,
        });
    }
    let preferred = opts
        .env_board
        .as_deref()
        .and_then(|wanted| find_board_index(&boards, wanted, None))
        .unwrap_or(default_idx);
    Ok(LoadedView {
        current_index: preferred,
        boards,
        all_boards_mode: opts.all_boards,
        warnings,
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
        immutable_fallback: false,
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
        priority: Some(i64::from(task.priority)),
        assignee: clean_opt(task.assignee.as_deref()),
        tenant: clean_opt(task.tenant.as_deref()),
        blocked_reason: clean_opt(task.blocked_reason.as_deref()),
        depends_count: task.depends_on.len(),
        has_active_run: !archived
            && task.lane == KanbanLane::Doing
            && task.background_job_id.is_some(),
        board_label: None,
    }
}

pub(super) fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(sanitize_text).filter(|s| !s.is_empty())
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
