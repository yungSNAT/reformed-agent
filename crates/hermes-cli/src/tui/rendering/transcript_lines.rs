// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

use hermes_tools::ansi_strip::{strip_ansi, strip_ansi_in_value, unfinished_escape_at};

// The transcript renderer threads its output buffer, render state and styles
// through each call; bundling them into a struct would be a redesign.
#[allow(clippy::too_many_arguments)]
pub(in crate::tui) fn append_transcript_message_lines(
    lines: &mut Vec<Line<'static>>,
    msg: &hermes_core::Message,
    msg_idx: usize,
    rendered_messages: &mut usize,
    state: &mut TuiState,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    content_width: u16,
) {
    // Hide internal orchestration/system payloads from the chat transcript.
    if matches!(msg.role, hermes_core::MessageRole::System) {
        return;
    }
    if *rendered_messages > 0 && matches!(state.view_density, ViewDensity::Detailed) {
        lines.push(Line::from(String::new()));
    }
    *rendered_messages += 1;
    let first_line = lines.len();
    let (glyph, label, label_style, body_style) = role_visuals(msg.role, styles, colors);
    let stamp = if state.show_timestamps {
        state
            .message_times
            .get(*rendered_messages - 1)
            .and_then(|(_, time)| *time)
            .map(|time| time_label(time, state.labels_day))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let label_text = if stamp.is_empty() {
        label.to_string()
    } else {
        format!("{label}  {stamp}")
    };
    lines.push(Line::from(vec![
        Span::styled(
            format!(" ╭ {} ", glyph),
            label_style.add_modifier(Modifier::BOLD),
        ),
        Span::styled(label_text, label_style.add_modifier(Modifier::BOLD)),
    ]));

    if let Some(content) = msg.content.as_deref() {
        match msg.role {
            hermes_core::MessageRole::Assistant => {
                let assistant_lines = render_assistant_markdown_lines(content, styles, colors);
                lines.extend(collapse_render_lines_with_notice(
                    assistant_lines,
                    max_assistant_render_lines(),
                    colors,
                ));
            }
            hermes_core::MessageRole::Tool => {
                let card_key = format!("tool:{msg_idx}");
                let expanded = state.expanded_tool_cards.contains(&card_key)
                    || state.expanded_tool_cards.contains("__all__");
                let all_lines = format_tool_message_lines(content);
                let shown = if expanded { 20 } else { 4 };
                lines.push(Line::from(vec![Span::styled(
                    format!(
                        "    [tool card: {} | {} lines | Ctrl+E toggles]",
                        if expanded { "expanded" } else { "collapsed" },
                        all_lines.len()
                    ),
                    Style::default()
                        .fg(colors.status_bar_dim)
                        .bg(colors.background),
                )]));
                for line in all_lines.iter().take(shown) {
                    lines.push(render_inline_with_code(
                        "    ",
                        line.trim(),
                        styles.tool_result,
                        Style::default()
                            .fg(colors.accent)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
                if all_lines.len() > shown {
                    lines.push(Line::from(vec![Span::styled(
                        format!("    … {} more lines", all_lines.len() - shown),
                        Style::default()
                            .fg(colors.status_bar_dim)
                            .bg(colors.background),
                    )]));
                }
            }
            _ => {
                for line in strip_ansi(content).lines() {
                    lines.push(render_inline_with_code(
                        "    ",
                        &line.trim().replace(char::is_control, " "),
                        body_style,
                        Style::default()
                            .fg(colors.accent)
                            .add_modifier(Modifier::BOLD),
                    ));
                }
            }
        }
    }

    if msg.role == hermes_core::MessageRole::Assistant {
        if matches!(state.view_density, ViewDensity::Detailed) {
            if let Some(reasoning) = msg
                .reasoning_content
                .as_ref()
                .filter(|s| !s.trim().is_empty())
            {
                lines.push(Line::from(vec![Span::styled(
                    "    🤔 reasoning",
                    Style::default()
                        .fg(colors.status_bar_dim)
                        .bg(colors.background),
                )]));
                for line in strip_ansi(reasoning).lines() {
                    lines.push(Line::from(vec![Span::styled(
                        format!("      {}", mark_hidden(line.trim_end())),
                        Style::default()
                            .fg(colors.status_bar_dim)
                            .bg(colors.background)
                            .add_modifier(Modifier::ITALIC),
                    )]));
                }
            }
        }
        if let Some(tool_calls) = msg.tool_calls.as_ref() {
            for tc in tool_calls {
                let mut args = serde_json::from_str::<serde_json::Value>(&tc.function.arguments)
                    .unwrap_or(serde_json::Value::Null);
                strip_ansi_in_value(&mut args);
                let preview =
                    build_tool_preview_from_value(&tc.function.name, &args, 44).unwrap_or_default();
                let emoji = tool_emoji(&tc.function.name);
                let summary = if preview.is_empty() {
                    format!("{emoji} {}", tc.function.name)
                } else {
                    format!("{emoji} {} {}", tc.function.name, preview)
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        "    ↳ ",
                        Style::default()
                            .fg(colors.status_bar_dim)
                            .bg(colors.background),
                    ),
                    Span::styled(summary, styles.tool_call),
                ]));
            }
        }
    }
    if matches!(state.view_density, ViewDensity::Detailed) {
        lines.push(Line::from(vec![Span::styled(
            transcript_divider(content_width),
            Style::default()
                .fg(colors.status_bar_dim)
                .bg(colors.background),
        )]));
    }
    split_into_rows(lines, first_line, content_width);
}

/// Splits the lines from `first` on, so that each line is 1 row on the screen. This comes after a
/// long reply is cut, so that a narrow window does not cut more of it.
fn split_into_rows(lines: &mut Vec<Line<'static>>, first: usize, width: u16) {
    let whole = lines.split_off(first);
    lines.extend(
        whole
            .into_iter()
            .flat_map(|line| wrap_line(line, usize::from(width))),
    );
}

/// The rendered rows of the committed history messages (excluding the live
/// streaming buffer and empty-conversation placeholder), along with the count
/// of renderable non-system messages.
pub(in crate::tui) fn build_history_lines<'a>(
    messages: impl IntoIterator<Item = &'a hermes_core::Message>,
    state: &mut TuiState,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    content_width: u16,
) -> (Vec<Line<'static>>, usize) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut rendered_messages = 0usize;

    for (msg_idx, msg) in messages.into_iter().enumerate() {
        append_transcript_message_lines(
            &mut lines,
            msg,
            msg_idx,
            &mut rendered_messages,
            state,
            styles,
            colors,
            content_width,
        );
    }

    (lines, rendered_messages)
}

