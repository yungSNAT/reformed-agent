// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Deterministic `ratatui` board renderer shared by live TUI and `--once` snapshots.

use std::fmt::Write as _;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use super::live::LiveState;
use super::snapshot::{estimate_card_rows, VisibleColumn};
pub(crate) use super::snapshot::{render_board_list, render_snapshot_text, visible_columns};
use super::ViewCard;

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

pub(super) const MIN_COLUMN_WIDTH: u16 = 20;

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
    let text = format_header_text(area.width as usize, state, columns, col_start, col_end);
    let bg = if state.last_error.is_some() || !state.loaded.warnings.is_empty() {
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

pub(super) fn format_header_text(
    width: usize,
    state: &LiveState,
    columns: &[VisibleColumn],
    col_start: usize,
    col_end: usize,
) -> String {
    let board_title = current_board_heading(state);
    if let Some(err) = state.last_error.as_deref() {
        return format!(" Reformed Kanban | {board_title} | refresh error: {err}");
    }
    let card_total: usize = columns.iter().map(|c| c.cards.len()).sum();
    let pan_note = if columns.len() > col_end.saturating_sub(col_start) {
        format!(" | cols {}-{}/{}", col_start + 1, col_end, columns.len())
    } else {
        String::new()
    };
    let scope_note = format_scope_filters(&state.options);
    let warn_note = state
        .loaded
        .warnings
        .first()
        .map(|w| format!(" | warn: {w}"))
        .unwrap_or_default();
    let full = format!(
        " Reformed Kanban | {board_title} ({card_total} cards) | filter: {}{scope_note}{pan_note}{warn_note} | read-only",
        state.options.filter.label()
    );
    if full.width() <= width {
        full
    } else {
        format!(" {board_title}{scope_note}{pan_note}{warn_note} ({card_total})")
    }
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
        let imm = if state.loaded.boards.iter().any(|b| b.immutable_fallback) {
            " [immutable]"
        } else {
            ""
        };
        return format!("All boards ({}){imm}", state.loaded.boards.len());
    }
    let board = &state.loaded.boards[state.loaded.current_index];
    let imm = if board.immutable_fallback {
        " [immutable]"
    } else {
        ""
    };
    format!("{} ({}){imm}", board.name, board.id)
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

pub(super) fn build_column_lines(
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

pub(super) fn format_card_meta(card: &ViewCard) -> String {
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

pub(super) fn column_palette(name: &str) -> (Color, Style) {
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
