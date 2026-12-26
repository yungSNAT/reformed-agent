// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Column visibility, card sizing and one-shot text snapshot / board list renderers.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::fmt::Write as _;

use hermes_core::AgentError;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use unicode_width::UnicodeWidthStr;

use super::live::LiveState;
use super::render::{draw_board, format_card_meta, MIN_COLUMN_WIDTH};
use super::{BoardListItem, SourceKind, ViewCard, ViewColumnFilter};

const MAX_SNAPSHOT_HEIGHT: u16 = 200;

const JSON_CORE_COLUMNS: &[&str] = &["triage", "todo", "doing", "blocked", "done"];
const SQLITE_CORE_COLUMNS: &[&str] = &["todo", "ready", "running", "blocked", "done"];
const SQLITE_ALL_COLUMNS: &[&str] = &[
    "triage", "todo", "ready", "running", "review", "blocked", "done", "archived",
];
const ALL_CANONICAL_COLUMNS: &[&str] = &[
    "triage", "todo", "ready", "doing", "running", "review", "blocked", "done", "archived",
];

/// One rendered column with its ordered cards.
#[derive(Debug, Clone)]
pub(crate) struct VisibleColumn {
    pub name: String,
    pub cards: Vec<ViewCard>,
}

/// Resolve the active cards and visible columns for the current viewer state.
pub(crate) fn visible_columns(state: &LiveState) -> Vec<VisibleColumn> {
    let cards = active_cards(state);
    let names = select_column_names(state, &cards);
    names
        .into_iter()
        .map(|name| VisibleColumn {
            cards: cards
                .iter()
                .filter(|card| card.column == name)
                .cloned()
                .collect(),
            name,
        })
        .collect()
}

/// Matching cards in priority order. The 2 sources rank priority in opposite directions, so
/// a merged view lists JSON cards before SQLite ones instead of comparing the numbers.
fn active_cards(state: &LiveState) -> Vec<ViewCard> {
    let loaded = &state.loaded;
    let boards = if loaded.all_boards_mode {
        &loaded.boards[..]
    } else {
        loaded
            .boards
            .get(loaded.current_index..=loaded.current_index)
            .unwrap_or_default()
    };
    let mut cards = Vec::new();
    for kind in [SourceKind::Json, SourceKind::Sqlite] {
        let mut group = Vec::new();
        for board in boards.iter().filter(|board| board.source_kind == kind) {
            for card in &board.cards {
                if card_matches_filters(card, &state.options) {
                    let mut card = card.clone();
                    card.board_label = loaded.all_boards_mode.then(|| board.id.clone());
                    group.push(card);
                }
            }
        }
        group.sort_by(|a, b| compare_cards(kind, a, b));
        cards.extend(group);
    }
    cards
}

/// JSON priority 1 is the most urgent. Upstream SQLite boards are `priority DESC` and default
/// to 0; equal cards keep their load order. Cards without a priority come last in both.
fn compare_cards(kind: SourceKind, a: &ViewCard, b: &ViewCard) -> Ordering {
    match kind {
        SourceKind::Json => a
            .priority
            .unwrap_or(i64::MAX)
            .cmp(&b.priority.unwrap_or(i64::MAX))
            .then_with(|| a.id.cmp(&b.id)),
        SourceKind::Sqlite => b.priority.cmp(&a.priority),
    }
}

fn card_matches_filters(card: &ViewCard, opts: &super::ViewOptions) -> bool {
    let assignee_ok = opts.assignee.as_deref().is_none_or(|want| {
        card.assignee.as_deref().is_some_and(|got| {
            got.trim_start_matches('@')
                .eq_ignore_ascii_case(want.trim_start_matches('@'))
        })
    });
    let tenant_ok = opts.tenant.as_deref().is_none_or(|want| {
        card.tenant
            .as_deref()
            .is_some_and(|got| got.eq_ignore_ascii_case(want))
    });
    assignee_ok && tenant_ok
}

