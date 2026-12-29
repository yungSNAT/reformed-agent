// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

use hermes_tools::ansi_strip::{strip_ansi, unfinished_escape_at};

pub(in crate::tui) fn render_assistant_markdown_lines(
    content: &str,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
) -> Vec<Line<'static>> {
    let mut rendered: Vec<Line<'static>> = Vec::new();
    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut hidden_scaffold_lines = 0usize;
    let code_frame_style = Style::default()
        .fg(colors.status_bar_dim)
        .bg(colors.background);
    let heading_style = Style::default()
        .fg(colors.status_bar_strong)
        .bg(colors.background)
        .add_modifier(Modifier::BOLD);
    let bullet_style = Style::default()
        .fg(colors.accent)
        .bg(colors.background)
        .add_modifier(Modifier::BOLD);
    let quote_style = Style::default()
        .fg(colors.status_bar_dim)
        .bg(colors.background)
        .add_modifier(Modifier::ITALIC);
    let inline_code_style = Style::default()
        .fg(colors.accent)
        .bg(colors.background)
        .add_modifier(Modifier::BOLD);

    let inline_line = |prefix: Span<'static>, text: &str, style: Style| {
        let mut spans = vec![prefix];
        push_inline_spans(
            &mut spans,
            inline_markdown_chars(text, style, inline_code_style),
        );
        Line::from(spans)
    };

    let strict_gate = strict_default_language_output_enabled();
    // A running reply can end in the middle of a terminal code.
    let content = strip_ansi(&content[..unfinished_escape_at(content)]);
    for raw in content.lines() {
        let trimmed = raw.trim();
        let bare_fence = (trimmed.starts_with("```") && trimmed.trim_matches('`').is_empty())
            || (trimmed.starts_with("~~~") && trimmed.trim_matches('~').is_empty());
        let normalized = if strict_gate && !bare_fence {
            sanitize_line_to_default_language_ascii(raw, false).unwrap_or_default()
        } else if looks_like_internal_scaffold_line(raw) {
            sanitize_line_to_default_language_ascii(raw, true).unwrap_or_default()
        } else {
            raw.replace(char::is_control, " ")
        };
        if normalized.is_empty() {
            continue;
        }
        let raw = normalized.as_str();
        if looks_like_internal_scaffold_line(raw) {
            hidden_scaffold_lines = hidden_scaffold_lines.saturating_add(1);
            continue;
        }
        let trimmed = raw.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            if in_code_block {
                rendered.push(Line::from(vec![Span::styled(
                    "    └─ end code",
                    code_frame_style,
                )]));
                in_code_block = false;
                code_lang.clear();
            } else {
                in_code_block = true;
                code_lang = trimmed
                    .trim_start_matches('`')
                    .trim_start_matches('~')
                    .trim()
                    .to_string();
                let label = if code_lang.is_empty() {
                    "    ┌─ code".to_string()
                } else {
                    format!("    ┌─ code ({})", code_lang)
                };
                rendered.push(Line::from(vec![Span::styled(label, code_frame_style)]));
            }
            continue;
        }

        if in_code_block {
            rendered.push(render_highlighted_code_line(raw, &code_lang, colors));
            continue;
        }

        if trimmed.is_empty() {
            rendered.push(Line::from(String::new()));
            continue;
        }

        let heading_level = trimmed.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&heading_level) {
            // Avoid byte-index slicing with a char-count offset on multibyte text.
            let rest = trimmed.trim_start_matches('#').trim_start();
            if !rest.is_empty() {
                rendered.push(inline_line(
                    Span::styled(
                        format!("    {} ", "#".repeat(heading_level)),
                        Style::default()
                            .fg(colors.status_bar_dim)
                            .bg(colors.background),
                    ),
                    rest,
                    heading_style,
                ));
                continue;
            }
        }

        if let Some(quote) = trimmed.strip_prefix('>').map(str::trim_start) {
            rendered.push(inline_line(
                Span::styled("    ▎ ", quote_style),
                quote,
                quote_style,
            ));
            continue;
        }

        if let Some(body) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            let (bullet, body) = if let Some(open_task) = body.strip_prefix("[ ] ") {
                ("    ☐ ", open_task)
            } else if let Some(done_task) = body
                .strip_prefix("[x] ")
                .or_else(|| body.strip_prefix("[X] "))
            {
                ("    ☑ ", done_task)
            } else {
                ("    • ", body)
            };
            rendered.push(inline_line(
                Span::styled(bullet, bullet_style),
                body,
                styles.assistant_response,
            ));
            continue;
        }

        if let Some(cells) = parse_table_cells(trimmed) {
            let separator = cells
                .iter()
                .all(|cell| cell.chars().all(|ch| ch == '-' || ch == ':'));
            if separator {
                rendered.push(Line::from(vec![Span::styled(
                    format!(
                        "    ├{}┤",
                        "─".repeat(content_width_for_table_row(cells.len(), 16))
                    ),
                    Style::default()
                        .fg(colors.status_bar_dim)
                        .bg(colors.background),
                )]));
                continue;
            }
            let mut row_spans: Vec<Span<'static>> = vec![Span::styled(
                "    │ ",
                Style::default()
                    .fg(colors.status_bar_dim)
                    .bg(colors.background),
            )];
            for (idx, cell) in cells.iter().enumerate() {
                if idx > 0 {
                    row_spans.push(Span::styled(
                        " │ ",
                        Style::default()
                            .fg(colors.status_bar_dim)
                            .bg(colors.background),
                    ));
                }
                let cell_style = Style::default()
                    .fg(colors.status_bar_text)
                    .bg(colors.background);
                let mut shown = inline_markdown_chars(cell, cell_style, inline_code_style);
                // A shortened link would show a wrong address.
                if shown.len() > 24 && !cell.contains("](") && !names_address(cell) {
                    shown.truncate(23);
                    shown.push(('…', cell_style));
                }
                push_inline_spans(&mut row_spans, shown);
            }
            row_spans.push(Span::styled(
                " │",
                Style::default()
                    .fg(colors.status_bar_dim)
                    .bg(colors.background),
            ));
            rendered.push(Line::from(row_spans));
            continue;
        }

        if let Some((marker, body)) = parse_markdown_numbered_marker(trimmed) {
            rendered.push(inline_line(
                Span::styled(format!("    {marker} "), bullet_style),
                body,
                styles.assistant_response,
            ));
            continue;
        }

        rendered.extend(wrap_inline_markdown(
            Span::styled("    ", styles.assistant_response),
            &inline_markdown_chars(trimmed, styles.assistant_response, inline_code_style),
            TRANSCRIPT_CONTENT_WRAP_COLS,
        ));
    }

    if in_code_block {
        rendered.push(Line::from(vec![Span::styled(
            "    └─ end code",
            code_frame_style,
        )]));
    }
    if hidden_scaffold_lines > 0 {
        rendered.push(Line::from(vec![Span::styled(
            format!(
                "    [internal orchestration scaffold hidden: {} lines]",
                hidden_scaffold_lines
            ),
            Style::default()
                .fg(colors.status_bar_dim)
                .bg(colors.background)
                .add_modifier(Modifier::ITALIC),
        )]));
    }
    rendered
}

