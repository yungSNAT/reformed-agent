// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

pub(in crate::tui) fn render_messages(
    frame: &mut Frame,
    app: &App,
    state: &mut TuiState,
    area: Rect,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
) {
    let base_block = Block::default()
        .borders(Borders::ALL)
        .style(Style::default().bg(colors.background))
        .border_style(Style::default().fg(colors.status_bar_dim))
        .title(state.workspace.border_title(area.width));
    let inner = base_block.inner(area);
    if inner.width == 0 || inner.height == 0 {
        frame.render_widget(Clear, area);
        frame.render_widget(base_block.title(" Conversation "), area);
        return;
    }
    let reserved_scrollbar_col = if inner.width > 1 { 1 } else { 0 };
    let transcript_width = inner.width.saturating_sub(reserved_scrollbar_col).max(1);
    let wrap_width = transcript_wrap_width(transcript_width);
    let content_area = Rect {
        x: inner.x,
        y: inner.y,
        width: wrap_width.min(transcript_width),
        height: inner.height,
    };
    let transcript = app.transcript_messages();
    if transcript.is_empty() && !state.processing && state.stream_buffer.is_empty() {
        if let Some((art, cross_width, cross_height)) =
            crate::banner::reformed_cross_for(inner.width, inner.height)
        {
            // The first message after `/undo` or `/clear` may equal one that is gone.
            state.message_times.clear();
            state.transcript_cache = TranscriptCache::default();
            frame.render_widget(base_block.title(" Conversation "), area);
            frame.render_widget(
                Paragraph::new(art).style(Style::default().fg(colors.status_bar_strong)),
                Rect::new(
                    inner.x + (inner.width - cross_width) / 2,
                    inner.y + (inner.height - cross_height) / 2,
                    cross_width,
                    cross_height,
                ),
            );
            return;
        }
    }
    let viewport_rows = usize::from(inner.height.max(1));
    let fingerprint = transcript_fingerprint(&transcript, state, wrap_width);
    let message_fingerprints = transcript_message_fingerprints(&transcript);
    if state.transcript_cache.fingerprint != fingerprint
        || state.transcript_cache.width != wrap_width
    {
        stamp_new_messages(state, &transcript);
        let cache = &state.transcript_cache;
        let can_incremental_append = !cache.had_streaming
            && state.stream_buffer.is_empty()
            && cache.width == wrap_width
            && cache.total_messages > 0
            && transcript.len() > cache.total_messages
            && cache.show_timestamps == state.show_timestamps
            && cache.view_density == state.view_density
            && cache.message_fingerprints.len() == cache.total_messages
            && message_fingerprints.starts_with(&cache.message_fingerprints);

        if can_incremental_append {
            let start_idx = state.transcript_cache.total_messages;
            let mut lines = std::mem::take(&mut state.transcript_cache.lines);
            let mut rendered_messages = state.transcript_cache.rendered_messages;
            for (msg_idx, msg) in transcript.iter().enumerate().skip(start_idx) {
                append_transcript_message_lines(
                    &mut lines,
                    msg,
                    msg_idx,
                    &mut rendered_messages,
                    state,
                    styles,
                    colors,
                    wrap_width,
                );
            }
            state.transcript_cache = TranscriptCache {
                fingerprint,
                width: wrap_width,
                total_messages: transcript.len(),
                rendered_messages,
                message_fingerprints,
                show_timestamps: state.show_timestamps,
                view_density: state.view_density,
                had_streaming: false,
                lines,
            };
        } else {
            let prev_width = state.transcript_cache.width;
            let prev_len = state.transcript_cache.lines.len();
            let prev_text_above = if prev_width != 0
                && prev_width != wrap_width
                && state.scroll_offset > 0
                && prev_len > 0
            {
                let old_view_rows = viewport_rows.min(prev_len.max(1));
                let max_hidden = prev_len.saturating_sub(old_view_rows);
                let hidden = state.scroll_offset.min(max_hidden);
                let old_end = prev_len.saturating_sub(hidden);
                let old_start = old_end.saturating_sub(old_view_rows);
                let above = &state.transcript_cache.lines[..old_start];
                Some(above.iter().map(text_len).sum::<usize>())
            } else {
                None
            };

            let new_lines = build_transcript_lines(&transcript, state, styles, colors, wrap_width);
            if let Some(text_above) = prev_text_above {
                let new_len = new_lines.len();
                // The row with the first letter that was in the window.
                let mut text = 0;
                let new_idx = new_lines
                    .iter()
                    .position(|line| {
                        text += text_len(line);
                        text > text_above
                    })
                    .unwrap_or(new_len);
                let visible = viewport_rows.min(new_len.max(1));
                state.scroll_offset = new_len.saturating_sub((new_idx + visible).min(new_len));
            }
            state.transcript_cache = TranscriptCache {
                fingerprint,
                width: wrap_width,
                total_messages: transcript.len(),
                rendered_messages: count_renderable_messages(&transcript),
                message_fingerprints,
                show_timestamps: state.show_timestamps,
                view_density: state.view_density,
                had_streaming: !state.stream_buffer.is_empty(),
                lines: new_lines,
            };
        }
    }
    let lines = &state.transcript_cache.lines;
    if state.auto_follow_transcript {
        state.scroll_offset = 0;
    }
    let total_visual_rows = lines.len();
    let max_hidden_from_bottom = total_visual_rows.saturating_sub(viewport_rows);
    let hidden_from_bottom = state.scroll_offset.min(max_hidden_from_bottom);
    if state.scroll_offset != hidden_from_bottom {
        state.scroll_offset = hidden_from_bottom;
    }
    let top_visual_row = total_visual_rows.saturating_sub(viewport_rows + hidden_from_bottom);

    let shown = lines.iter().skip(top_visual_row).take(viewport_rows);
    let shown: Vec<Line<'static>> = shown.cloned().collect();

    let title = if hidden_from_bottom > 0 {
        format!(" Conversation (+{}) ", hidden_from_bottom)
    } else {
        " Conversation ".to_string()
    };
    let block = base_block.title(title);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(shown), content_area);

    if total_visual_rows > viewport_rows {
        let scrollbar_area = Rect {
            x: content_area.x + content_area.width,
            y: content_area.y,
            width: 1,
            height: content_area.height,
        };
        let mut scrollbar_state = ScrollbarState::new(total_visual_rows)
            .position(top_visual_row)
            .viewport_content_length(viewport_rows);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .track_symbol(Some("│"))
            .thumb_symbol("█")
            .begin_symbol(None)
            .end_symbol(None)
            .track_style(
                Style::default()
                    .fg(colors.status_bar_dim)
                    .bg(colors.background),
            )
            .thumb_style(
                Style::default()
                    .fg(colors.status_bar_strong)
                    .bg(colors.background),
            );
        frame.render_stateful_widget(scrollbar, scrollbar_area, &mut scrollbar_state);
    }
}

/// The number of letters and digits in `line`. All the rows together have as many at every width.
fn text_len(line: &Line<'_>) -> usize {
    let text = line.spans.iter().flat_map(|span| span.content.chars());
    text.filter(|c| c.is_alphanumeric()).count()
}
