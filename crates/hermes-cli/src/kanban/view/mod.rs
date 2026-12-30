// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Strictly read-only terminal Kanban board viewer (`reformed kanban view`).
//!
//! Reads Reformed Agent's JSON board store (`alpha/kanban/boards.json`) without
//! acquiring `boards.lock`, creating missing files or writing backups, and
//! reads SQLite Kanban databases (`kanban.db`, `kanban/boards/*/kanban.db` or
//! `--db <path>`) via `?mode=ro` + `PRAGMA query_only = ON` inside a short
//! `BEGIN DEFERRED` / `ROLLBACK` snapshot that closes immediately on every
//! refresh. In a writable WAL directory without an existing `-shm` file,
//! SQLite may create a transient `-shm` index; on unwritable directories the
//! viewer retries transparently with `?mode=ro&immutable=1` (which ignores
//! uncheckpointed `-wal` frames). A board whose writer crashed mid-commit is
//! reported as an error, because its rollback journal cannot be applied here.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use hermes_core::AgentError;

mod live;
mod render;
mod snapshot;
mod source;
pub(crate) use source::sanitize_text;
mod sqlite;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_extra;
#[cfg(test)]
mod tests_mutants;
#[cfg(test)]
mod tests_sqlite;
#[cfg(test)]
mod tests_upstream;

const DEFAULT_INTERVAL_MS: u64 = 2_000;
const DEFAULT_SNAPSHOT_WIDTH: u16 = 120;
const MIN_WIDTH: u16 = 24;
const MAX_WIDTH: u16 = 400;

/// Column visibility policy for the board view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ViewColumnFilter {
    Core,
    All,
    NonEmpty,
    Custom(Vec<String>),
}

impl ViewColumnFilter {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::All => "all",
            Self::NonEmpty => "non-empty",
            Self::Custom(_) => "custom",
        }
    }

    pub(crate) fn cycle_next(&self) -> Self {
        match self {
            Self::Core => Self::All,
            Self::All => Self::NonEmpty,
            Self::NonEmpty => Self::Core,
            Self::Custom(_) => Self::All,
        }
    }
}

/// Parsed options for `reformed kanban view`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewOptions {
    pub board: Option<String>,
    pub board_source: Option<SourceKind>,
    pub once: bool,
    pub list: bool,
    pub help: bool,
    pub all_boards: bool,
    pub filter: ViewColumnFilter,
    pub archived: bool,
    pub db: Option<PathBuf>,
    pub interval_ms: u64,
    pub width: Option<u16>,
    pub assignee: Option<String>,
    pub tenant: Option<String>,
    pub env_board: Option<String>,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            board: None,
            board_source: None,
            once: false,
            list: false,
            help: false,
            all_boards: false,
            filter: ViewColumnFilter::Core,
            archived: false,
            db: None,
            interval_ms: DEFAULT_INTERVAL_MS,
            width: None,
            assignee: None,
            tenant: None,
            env_board: None,
        }
    }
}

/// Backing storage kind for a loaded board snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceKind {
    Json,
    Sqlite,
}

impl SourceKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Sqlite => "sqlite",
        }
    }
}

/// One read-only card rendered in a Kanban column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewCard {
    pub id: String,
    pub title: String,
    pub column: String,
    pub priority: Option<i64>,
    pub assignee: Option<String>,
    pub tenant: Option<String>,
    pub blocked_reason: Option<String>,
    pub depends_count: usize,
    pub has_active_run: bool,
    pub board_label: Option<String>,
}

/// Read-only snapshot of a single board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoardSnapshot {
    pub id: String,
    pub name: String,
    pub source_label: String,
    pub source_kind: SourceKind,
    pub is_current: bool,
    pub immutable_fallback: bool,
    pub cards: Vec<ViewCard>,
}

/// Summary row for `--list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoardListItem {
    pub id: String,
    pub name: String,
    pub is_current: bool,
    pub source_kind: SourceKind,
    pub active_total: usize,
    pub archived_total: usize,
    pub counts: Vec<(String, usize)>,
}

/// Full read-only viewer snapshot across discovered boards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedView {
    pub boards: Vec<BoardSnapshot>,
    pub current_index: usize,
    pub all_boards_mode: bool,
    pub warnings: Vec<String>,
}

/// Help text describing `reformed kanban view` flags and live keys.
pub(crate) fn view_help_text() -> &'static str {
    "Usage: reformed kanban view [board] [flags]\n\
     Flags:\n  \
     --once             Render a single snapshot and exit (automatic when piped)\n  \
     --list             List discovered boards with status counts\n  \
     --all-boards       Merge all discovered boards side by side\n  \
     --all-columns      Show all canonical columns including archived\n  \
     --non-empty        Show only columns with at least 1 card\n  \
     --columns <list>   Comma-separated column list\n  \
     --archived         Include the archived column\n  \
     --assignee <name>  Filter cards by assignee (case-insensitive)\n  \
     --tenant <name>    Filter cards by tenant (case-insensitive)\n  \
     --db <path>        Read a specific boards.json or SQLite kanban.db file\n  \
     --interval <secs>  Live refresh interval in seconds (0.5..=60, default 2)\n  \
     --width <cols>     Snapshot width in columns (24..=400, default 120)\n  \
     Env: HERMES_KANBAN_BOARD selects the default board when none is passed\n\
     Live keys: q/Esc/Ctrl-C quit, r refresh, j/k scroll, g top, h/l pan, Tab/[/] board, a archived, e filter"
}