pub(in crate::tui) fn collapse_render_lines_with_notice(
    lines: Vec<Line<'static>>,
    max_lines: usize,
    colors: &crate::theme::RatatuiColors,
) -> Vec<Line<'static>> {
    if lines.len() <= max_lines.max(1) {
        return lines;
    }
    let cap = max_lines.max(8);
    let mut out: Vec<Line<'static>> = Vec::with_capacity(cap + 2);
    let head = (cap * 2) / 3;
    let tail = cap.saturating_sub(head).saturating_sub(1);
    let total = lines.len();
    out.extend(lines.iter().take(head).cloned());
    out.push(Line::from(vec![Span::styled(
        format!(
            "    … transcript compressed for readability ({} lines hidden)",
            total.saturating_sub(head + tail)
        ),
        Style::default()
            .fg(colors.status_bar_dim)
            .bg(colors.background)
            .add_modifier(Modifier::ITALIC),
    )]));
    if tail > 0 {
        out.extend(lines.into_iter().skip(total.saturating_sub(tail)));
    }
    out
}

pub(in crate::tui) fn tail_render_lines_with_notice(
    lines: Vec<Line<'static>>,
    max_lines: usize,
    colors: &crate::theme::RatatuiColors,
) -> Vec<Line<'static>> {
    if lines.len() <= max_lines.max(1) {
        return lines;
    }
    let keep = max_lines.max(4);
    let total = lines.len();
    let mut out = Vec::with_capacity(keep + 1);
    out.push(Line::from(vec![Span::styled(
        format!(
            "    … live stream trimmed (showing last {} of {} lines)",
            keep, total
        ),
        Style::default()
            .fg(colors.status_bar_dim)
            .bg(colors.background)
            .add_modifier(Modifier::ITALIC),
    )]));
    out.extend(lines.into_iter().skip(total.saturating_sub(keep)));
    out
}