fn select_column_names(state: &LiveState, cards: &[ViewCard]) -> Vec<String> {
    let mut names = match &state.options.filter {
        ViewColumnFilter::Custom(custom) => custom.clone(),
        ViewColumnFilter::NonEmpty => non_empty_columns(cards, state.options.archived),
        ViewColumnFilter::All => all_columns_for_state(state, cards),
        ViewColumnFilter::Core => core_columns_for_state(state, cards),
    };
    if state.options.archived && !names.iter().any(|c| c == "archived") {
        names.push("archived".to_string());
    }
    names
}

fn non_empty_columns(cards: &[ViewCard], include_archived: bool) -> Vec<String> {
    let present: BTreeSet<&str> = cards
        .iter()
        .map(|c| c.column.as_str())
        .filter(|col| include_archived || *col != "archived")
        .collect();
    let mut ordered: Vec<String> = ALL_CANONICAL_COLUMNS
        .iter()
        .copied()
        .filter(|col| present.contains(col))
        .map(ToString::to_string)
        .collect();
    for extra in present {
        if !ordered.iter().any(|c| c == extra) {
            ordered.push(extra.to_string());
        }
    }
    ordered
}

fn all_columns_for_state(state: &LiveState, cards: &[ViewCard]) -> Vec<String> {
    let base = match active_source_kind(state) {
        Some(SourceKind::Json) => &["triage", "todo", "doing", "blocked", "done", "archived"][..],
        Some(SourceKind::Sqlite) => SQLITE_ALL_COLUMNS,
        None => ALL_CANONICAL_COLUMNS,
    };
    append_extra_columns(base, cards, true)
}

fn core_columns_for_state(state: &LiveState, cards: &[ViewCard]) -> Vec<String> {
    let base = match active_source_kind(state) {
        Some(SourceKind::Json) => JSON_CORE_COLUMNS,
        Some(SourceKind::Sqlite) => SQLITE_CORE_COLUMNS,
        None => &[
            "triage", "todo", "ready", "doing", "running", "blocked", "done",
        ][..],
    };
    append_extra_columns(base, cards, false)
}

pub(super) fn append_extra_columns(
    base: &[&str],
    cards: &[ViewCard],
    include_archived: bool,
) -> Vec<String> {
    let mut cols: Vec<String> = base.iter().map(|s| (*s).to_string()).collect();
    let extras: BTreeSet<&str> = cards
        .iter()
        .map(|c| c.column.as_str())
        .filter(|c| include_archived || *c != "archived")
        .filter(|c| !cols.iter().any(|existing| existing == c))
        .collect();
    for extra in extras {
        cols.push(extra.to_string());
    }
    cols
}

fn active_source_kind(state: &LiveState) -> Option<SourceKind> {
    if state.loaded.all_boards_mode {
        let first = state.loaded.boards.first()?.source_kind;
        return state
            .loaded
            .boards
            .iter()
            .all(|b| b.source_kind == first)
            .then_some(first);
    }
    state
        .loaded
        .boards
        .get(state.loaded.current_index)
        .map(|b| b.source_kind)
}

/// Render a one-shot UTF-8 text snapshot using the shared `ratatui` layout.
pub(crate) fn render_snapshot_text(
    state: &mut LiveState,
    width: u16,
) -> Result<String, AgentError> {
    let columns = visible_columns(state);
    let visible_slots = ((width / MIN_COLUMN_WIDTH) as usize).max(1);
    if state.interactive || columns.len() <= visible_slots {
        return render_snapshot_page(state, &columns, width);
    }
    let saved_offset = state.col_offset;
    let mut pages = Vec::new();
    for offset in (0..columns.len()).step_by(visible_slots) {
        state.col_offset = offset;
        let end = (offset + visible_slots).min(columns.len());
        pages.push(render_snapshot_page(state, &columns[offset..end], width)?);
    }
    state.col_offset = saved_offset;
    Ok(pages.join("\n\n"))
}

