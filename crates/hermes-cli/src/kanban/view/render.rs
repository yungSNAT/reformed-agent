//! Deterministic `ratatui` board renderer shared by live TUI and `--once` snapshots.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use hermes_core::AgentError;
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use unicode_width::UnicodeWidthStr;

use super::live::LiveState;
use super::{BoardListItem, SourceKind, ViewCard, ViewColumnFilter};

const BLACK: Color = Color::Rgb(0x00, 0x00, 0x00);
const PLATINUM: Color = Color::Rgb(0xe5, 0xe4, 0xe2);
const BRIGHT_GOLD: Color = Color::Rgb(0xff, 0xd3, 0x2a);
const DARK_GOLD: Color = Color::Rgb(0x9b, 0x77, 0x35);
const NHS_BLUE: Color = Color::Rgb(0x00, 0x5e, 0xb8);
const RED: Color = Color::Rgb(0xe7, 0x16, 0x2f);
const TYRIAN: Color = Color::Rgb(0x66, 0x02, 0x3c);
const CRIMSON: Color = Color::Rgb(0x99, 0x00, 0x24);
const GREEN: Color = Color::Rgb(0x0f, 0x4b, 0x32);
const ONYX_BORDER: Color = Color::Rgb(0x5b, 0x5b, 0x63);
const ONYX_TEXT: Color = Color::Rgb(0xa8, 0xa8, 0xb4);

const MIN_COLUMN_WIDTH: u16 = 20;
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
        .map(|name| {
            let mut col_cards: Vec<ViewCard> = cards
                .iter()
                .filter(|card| card.column == name)
                .cloned()
                .collect();
            col_cards.sort_by(|a, b| {
                a.priority
                    .unwrap_or(u8::MAX)
                    .cmp(&b.priority.unwrap_or(u8::MAX))
                    .then_with(|| a.id.cmp(&b.id))
            });
            VisibleColumn {
                name,
                cards: col_cards,
            }
        })
        .collect()
}

fn active_cards(state: &LiveState) -> Vec<ViewCard> {
    if state.loaded.boards.is_empty() {
        return Vec::new();
    }
    let mut cards = if state.loaded.all_boards_mode {
        let mut merged = Vec::new();
        for board in &state.loaded.boards {
            for card in &board.cards {
                let mut tagged = card.clone();
                tagged.board_label = Some(board.id.clone());
                merged.push(tagged);
            }
        }
        merged
    } else {
        state.loaded.boards[state.loaded.current_index]
            .cards
            .clone()
    };
    cards.retain(|card| card_matches_filters(card, &state.options));
    cards
}