pub(super) struct StreamRenderContext<'a> {
    pub(super) styles: &'a crate::theme::ResolvedStyles,
    pub(super) colors: &'a crate::theme::RatatuiColors,
    pub(super) content_width: u16,
    pub(super) has_history_lines: bool,
    pub(super) strict_gate: bool,
    pub(super) style_fp: u64,
}

fn push_stream_header_lines(
    lines: &mut Vec<Line<'static>>,
    has_history_lines: bool,
    styles: &crate::theme::ResolvedStyles,
) {
    if has_history_lines {
        lines.push(Line::from(String::new()));
    }
    lines.push(Line::from(vec![
        Span::styled(" ╭ ● ", styles.assistant_label.add_modifier(Modifier::BOLD)),
        Span::styled(
            "REFORMED (streaming)",
            styles.assistant_label.add_modifier(Modifier::BOLD),
        ),
    ]));
}

fn push_stream_footer_lines(
    lines: &mut Vec<Line<'static>>,
    colors: &crate::theme::RatatuiColors,
    content_width: u16,
) {
    lines.push(Line::from(vec![Span::styled(
        "    ▌",
        Style::default()
            .fg(colors.accent)
            .bg(colors.background)
            .add_modifier(Modifier::BOLD),
    )]));
    lines.push(Line::from(vec![Span::styled(
        transcript_divider(content_width),
        Style::default()
            .fg(colors.status_bar_dim)
            .bg(colors.background),
    )]));
}