/// Parse flags and optional board selector for `reformed kanban view`.
pub(crate) fn parse_view_options(args: &[&str]) -> Result<ViewOptions, AgentError> {
    let mut opts = ViewOptions::default();
    let mut iter = args.iter().copied();
    while let Some(token) = iter.next() {
        apply_option_token(&mut opts, token, &mut iter)?;
    }
    Ok(opts)
}

fn apply_option_token<'a>(
    opts: &mut ViewOptions,
    token: &'a str,
    iter: &mut impl Iterator<Item = &'a str>,
) -> Result<(), AgentError> {
    let (flag, inline) = match token.split_once('=') {
        Some((f, v)) if f.starts_with("--") => (f, Some(v)),
        _ => (token, None),
    };
    match flag {
        "--help" | "-h" | "--once" | "--list" | "--all-boards" | "--all-columns"
        | "--non-empty" | "--archived" => {
            if inline.is_some() {
                return Err(AgentError::Config(format!(
                    "Flag `{flag}` does not take a value."
                )));
            }
            apply_bool_flag(opts, flag);
        }
        "--columns" | "--db" | "--interval" | "--width" | "--assignee" | "--tenant" => {
            apply_value_flag(opts, flag, require_value(iter, flag, inline)?)?;
        }
        other if other.starts_with('-') => {
            return Err(AgentError::Config(format!(
                "Unknown flag `{other}` for `kanban view`. Use `reformed kanban view --help`."
            )));
        }
        positional if opts.board.is_some() => {
            return Err(AgentError::Config(format!(
                "Unexpected extra board argument `{positional}` for `kanban view`."
            )));
        }
        positional => opts.board = Some(positional.to_string()),
    }
    Ok(())
}

fn apply_bool_flag(opts: &mut ViewOptions, flag: &str) {
    match flag {
        "--help" | "-h" => opts.help = true,
        "--once" => opts.once = true,
        "--list" => opts.list = true,
        "--all-boards" => opts.all_boards = true,
        "--all-columns" => opts.filter = ViewColumnFilter::All,
        "--non-empty" => opts.filter = ViewColumnFilter::NonEmpty,
        _ => opts.archived = true,
    }
}

fn apply_value_flag(opts: &mut ViewOptions, flag: &str, raw: &str) -> Result<(), AgentError> {
    match flag {
        "--columns" => opts.filter = ViewColumnFilter::Custom(parse_columns_list(raw)?),
        "--db" => opts.db = Some(PathBuf::from(raw)),
        "--interval" => opts.interval_ms = parse_interval_ms(raw)?,
        "--assignee" => opts.assignee = Some(parse_assignee_filter(raw)?),
        "--tenant" => opts.tenant = Some(parse_tenant_filter(raw)?),
        _ => opts.width = Some(parse_width(raw)?),
    }
    Ok(())
}

fn parse_assignee_filter(raw: &str) -> Result<String, AgentError> {
    let clean = source::sanitize_text(raw);
    let trimmed = clean.trim_start_matches('@').trim();
    if trimmed.is_empty() {
        return Err(AgentError::Config("Empty value for --assignee".to_string()));
    }
    Ok(trimmed.to_string())
}

fn parse_tenant_filter(raw: &str) -> Result<String, AgentError> {
    let clean = source::sanitize_text(raw);
    if clean.is_empty() {
        return Err(AgentError::Config("Empty value for --tenant".to_string()));
    }
    Ok(clean)
}

/// Apply `HERMES_KANBAN_BOARD` default selector when no explicit board or source was passed.
pub(crate) fn apply_env_board_default(opts: &mut ViewOptions, env_board: Option<&str>) {
    if opts.board.is_none() && !opts.all_boards && opts.db.is_none() {
        opts.env_board = env_board
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
    }
}

fn is_known_flag(token: &str) -> bool {
    let flag = token.split_once('=').map_or(token, |(f, _)| f);
    matches!(
        flag,
        "-h" | "--help"
            | "--once"
            | "--list"
            | "--all-boards"
            | "--all-columns"
            | "--non-empty"
            | "--archived"
            | "--columns"
            | "--db"
            | "--interval"
            | "--width"
            | "--assignee"
            | "--tenant"
    )
}

fn require_value<'a>(
    iter: &mut impl Iterator<Item = &'a str>,
    flag: &str,
    inline: Option<&'a str>,
) -> Result<&'a str, AgentError> {
    let raw = match inline {
        Some(value) => value,
        None => {
            let next = iter
                .next()
                .ok_or_else(|| AgentError::Config(format!("Missing value for {flag}")))?;
            if is_known_flag(next) {
                return Err(AgentError::Config(format!("Missing value for {flag}")));
            }
            next
        }
    };
    if raw.trim().is_empty() {
        return Err(AgentError::Config(format!("Empty value for {flag}")));
    }
    Ok(raw)
}