fn render_snapshot_page(
    state: &mut LiveState,
    page_columns: &[VisibleColumn],
    width: u16,
) -> Result<String, AgentError> {
    let height = estimate_snapshot_height(page_columns, width);
    let mut terminal = Terminal::new(TestBackend::new(width, height))
        .map_err(|err| AgentError::Io(format!("init snapshot buffer failed: {err}")))?;
    terminal
        .draw(|frame| draw_board(frame, state))
        .map_err(|err| AgentError::Io(format!("draw snapshot failed: {err}")))?;
    Ok(buffer_to_text(terminal.backend().buffer()))
}

pub(super) fn estimate_snapshot_height(columns: &[VisibleColumn], width: u16) -> u16 {
    let col_count = columns.len().max(1);
    let visible = ((width / MIN_COLUMN_WIDTH) as usize).max(1).min(col_count);
    let col_inner = (width as usize / visible).saturating_sub(2).max(12);
    let tallest = columns
        .iter()
        .map(|col| {
            col.cards
                .iter()
                .map(|card| estimate_card_rows(card, col_inner))
                .sum::<usize>()
                .max(1)
        })
        .max()
        .unwrap_or(1);
    (tallest + 4).clamp(6, MAX_SNAPSHOT_HEIGHT as usize) as u16
}

pub(super) fn estimate_card_rows(card: &ViewCard, inner_width: usize) -> usize {
    let mut badge = String::new();
    if let Some(board) = &card.board_label {
        let _ = write!(&mut badge, "[{board}] ");
    }
    badge.push_str(&card.id);
    if let Some(p) = card.priority {
        let _ = write!(&mut badge, " P{p}");
    }
    if card.has_active_run {
        badge.push_str(" [RUN]");
    }
    let badge_rows = wrapped_line_count(&badge, inner_width);
    let title_rows = wrapped_line_count(&format!("  {}", card.title), inner_width);
    let meta = format_card_meta(card);
    let meta_rows = if meta.is_empty() {
        0
    } else {
        wrapped_line_count(&format!("  {meta}"), inner_width)
    };
    badge_rows + title_rows + meta_rows
}

pub(super) fn wrapped_line_count(text: &str, max_width: usize) -> usize {
    let width = max_width.max(1);
    let mut rows = 1usize;
    let mut col = 0usize;
    for word in text.split_whitespace() {
        let w = word.width();
        if w == 0 {
            continue;
        }
        if col == 0 {
            rows += w.saturating_sub(1) / width;
            col = ((w - 1) % width) + 1;
        } else if col + 1 + w <= width {
            col += 1 + w;
        } else {
            rows += 1 + w.saturating_sub(1) / width;
            col = ((w - 1) % width) + 1;
        }
    }
    rows
}

fn buffer_to_text(buf: &ratatui::buffer::Buffer) -> String {
    let area = buf.area;
    let mut lines = Vec::with_capacity(area.height as usize);
    for y in area.top()..area.bottom() {
        let mut line = String::with_capacity(area.width as usize);
        let mut x = area.left();
        while x < area.right() {
            let sym = buf[(x, y)].symbol();
            line.push_str(sym);
            let step = sym.width().max(1) as u16;
            x = x.saturating_add(step);
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

/// Render `--list` board summary with per-column status counts.
pub(crate) fn render_board_list(items: &[BoardListItem], warnings: &[String]) -> String {
    if items.is_empty() {
        return "No Kanban boards found.".to_string();
    }
    let mut out = String::from("Kanban boards (read-only):\n");
    for item in items {
        let marker = if item.is_current { '*' } else { ' ' };
        let breakdown = if item.counts.is_empty() {
            "empty".to_string()
        } else {
            item.counts
                .iter()
                .map(|(col, n)| format!("{col}={n}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let _ = writeln!(
            &mut out,
            "{marker} {} ({}) [{}] active={} archived={} ({breakdown})",
            item.name,
            item.id,
            item.source_kind.as_str(),
            item.active_total,
            item.archived_total,
        );
    }
    for warn in warnings {
        let _ = writeln!(&mut out, "Warning: {warn}");
    }
    out.trim_end().to_string()
}