fn has_ansi_escape(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().any(|(idx, &byte)| {
        byte == 0x1b
            || (byte == 0xc2
                && bytes
                    .get(idx + 1)
                    .is_some_and(|&next| (0x80..=0x9f).contains(&next)))
    })
}

fn init_incremental_stream_cache(
    cache: &mut StreamRenderCache,
    stream_lines: &mut Vec<Line<'static>>,
    ctx: &StreamRenderContext<'_>,
) {
    cache.reset();
    cache.mode = StreamCacheMode::Incremental;
    cache.style_fp = ctx.style_fp;

    stream_lines.clear();
    push_stream_header_lines(stream_lines, ctx.has_history_lines, ctx.styles);
    split_into_rows(stream_lines, 0, ctx.content_width);
    cache.header_rows = stream_lines.len();

    let mut footer = Vec::with_capacity(2);
    push_stream_footer_lines(&mut footer, ctx.colors, ctx.content_width);
    split_into_rows(&mut footer, 0, ctx.content_width);
    cache.footer_rows = footer;
}

fn apply_stream_trim_window(
    cache: &mut StreamRenderCache,
    stream_lines: &mut Vec<Line<'static>>,
    total_logical: usize,
    ctx: &StreamRenderContext<'_>,
) -> bool {
    let desired_first = total_logical.saturating_sub(MAX_STREAM_RENDER_LINES);
    if desired_first < cache.first_shown_committed {
        return false;
    }
    if desired_first > cache.first_shown_committed {
        let drop_logical = desired_first - cache.first_shown_committed;
        let drop_rows: usize = cache.shown_committed_row_counts.drain(..drop_logical).sum();
        let committed_start = cache.header_rows + cache.trim_notice_rows;
        stream_lines.drain(committed_start..committed_start + drop_rows);
        cache.committed_visual_rows -= drop_rows;
        cache.first_shown_committed = desired_first;
    }
    if total_logical > MAX_STREAM_RENDER_LINES {
        let notice = wrap_line(
            stream_trim_notice_line(MAX_STREAM_RENDER_LINES, total_logical, ctx.colors),
            usize::from(ctx.content_width),
        );
        if notice.len() == cache.trim_notice_rows {
            for (offset, row) in notice.into_iter().enumerate() {
                stream_lines[cache.header_rows + offset] = row;
            }
        } else {
            let new_rows = notice.len();
            let end = cache.header_rows + cache.trim_notice_rows;
            stream_lines.splice(cache.header_rows..end, notice);
            cache.trim_notice_rows = new_rows;
        }
    }
    true
}

fn fallback_full_stream_render(
    cache: &mut StreamRenderCache,
    stream_lines: &mut Vec<Line<'static>>,
    stream_buffer: &str,
    ctx: &StreamRenderContext<'_>,
) {
    cache.reset();
    cache.mode = StreamCacheMode::FullFallback;
    cache.style_fp = ctx.style_fp;
    cache.last_stream_len = stream_buffer.len();
    *stream_lines = build_stream_or_placeholder_lines(
        stream_buffer,
        ctx.has_history_lines,
        ctx.styles,
        ctx.colors,
        ctx.content_width,
    );
}

fn append_incremental_stream_delta(
    cache: &mut StreamRenderCache,
    stream_lines: &mut Vec<Line<'static>>,
    newly_appended: &str,
    ctx: &StreamRenderContext<'_>,
) -> bool {
    if has_ansi_escape(newly_appended) {
        return false;
    }
    let committed_end = cache.header_rows + cache.trim_notice_rows + cache.committed_visual_rows;
    stream_lines.truncate(committed_end);
    let (completed, tail) = match newly_appended.rfind('\n') {
        Some(last_nl) => (&newly_appended[..=last_nl], &newly_appended[last_nl + 1..]),
        None => ("", newly_appended),
    };
    if !completed.is_empty() && !commit_completed_stream_lines(cache, stream_lines, completed, ctx)
    {
        return false;
    }
    let Some(tail_logical) = render_stream_ephemeral_tail(cache, tail, ctx) else {
        return false;
    };
    let total_logical = cache.total_committed_logical + tail_logical.len();
    if !apply_stream_trim_window(cache, stream_lines, total_logical, ctx) {
        return false;
    }
    let width = usize::from(ctx.content_width);
    for line in tail_logical {
        stream_lines.extend(wrap_line(line, width));
    }
    stream_lines.extend(cache.footer_rows.iter().cloned());
    true
}