fn parse_columns_list(raw: &str) -> Result<Vec<String>, AgentError> {
    let mut cols = Vec::new();
    for part in raw.split(',') {
        let norm = normalize_column_name(part);
        if !norm.is_empty() && !cols.contains(&norm) {
            cols.push(norm);
        }
    }
    if cols.is_empty() {
        return Err(AgentError::Config(
            "Invalid `--columns`: provide at least one column name.".to_string(),
        ));
    }
    Ok(cols)
}

fn parse_interval_ms(raw: &str) -> Result<u64, AgentError> {
    let secs = raw.parse::<f64>().map_err(|_| {
        AgentError::Config(format!(
            "Invalid `--interval` `{raw}`. Expected seconds between 0.5 and 60."
        ))
    })?;
    if !(0.5..=60.0).contains(&secs) {
        return Err(AgentError::Config(format!(
            "Invalid `--interval` `{raw}`. Expected seconds between 0.5 and 60."
        )));
    }
    Ok((secs * 1000.0).round() as u64)
}

fn parse_width(raw: &str) -> Result<u16, AgentError> {
    let width = raw.parse::<u16>().map_err(|_| {
        AgentError::Config(format!(
            "Invalid `--width` `{raw}`. Expected integer between {MIN_WIDTH} and {MAX_WIDTH}."
        ))
    })?;
    if !(MIN_WIDTH..=MAX_WIDTH).contains(&width) {
        return Err(AgentError::Config(format!(
            "Invalid `--width` `{width}`. Expected integer between {MIN_WIDTH} and {MAX_WIDTH}."
        )));
    }
    Ok(width)
}

/// Normalise common lane aliases and strip terminal control sequences.
pub(crate) fn normalize_column_name(raw: &str) -> String {
    let clean = source::sanitize_text(raw).to_ascii_lowercase();
    match clean.as_str() {
        "to-do" | "backlog" => "todo".to_string(),
        "in-progress" | "inprogress" => "doing".to_string(),
        "stalled" => "blocked".to_string(),
        "completed" => "done".to_string(),
        _ => clean,
    }
}

/// Render a one-shot text snapshot or board list (used by `/kanban view` and piped CLI).
pub fn render_kanban_view_once(args: &[&str]) -> Result<String, AgentError> {
    let home = hermes_config::hermes_home();
    let mut opts = parse_view_options(args)?;
    let env_board = std::env::var("HERMES_KANBAN_BOARD").ok();
    apply_env_board_default(&mut opts, env_board.as_deref());
    render_view_with_options(&home, opts)
}

/// Hermetic one-shot renderer rooted at `home`.
pub fn render_kanban_view_once_in(home: &Path, args: &[&str]) -> Result<String, AgentError> {
    let opts = parse_view_options(args)?;
    render_view_with_options(home, opts)
}

fn render_view_with_options(home: &Path, opts: ViewOptions) -> Result<String, AgentError> {
    if opts.help {
        return Ok(view_help_text().to_string());
    }
    let loaded = source::load_view(home, &opts)?;
    if opts.list {
        let items = build_board_list(&loaded);
        return Ok(render::render_board_list(&items, &loaded.warnings));
    }
    let width = opts.width.unwrap_or(DEFAULT_SNAPSHOT_WIDTH);
    let mut state = live::LiveState::new(opts, loaded, false);
    render::render_snapshot_text(&mut state, width)
}

/// Run `reformed kanban view` from the CLI: live TUI on a TTY unless `--once`/`--list`/`--help`.
pub fn run_kanban_view_cli(args: &[&str]) -> Result<(), AgentError> {
    let home = hermes_config::hermes_home();
    let mut opts = parse_view_options(args)?;
    let env_board = std::env::var("HERMES_KANBAN_BOARD").ok();
    apply_env_board_default(&mut opts, env_board.as_deref());
    if !opts.help
        && !opts.once
        && !opts.list
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
    {
        return live::run_interactive_tui(&home, opts);
    }
    let output = render_view_with_options(&home, opts)?;
    println!("{output}");
    Ok(())
}

/// Build per-board summary rows with column counts for `--list`.
pub(crate) fn build_board_list(loaded: &LoadedView) -> Vec<BoardListItem> {
    loaded
        .boards
        .iter()
        .map(|board| {
            let mut counts: Vec<(String, usize)> = Vec::new();
            let mut active_total = 0usize;
            let mut archived_total = 0usize;
            for card in &board.cards {
                if card.column == "archived" {
                    archived_total += 1;
                } else {
                    active_total += 1;
                }
                if let Some((_, count)) = counts.iter_mut().find(|(col, _)| col == &card.column) {
                    *count += 1;
                } else {
                    counts.push((card.column.clone(), 1));
                }
            }
            BoardListItem {
                id: board.id.clone(),
                name: board.name.clone(),
                is_current: board.is_current,
                source_kind: board.source_kind,
                active_total,
                archived_total,
                counts,
            }
        })
        .collect()
}
