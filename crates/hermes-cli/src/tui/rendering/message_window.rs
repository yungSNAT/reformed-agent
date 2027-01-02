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
    if app.transcript_is_empty() && !state.processing && state.stream_buffer.is_empty() {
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
    let history_style_fp = history_style_fingerprint(state, wrap_width);
    let (history_fp, total_messages) = history_fingerprint_for_app(app, history_style_fp);
    let history_dirty = state.transcript_cache.history_fingerprint != history_fp
        || state.transcript_cache.width != wrap_width
        || state.transcript_cache.total_messages != total_messages;

    let prev_width = state.transcript_cache.width;
    let prev_total = state.transcript_cache.lines.len() + state.transcript_cache.stream_lines.len();
    let prev_text_above =
        if prev_width != 0 && prev_width != wrap_width && state.scroll_offset > 0 && prev_total > 0
        {
            let old_view_rows = viewport_rows.min(prev_total.max(1));
            let max_hidden = prev_total.saturating_sub(old_view_rows);
            let hidden = state.scroll_offset.min(max_hidden);
            let old_end = prev_total.saturating_sub(hidden);
            let old_start = old_end.saturating_sub(old_view_rows);
            let above = state
                .transcript_cache
                .lines
                .iter()
                .chain(state.transcript_cache.stream_lines.iter())
                .take(old_start);
            Some(above.map(text_len).sum::<usize>())
        } else {
            None
        };

    if history_dirty {
        let transcript = app.transcript_message_refs();
        stamp_new_messages_refs(state, &transcript);
        let message_fingerprints: Vec<u64> = transcript
            .iter()
            .map(|msg| message_fingerprint(msg))
            .collect();
        let cache = &state.transcript_cache;
        let can_incremental_append = cache.width == wrap_width
            && cache.history_style_fingerprint == history_style_fp
            && cache.total_messages > 0
            && transcript.len() > cache.total_messages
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
            state.transcript_cache.history_fingerprint = history_fp;
            state.transcript_cache.history_style_fingerprint = history_style_fp;
            state.transcript_cache.width = wrap_width;
            state.transcript_cache.total_messages = transcript.len();
            state.transcript_cache.rendered_messages = rendered_messages;
            state.transcript_cache.message_fingerprints = message_fingerprints;
            state.transcript_cache.lines = lines;
        } else {
            let (new_lines, rendered_messages) = build_history_lines(
                transcript.iter().copied(),
                state,
                styles,
                colors,
                wrap_width,
            );
            state.transcript_cache.history_fingerprint = history_fp;
            state.transcript_cache.history_style_fingerprint = history_style_fp;
            state.transcript_cache.width = wrap_width;
            state.transcript_cache.total_messages = transcript.len();
            state.transcript_cache.rendered_messages = rendered_messages;
            state.transcript_cache.message_fingerprints = message_fingerprints;
            state.transcript_cache.lines = new_lines;
        }
    }

    sync_stream_cache(
        &mut state.transcript_cache,
        &state.stream_buffer,
        styles,
        colors,
        wrap_width,
    );

    let history_len = state.transcript_cache.lines.len();
    let total_visual_rows = history_len + state.transcript_cache.stream_lines.len();

    if let Some(text_above) = prev_text_above {
        // The row with the first letter that was in the window.
        let mut text = 0;
        let new_idx = state
            .transcript_cache
            .lines
            .iter()
            .chain(state.transcript_cache.stream_lines.iter())
            .position(|line| {
                text += text_len(line);
                text > text_above
            })
            .unwrap_or(total_visual_rows);
        let visible = viewport_rows.min(total_visual_rows.max(1));
        state.scroll_offset =
            total_visual_rows.saturating_sub((new_idx + visible).min(total_visual_rows));
    }

    if state.auto_follow_transcript {
        state.scroll_offset = 0;
    }
    let max_hidden_from_bottom = total_visual_rows.saturating_sub(viewport_rows);
    let hidden_from_bottom = state.scroll_offset.min(max_hidden_from_bottom);
    if state.scroll_offset != hidden_from_bottom {
        state.scroll_offset = hidden_from_bottom;
    }
    let top_visual_row = total_visual_rows.saturating_sub(viewport_rows + hidden_from_bottom);
    let end_visual_row = (top_visual_row + viewport_rows).min(total_visual_rows);

    let mut shown = Vec::with_capacity(end_visual_row.saturating_sub(top_visual_row));
    if top_visual_row < history_len {
        let hist_end = end_visual_row.min(history_len);
        shown.extend(
            state.transcript_cache.lines[top_visual_row..hist_end]
                .iter()
                .map(borrow_line),
        );
    }
    if end_visual_row > history_len {
        let stream_start = top_visual_row.saturating_sub(history_len);
        let stream_end = end_visual_row - history_len;
        shown.extend(
            state.transcript_cache.stream_lines[stream_start..stream_end]
                .iter()
                .map(borrow_line),
        );
    }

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