/// Incrementally updates `stream_lines` for an active non-empty `stream_buffer`,
/// falling back to a full re-parse whenever prefix diverges, width/theme changes,
/// ANSI escapes appear, or a table/non-monotonic boundary is encountered.
pub(super) fn update_streaming_lines(
    cache: &mut StreamRenderCache,
    stream_lines: &mut Vec<Line<'static>>,
    stream_buffer: &str,
    ctx: &StreamRenderContext<'_>,
) {
    if cache.mode == StreamCacheMode::FullFallback
        && cache.style_fp == ctx.style_fp
        && stream_buffer.len() >= cache.last_stream_len
    {
        fallback_full_stream_render(cache, stream_lines, stream_buffer, ctx);
        return;
    }
    let can_continue = cache.mode == StreamCacheMode::Incremental
        && cache.style_fp == ctx.style_fp
        && stream_buffer
            .as_bytes()
            .starts_with(cache.parsed_prefix.as_bytes());
    if !can_continue {
        init_incremental_stream_cache(cache, stream_lines, ctx);
    }
    let newly_appended = &stream_buffer[cache.parsed_prefix.len()..];
    if !append_incremental_stream_delta(cache, stream_lines, newly_appended, ctx) {
        fallback_full_stream_render(cache, stream_lines, stream_buffer, ctx);
        return;
    }
    cache.last_stream_len = stream_buffer.len();
}

/// The rendered rows of the active streaming response, or the empty-chat
/// placeholder when neither committed history nor a streaming reply is present.
pub(in crate::tui) fn build_stream_or_placeholder_lines(
    stream_buffer: &str,
    has_history_lines: bool,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    content_width: u16,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    if !stream_buffer.is_empty() {
        push_stream_header_lines(&mut lines, has_history_lines, styles);
        // A running reply can end in the middle of a terminal code.
        let arrived = &stream_buffer[..unfinished_escape_at(stream_buffer)];
        let stream_lines = render_assistant_markdown_lines(arrived, styles, colors);
        lines.extend(tail_render_lines_with_notice(
            stream_lines,
            MAX_STREAM_RENDER_LINES,
            colors,
        ));
        push_stream_footer_lines(&mut lines, colors, content_width);
    } else if !has_history_lines {
        let title = Style::default()
            .fg(colors.status_bar_text)
            .bg(colors.background)
            .add_modifier(Modifier::BOLD);
        let mark = Style::default().fg(colors.accent).bg(colors.background);
        lines.push(Line::from(vec![
            Span::styled(" ▤ ", mark),
            Span::styled("Printing press 2.0", title),
        ]));
        lines.push(Line::from(Span::styled(" ──────────────────", mark)));
        lines.push(Line::from(vec![Span::styled(
            " Start chatting.",
            Style::default()
                .fg(colors.foreground)
                .bg(colors.background)
                .add_modifier(Modifier::ITALIC),
        )]));
    } else {
        return lines;
    }
    split_into_rows(&mut lines, 0, content_width);
    lines
}

/// The rows of the conversation in a window with `content_width` columns for them.
#[cfg(test)]
pub(in crate::tui) fn build_transcript_lines(
    messages: &[hermes_core::Message],
    state: &mut TuiState,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    content_width: u16,
) -> Vec<Line<'static>> {
    let (mut lines, _) = build_history_lines(messages, state, styles, colors, content_width);
    let tail = build_stream_or_placeholder_lines(
        &state.stream_buffer,
        !lines.is_empty(),
        styles,
        colors,
        content_width,
    );
    lines.extend(tail);
    lines
}

#[cfg(test)]
#[path = "stream_incremental_tests.rs"]
mod stream_incremental_tests;