fn card_matches_filters(card: &ViewCard, opts: &super::ViewOptions) -> bool {
    let assignee_ok = opts.assignee.as_deref().is_none_or(|want| {
        card.assignee
            .as_deref()
            .is_some_and(|got| got.eq_ignore_ascii_case(want))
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

fn append_extra_columns(base: &[&str], cards: &[ViewCard], include_archived: bool) -> Vec<String> {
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

/// Draw the full Kanban viewer frame (clamping pan/scroll bounds to the live viewport).
pub(crate) fn draw_board(frame: &mut Frame<'_>, state: &mut LiveState) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    let columns = visible_columns(state);
    let visible_slots = ((chunks[1].width / MIN_COLUMN_WIDTH) as usize).max(1);
    state.max_col_offset = columns.len().saturating_sub(visible_slots);
    let max_offset = if state.interactive {
        state.max_col_offset
    } else {
        columns.len().saturating_sub(1)
    };
    state.col_offset = state.col_offset.min(max_offset);
    let slice_end = (state.col_offset + visible_slots).min(columns.len());
    let visible_slice = &columns[state.col_offset..slice_end];
    state.max_row_offset = visible_slice
        .iter()
        .map(|col| col.cards.len().saturating_sub(1))
        .max()
        .unwrap_or(0);
    state.row_offset = state.row_offset.min(state.max_row_offset);

    render_header(
        frame,
        chunks[0],
        state,
        &columns,
        state.col_offset,
        slice_end,
    );
    render_columns(frame, chunks[1], state, visible_slice);
    render_footer(frame, chunks[2], state);
}

fn render_header(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &LiveState,
    columns: &[VisibleColumn],
    col_start: usize,
    col_end: usize,
) {
    let board_title = current_board_heading(state);
    let card_total: usize = columns.iter().map(|c| c.cards.len()).sum();
    let pan_note = if columns.len() > col_end.saturating_sub(col_start) && !columns.is_empty() {
        format!(" | cols {}-{}/{}", col_start + 1, col_end, columns.len())
    } else {
        String::new()
    };
    let scope_note = format_scope_filters(&state.options);
    let text = match state.last_error.as_deref() {
        Some(err) => format!(" Reformed Kanban | {board_title} | refresh error: {err}"),
        None => {
            let full = format!(
                " Reformed Kanban | {board_title} ({card_total} cards) | filter: {}{scope_note}{pan_note} | read-only",
                state.options.filter.label()
            );
            if full.width() <= area.width as usize {
                full
            } else {
                format!(" {board_title}{scope_note}{pan_note} ({card_total})")
            }
        }
    };
    let bg = if state.last_error.is_some() {
        CRIMSON
    } else {
        TYRIAN
    };
    let bar = Paragraph::new(Line::from(Span::styled(
        text,
        Style::default()
            .fg(PLATINUM)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    )));
    frame.render_widget(bar, area);
}

fn format_scope_filters(opts: &super::ViewOptions) -> String {
    let mut out = String::new();
    if let Some(assignee) = opts.assignee.as_deref() {
        let _ = write!(&mut out, " | @{assignee}");
    }
    if let Some(tenant) = opts.tenant.as_deref() {
        let _ = write!(&mut out, " | tenant:{tenant}");
    }
    out
}

fn current_board_heading(state: &LiveState) -> String {
    if state.loaded.boards.is_empty() {
        return "No boards".to_string();
    }
    if state.loaded.all_boards_mode {
        return format!("All boards ({})", state.loaded.boards.len());
    }
    let board = &state.loaded.boards[state.loaded.current_index];
    format!("{} ({})", board.name, board.id)
}

fn render_columns(frame: &mut Frame<'_>, area: Rect, state: &LiveState, columns: &[VisibleColumn]) {
    if state.loaded.boards.is_empty() {
        let msg = Paragraph::new(
            "No Kanban boards found. Use `reformed kanban init <name>` to create one.",
        )
        .style(Style::default().fg(ONYX_TEXT).bg(BLACK))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(DARK_GOLD)),
        );
        frame.render_widget(msg, area);
        return;
    }
    if columns.is_empty() {
        let msg =
            Paragraph::new("No columns match the current filter. Press `e` to cycle filters.")
                .style(Style::default().fg(ONYX_TEXT).bg(BLACK))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::default().fg(DARK_GOLD)),
                );
        frame.render_widget(msg, area);
        return;
    }

    let constraints: Vec<Constraint> = columns
        .iter()
        .map(|_| Constraint::Ratio(1, columns.len() as u32))
        .collect();
    let rects = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(constraints)
        .split(area);

    for (rect, col) in rects.iter().zip(columns.iter()) {
        render_single_column(frame, *rect, state.row_offset, col);
    }
}

fn render_single_column(frame: &mut Frame<'_>, area: Rect, row_offset: usize, col: &VisibleColumn) {
    let (border_fg, header_style) = column_palette(&col.name);
    let title = Line::from(Span::styled(
        format!(" {} ({}) ", col.name.to_uppercase(), col.cards.len()),
        header_style,
    ));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_fg))
        .style(Style::default().bg(BLACK))
        .title(title);
    let inner = block.inner(area);
    let lines = build_column_lines(
        &col.cards,
        row_offset,
        inner.height as usize,
        inner.width.max(1) as usize,
    );
    let body = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });
    frame.render_widget(body, area);
}

fn build_column_lines(
    cards: &[ViewCard],
    row_offset: usize,
    max_rows: usize,
    inner_width: usize,
) -> Vec<Line<'static>> {
    if cards.is_empty() {
        return vec![Line::from(Span::styled(
            "(empty)",
            Style::default().fg(ONYX_TEXT),
        ))];
    }
    let start = row_offset.min(cards.len() - 1);
    let mut lines = Vec::new();
    let mut used_rows = 0usize;
    if start > 0 && max_rows > 0 {
        lines.push(Line::from(Span::styled(
            format!("^ {start} above"),
            Style::default().fg(BRIGHT_GOLD),
        )));
        used_rows += 1;
    }
    let mut pushed_card = false;
    for (idx, card) in cards.iter().enumerate().skip(start) {
        let card_rows = estimate_card_rows(card, inner_width);
        let has_more_after = idx + 1 < cards.len();
        let reserve = usize::from(has_more_after);
        if pushed_card && max_rows > 0 && used_rows + card_rows + reserve > max_rows {
            let remaining = cards.len() - idx;
            lines.push(Line::from(Span::styled(
                format!("v {remaining} more"),
                Style::default().fg(BRIGHT_GOLD),
            )));
            break;
        }
        push_card_lines(&mut lines, card);
        pushed_card = true;
        used_rows += card_rows;
    }
    lines
}