struct StreamCacheKey {
    width: u16,
    active: bool,
    has_history: bool,
    len: usize,
    fingerprint: u64,
    style_fingerprint: u64,
    strict_gate: bool,
}

impl StreamCacheKey {
    fn for_buffer(
        stream_buffer: &str,
        has_history: bool,
        styles: &crate::theme::ResolvedStyles,
        colors: &crate::theme::RatatuiColors,
        width: u16,
    ) -> Self {
        let active = !stream_buffer.is_empty();
        let strict_gate = active && strict_default_language_output_enabled();
        Self {
            width,
            active,
            has_history,
            len: stream_buffer.len(),
            fingerprint: if active {
                stream_buffer_fingerprint(stream_buffer)
            } else {
                0
            },
            style_fingerprint: stream_render_style_fingerprint(
                styles,
                colors,
                width,
                has_history,
                strict_gate,
            ),
            strict_gate,
        }
    }

    fn matches(&self, cache: &TranscriptCache) -> bool {
        cache.stream_width == self.width
            && cache.stream_active == self.active
            && cache.stream_has_history == self.has_history
            && cache.stream_len == self.len
            && cache.stream_fingerprint == self.fingerprint
            && cache.stream_style_fingerprint == self.style_fingerprint
    }

    fn store(&self, cache: &mut TranscriptCache) {
        cache.stream_width = self.width;
        cache.stream_active = self.active;
        cache.stream_has_history = self.has_history;
        cache.stream_len = self.len;
        cache.stream_fingerprint = self.fingerprint;
        cache.stream_style_fingerprint = self.style_fingerprint;
    }
}

fn sync_stream_cache(
    cache: &mut TranscriptCache,
    stream_buffer: &str,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    wrap_width: u16,
) {
    let key = StreamCacheKey::for_buffer(
        stream_buffer,
        !cache.lines.is_empty(),
        styles,
        colors,
        wrap_width,
    );
    if key.matches(cache) {
        return;
    }
    if key.active {
        let ctx = StreamRenderContext {
            styles,
            colors,
            content_width: key.width,
            has_history_lines: key.has_history,
            strict_gate: key.strict_gate,
            style_fp: key.style_fingerprint,
        };
        update_streaming_lines(
            &mut cache.stream_render,
            &mut cache.stream_lines,
            stream_buffer,
            &ctx,
        );
    } else {
        cache.stream_render.reset();
        cache.stream_lines = if key.has_history {
            Vec::new()
        } else {
            build_stream_or_placeholder_lines("", false, styles, colors, key.width)
        };
    }
    key.store(cache);
}

fn borrow_line<'a>(line: &'a Line<'static>) -> Line<'a> {
    let spans: Vec<Span<'a>> = line
        .spans
        .iter()
        .map(|span| Span::styled(span.content.as_ref(), span.style))
        .collect();
    Line {
        style: line.style,
        alignment: line.alignment,
        spans,
    }
}

/// The number of letters and digits in `line`. All the rows together have as many at every width.
fn text_len(line: &Line<'_>) -> usize {
    let text = line.spans.iter().flat_map(|span| span.content.chars());
    text.filter(|c| c.is_alphanumeric()).count()
}

#[cfg(test)]
#[path = "streaming_cache_tests.rs"]
mod streaming_cache_tests;
