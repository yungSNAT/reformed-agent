fn assistant_list_body(row: &str) -> &str {
    row.strip_prefix(['-', '*', '+'])
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .or_else(|| {
            parse_markdown_numbered_marker(row)
                .filter(|(marker, _)| marker.len() <= 4)
                .map(|(_, rest)| rest)
        })
        .unwrap_or(row)
        .trim_start()
}

fn assistant_fence_start(body: &str) -> Option<(&str, &str)> {
    let marker = *body.as_bytes().first()?;
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let len = body.bytes().take_while(|&b| b == marker).count();
    (len >= 3).then(|| (&body[..len], body[len..].trim()))
}

fn render_assistant_markdown_lines(
    content: &str,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
) -> Vec<Line<'static>> {
    let mut rendered: Vec<Line<'static>> = Vec::new();
    let mut fence: Option<(&str, usize)> = None;
    let mut list_indent = 0;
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

    let strict_gate = strict_default_language_output_enabled();
    for raw in content.lines() {
        // Classify the source before normalisation can drop a bare fence.
        let mut source = raw;
        let mut depth = 0;
        while depth < fence.map_or(usize::MAX, |(_, depth)| depth) {
            let Some(quoted) = source.trim_start().strip_prefix('>') else {
                break;
            };
            source = quoted.strip_prefix(' ').unwrap_or(quoted);
            depth += 1;
        }
        let trimmed = source.trim_start();
        let body = assistant_list_body(trimmed);
        let indent = source.len() - trimmed.len();
        if let Some((marker, quoted)) = fence {
            if depth == quoted
                && trimmed.starts_with(marker)
                && trimmed
                    .trim_end()
                    .bytes()
                    .all(|b| b == marker.as_bytes()[0])
            {
                rendered.push(Line::from(vec![Span::styled(
                    "    └─ end code",
                    code_frame_style,
                )]));
                fence = None;
                code_lang.clear();
                continue;
            }
        } else if let Some((marker, lang)) = assistant_fence_start(body) {
            fence = Some((marker, depth));
            code_lang = if looks_like_internal_scaffold_line(raw) {
                String::new()
            } else if strict_gate {
                sanitize_line_to_default_language_ascii(lang, false).unwrap_or_default()
            } else {
                lang.to_string()
            };
            let label = if code_lang.is_empty() {
                "    ┌─ code".to_string()
            } else {
                format!("    ┌─ code ({code_lang})")
            };
            rendered.push(Line::from(vec![Span::styled(label, code_frame_style)]));
            continue;
        } else if body.len() != trimmed.len() {
            list_indent = source.len() - body.len();
        } else if !trimmed.is_empty() && indent < list_indent {
            list_indent = 0;
        }

        let raw = if fence.is_some() { source } else { raw };
        let code = fence.is_some() || indent >= list_indent + 4 || raw.starts_with('\t');
        let literal = code
            && raw
                .bytes()
                .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t'));
        let normalized = if strict_gate && !literal {
            sanitize_line_to_default_language_ascii(raw, false).unwrap_or_default()
        } else if looks_like_internal_scaffold_line(raw) {
            sanitize_line_to_default_language_ascii(raw, true).unwrap_or_default()
        } else {
            raw.to_string()
        };
        if normalized.is_empty() && !(code && raw.is_empty()) {
            continue;
        }
        let raw = normalized.as_str();
        if looks_like_internal_scaffold_line(raw) {
            hidden_scaffold_lines = hidden_scaffold_lines.saturating_add(1);
            continue;
        }
        if code {
            rendered.push(render_highlighted_code_line(raw, &code_lang, colors));
            continue;
        }

        let trimmed = raw.trim_start();
        if trimmed.is_empty() {
            rendered.push(Line::from(String::new()));
            continue;
        }

        let heading_level = trimmed.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&heading_level) {
            // Avoid byte-index slicing with a char-count offset on multibyte text.
            let rest = trimmed.trim_start_matches('#').trim_start();
            if !rest.is_empty() {
                rendered.push(Line::from(vec![
                    Span::styled(
                        format!("    {} ", "#".repeat(heading_level)),
                        Style::default()
                            .fg(colors.status_bar_dim)
                            .bg(colors.background),
                    ),
                    Span::styled(rest.to_string(), heading_style),
                ]));
                continue;
            }
        }

        if let Some(quote) = trimmed.strip_prefix('>').map(str::trim_start) {
            rendered.push(render_inline_with_code(
                "    ▎ ",
                quote,
                quote_style,
                inline_code_style,
            ));
            continue;
        }

        if let Some(body) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            rendered.push(Line::from(vec![
                Span::styled("    • ", bullet_style),
                Span::styled(
                    body.to_string(),
                    styles.assistant_response.bg(colors.background),
                ),
            ]));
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
                row_spans.push(Span::styled(
                    truncate_chars(cell, 24),
                    Style::default()
                        .fg(colors.status_bar_text)
                        .bg(colors.background),
                ));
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
            rendered.push(Line::from(vec![
                Span::styled(format!("    {marker} "), bullet_style),
                Span::styled(
                    body.to_string(),
                    styles.assistant_response.bg(colors.background),
                ),
            ]));
            continue;
        }

        // Leave paths and inline commands intact for the viewport's word wrap.
        let segments = if trimmed.contains('`')
            || trimmed
                .split_whitespace()
                .any(|word| word.chars().count() > TRANSCRIPT_CONTENT_WRAP_COLS)
        {
            vec![trimmed.to_string()]
        } else {
            hard_wrap_segments(trimmed, TRANSCRIPT_CONTENT_WRAP_COLS)
        };
        for segment in segments {
            rendered.push(render_inline_with_code(
                "    ",
                &segment,
                styles.assistant_response,
                inline_code_style,
            ));
        }
    }

    if fence.is_some() {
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

#[cfg(test)]
mod assistant_markdown_render_tests {
    use super::*;

    fn transcript(content: &str) -> Vec<String> {
        let theme = Theme::default_theme();
        render_assistant_markdown_lines(
            content,
            &theme.resolved_styles(),
            &theme.colors.to_ratatui_colors(),
        )
        .iter()
        .map(Line::to_string)
        .collect()
    }

    #[test]
    fn list_fences_keep_commands_whole_while_streaming_and_after_settlement() {
        let command = format!("  cargo  test --locked {}", "long-argument ".repeat(9));
        let command = command.trim_end();
        for (opener, closer) in [
            ("- ```sh", "  ```"),
            ("*   ~~~sh", "  ~~~"),
            ("+ ```sh", "````"),
            ("12. ```sh", "    ```"),
            ("3) ~~~sh", "   ~~~~"),
            ("> > 1. ```sh", "> > ```"),
        ] {
            let quote = if opener.starts_with('>') { "> > " } else { "" };
            let partial = format!("{opener}\n{quote}{command}");
            let mut expected = vec![
                "    ┌─ code (sh)".to_string(),
                format!("    │ {command}"),
                "    └─ end code".to_string(),
            ];
            assert_eq!(transcript(&partial), expected, "{opener}");
            expected.push("    Back to prose.".into());
            assert_eq!(
                transcript(&format!("{partial}\n{closer}\nBack to prose.")),
                expected,
                "{opener}"
            );
        }
    }

    #[test]
    fn only_a_matching_bare_fence_can_close_a_command() {
        let content = "````sh\n~~~\n```\n````literal\n> ````\n\n}\n`````\nAfter";
        assert_eq!(
            transcript(content),
            [
                "    ┌─ code (sh)",
                "    │ ~~~",
                "    │ ```",
                "    │ ````literal",
                "    │ > ````",
                "    │ ",
                "    │ }",
                "    └─ end code",
                "    After",
            ]
        );
        let lines = transcript("1. ~~~\n<tool_call>\nokay\n~~~\nDone");
        assert!(lines.iter().all(|line| !line.contains("tool_call")));
        assert!(lines.iter().any(|line| line == "    │ okay"));
    }

    #[test]
    fn a_list_continuation_stays_prose_and_a_quoted_redirect_stays_code() {
        assert_eq!(
            transcript("- item\n    more prose\n> ```sh\n> > output.txt\n> ```\nDone"),
            [
                "    • item",
                "    more prose",
                "    ┌─ code (sh)",
                "    │ > output.txt",
                "    └─ end code",
                "    Done",
            ]
        );
    }

    #[test]
    fn assistant_wrap_keeps_paths_indented_commands_and_inline_code_intact() {
        let path = format!("work/{}/fixture.toml", "project".repeat(14));
        let command = format!("cargo  run --locked -- {path}");
        let lines = transcript(&format!("{path}\n    {command}\nTry `{command}` today."));
        assert_eq!(
            lines,
            [
                format!("    {path}"),
                format!("    │     {command}"),
                format!("    Try {command} today."),
            ]
        );
        let prose = "ordinary answer ".repeat(13);
        let wrapped = transcript(&prose);
        assert!(wrapped.len() > 1);
        assert_eq!(
            wrapped
                .iter()
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join(" "),
            prose.trim()
        );
    }

    #[cfg(unix)]
    #[test]
    fn bare_code_fences_close_before_following_prose() {
        if !crate::isolated_test_profile::enter(
            "tui::assistant_markdown_render_tests::bare_code_fences_close_before_following_prose",
        ) {
            return;
        }

        let theme = Theme::default_theme();
        let styles = theme.resolved_styles();
        let colors = theme.colors.to_ratatui_colors();
        for fence in ["```", "~~~", "````", "~~~~"] {
            let content = format!("{fence}\nLibrary notes\n{fence}\nFollow the result.");
            let lines = render_assistant_markdown_lines(&content, &styles, &colors);
            let text: Vec<_> = lines.iter().map(Line::to_string).collect();
            assert_eq!(
                text,
                [
                    "    ┌─ code",
                    "    │ Library notes",
                    "    └─ end code",
                    "    Follow the result.",
                ]
            );
        }
    }
}

fn collapse_render_lines_with_notice(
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

fn tail_render_lines_with_notice(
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