fn push_card_lines(lines: &mut Vec<Line<'static>>, card: &ViewCard) {
    let mut head = Vec::new();
    if let Some(board) = &card.board_label {
        head.push(Span::styled(
            format!("[{board}] "),
            Style::default().fg(DARK_GOLD),
        ));
    }
    head.push(Span::styled(
        card.id.clone(),
        Style::default()
            .fg(BRIGHT_GOLD)
            .add_modifier(Modifier::BOLD),
    ));
    if let Some(p) = card.priority {
        head.push(Span::styled(
            format!(" P{p}"),
            Style::default().fg(ONYX_TEXT),
        ));
    }
    if card.has_active_run {
        head.push(Span::styled(
            " [RUN]",
            Style::default()
                .fg(PLATINUM)
                .bg(NHS_BLUE)
                .add_modifier(Modifier::BOLD),
        ));
    }
    lines.push(Line::from(head));
    lines.push(Line::from(Span::styled(
        format!("  {}", card.title),
        Style::default().fg(PLATINUM),
    )));

    let meta = format_card_meta(card);
    if !meta.is_empty() {
        let style = if card.blocked_reason.is_some() {
            Style::default().fg(PLATINUM).bg(CRIMSON)
        } else {
            Style::default().fg(ONYX_TEXT)
        };
        lines.push(Line::from(Span::styled(format!("  {meta}"), style)));
    }
}

fn format_card_meta(card: &ViewCard) -> String {
    let mut parts = Vec::new();
    if let Some(assignee) = &card.assignee {
        parts.push(format!("@{assignee}"));
    }
    if let Some(tenant) = &card.tenant {
        parts.push(format!("tenant:{tenant}"));
    }
    if card.depends_count > 0 {
        parts.push(format!("deps:{}", card.depends_count));
    }
    if let Some(reason) = &card.blocked_reason {
        parts.push(format!("blocked: {reason}"));
    }
    parts.join(" ")
}

fn column_palette(name: &str) -> (Color, Style) {
    match name {
        "doing" | "running" | "ready" => (
            NHS_BLUE,
            Style::default()
                .fg(PLATINUM)
                .bg(NHS_BLUE)
                .add_modifier(Modifier::BOLD),
        ),
        "blocked" => (
            RED,
            Style::default()
                .fg(PLATINUM)
                .bg(BLACK)
                .add_modifier(Modifier::BOLD),
        ),
        "review" => (
            CRIMSON,
            Style::default()
                .fg(PLATINUM)
                .bg(CRIMSON)
                .add_modifier(Modifier::BOLD),
        ),
        "done" => (
            GREEN,
            Style::default()
                .fg(PLATINUM)
                .bg(GREEN)
                .add_modifier(Modifier::BOLD),
        ),
        "archived" => (ONYX_BORDER, Style::default().fg(ONYX_TEXT)),
        _ => (
            DARK_GOLD,
            Style::default().fg(PLATINUM).add_modifier(Modifier::BOLD),
        ),
    }
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, state: &LiveState) {
    let text = if state.interactive {
        " q quit | r refresh | j/k scroll | g top | h/l pan | Tab/[/] board | a archived | e filter "
    } else {
        " Snapshot (read-only). Run in an interactive terminal without --once for live mode. "
    };
    let footer = Paragraph::new(Line::from(Span::styled(
        text,
        Style::default().fg(ONYX_TEXT).bg(BLACK),
    )));
    frame.render_widget(footer, area);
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

fn estimate_snapshot_height(columns: &[VisibleColumn], width: u16) -> u16 {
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

fn estimate_card_rows(card: &ViewCard, inner_width: usize) -> usize {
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

fn wrapped_line_count(text: &str, max_width: usize) -> usize {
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
        for x in area.left()..area.right() {
            line.push_str(buf[(x, y)].symbol());
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

/// Render `--list` board summary with per-column status counts.
pub(crate) fn render_board_list(items: &[BoardListItem]) -> String {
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
    out.trim_end().to_string()
}
