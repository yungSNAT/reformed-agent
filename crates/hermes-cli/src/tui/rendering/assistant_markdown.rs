// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::reply_table::{is_header_rule, table_lines, take_table};
use super::*;

use hermes_tools::ansi_strip::strip_ansi;

pub(in crate::tui) fn render_assistant_markdown_lines(
    content: &str,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
    content_width: u16,
) -> Vec<Line<'static>> {
    let content_width = usize::from(content_width);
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

    let inline_lines = |prefix: Span<'static>, text: &str, style: Style| {
        let chars = inline_markdown_chars(text, style, inline_code_style);
        let mut spans = vec![prefix.clone()];
        push_inline_spans(&mut spans, chars.iter().copied());
        let line = Line::from(spans);
        if line.width() <= content_width {
            return vec![line];
        }
        wrap_inline_markdown(prefix, &chars, content_width)
    };

    let strict_gate = strict_default_language_output_enabled();
    let content = strip_ansi(content);
    let shown_lines = content.lines().filter_map(|raw| {
        let trimmed = raw.trim();
        let bare_fence = (trimmed.starts_with("```") && trimmed.trim_matches('`').is_empty())
            || (trimmed.starts_with("~~~") && trimmed.trim_matches('~').is_empty());
        let normalized = if strict_gate && !bare_fence {
            sanitize_line_to_default_language_ascii(raw, false).unwrap_or_default()
        } else if looks_like_internal_scaffold_line(raw) {
            sanitize_line_to_default_language_ascii(raw, true)?
        } else {
            raw.replace(char::is_control, " ")
        };
        let hidden = looks_like_internal_scaffold_line(&normalized);
        hidden_scaffold_lines += usize::from(hidden);
        (!hidden).then_some(normalized)
    });
    let mut lines = shown_lines.peekable();
    while let Some(raw) = lines.next() {
        if raw.is_empty() {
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
            rendered.push(render_highlighted_code_line(
                &mark_hidden(&raw),
                &code_lang,
                colors,
            ));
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
                rendered.extend(inline_lines(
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
            rendered.extend(inline_lines(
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
            rendered.extend(inline_lines(
                Span::styled(bullet, bullet_style),
                body,
                styles.assistant_response,
            ));
            continue;
        }

        // The marker of a list item that starts with a table is not a cell of its header.
        let item = parse_markdown_numbered_marker(trimmed).filter(|(_, body)| {
            body.starts_with('|') && lines.peek().is_some_and(|line| is_header_rule(line))
        });
        if let Some((marker, _)) = item {
            let marker = Span::styled(format!("    {marker}"), bullet_style);
            rendered.push(Line::from(marker));
        }
        let first = item.map_or(trimmed, |(_, body)| body);
        if let Some(rows) = take_table(first, &mut lines) {
            let cell_style = Style::default()
                .fg(colors.status_bar_text)
                .bg(colors.background);
            rendered.extend(table_lines(
                &rows,
                cell_style,
                inline_code_style,
                code_frame_style,
            ));
            continue;
        }

        if let Some((marker, body)) = parse_markdown_numbered_marker(trimmed) {
            rendered.extend(inline_lines(
                Span::styled(format!("    {marker} "), bullet_style),
                body,
                styles.assistant_response,
            ));
            continue;
        }

        rendered.extend(wrap_inline_markdown(
            Span::styled("    ", styles.assistant_response),
            &inline_markdown_chars(trimmed, styles.assistant_response, inline_code_style),
            content_width,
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
