// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::borrow::Cow;

use super::reply_table::{is_header_rule, table_lines, take_table};
use super::*;

use hermes_tools::ansi_strip::strip_ansi;

struct MarkdownLineStyles {
    code_frame: Style,
    heading: Style,
    bullet: Style,
    quote: Style,
    inline_code: Style,
    body: Style,
}

impl MarkdownLineStyles {
    fn new(styles: &crate::theme::ResolvedStyles, colors: &crate::theme::RatatuiColors) -> Self {
        Self {
            code_frame: Style::default()
                .fg(colors.status_bar_dim)
                .bg(colors.background),
            heading: Style::default()
                .fg(colors.status_bar_strong)
                .bg(colors.background)
                .add_modifier(Modifier::BOLD),
            bullet: Style::default()
                .fg(colors.accent)
                .bg(colors.background)
                .add_modifier(Modifier::BOLD),
            quote: Style::default()
                .fg(colors.status_bar_dim)
                .bg(colors.background)
                .add_modifier(Modifier::ITALIC),
            inline_code: Style::default()
                .fg(colors.accent)
                .bg(colors.background)
                .add_modifier(Modifier::BOLD),
            body: styles.assistant_response,
        }
    }
}

enum SingleMarkdownLine {
    Skip,
    Rendered(Line<'static>),
    TableCandidate,
}

fn contains_control_char(text: &str) -> bool {
    if text.is_ascii() {
        text.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    } else {
        text.chars().any(char::is_control)
    }
}

fn normalize_markdown_line<'a>(
    raw: &'a str,
    strict_gate: bool,
    hidden_scaffold_lines: &mut usize,
) -> Option<Cow<'a, str>> {
    let trimmed = raw.trim();
    let bare_fence = (trimmed.starts_with("```") && trimmed.trim_matches('`').is_empty())
        || (trimmed.starts_with("~~~") && trimmed.trim_matches('~').is_empty());
    let normalized = if strict_gate && !bare_fence {
        sanitize_line_to_default_language_ascii(raw, false).unwrap_or_default()
    } else if looks_like_internal_scaffold_line(raw) {
        sanitize_line_to_default_language_ascii(raw, true)?
    } else if !contains_control_char(raw) {
        return Some(Cow::Borrowed(raw));
    } else {
        raw.replace(char::is_control, " ")
    };
    let hidden = looks_like_internal_scaffold_line(&normalized);
    *hidden_scaffold_lines += usize::from(hidden);
    (!hidden).then_some(Cow::Owned(normalized))
}

fn inline_markdown_line(
    prefix: Span<'static>,
    text: &str,
    style: Style,
    inline_code_style: Style,
) -> Line<'static> {
    let mut spans = vec![prefix];
    if !has_inline_markdown_trigger(text) {
        if !text.is_empty() {
            spans.push(Span::styled(text.to_string(), style));
        }
    } else {
        push_inline_spans(
            &mut spans,
            inline_markdown_chars(text, style, inline_code_style),
        );
    }
    Line::from(spans)
}

fn render_code_fence_line(
    trimmed: &str,
    in_code_block: &mut bool,
    code_lang: &mut String,
    code_frame: Style,
) -> Line<'static> {
    if *in_code_block {
        *in_code_block = false;
        code_lang.clear();
        return code_block_end_line(code_frame);
    }
    *in_code_block = true;
    *code_lang = trimmed
        .trim_start_matches('`')
        .trim_start_matches('~')
        .trim()
        .to_string();
    let label = if code_lang.is_empty() {
        "    ┌─ code".to_string()
    } else {
        format!("    ┌─ code ({})", code_lang)
    };
    Line::from(vec![Span::styled(label, code_frame)])
}

fn render_bullet_line(trimmed: &str, line_styles: &MarkdownLineStyles) -> Option<Line<'static>> {
    let body = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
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
    Some(inline_markdown_line(
        Span::styled(bullet, line_styles.bullet),
        body,
        line_styles.body,
        line_styles.inline_code,
    ))
}

fn render_heading_quote_or_bullet(
    trimmed: &str,
    line_styles: &MarkdownLineStyles,
) -> Option<Line<'static>> {
    let heading_level = trimmed.chars().take_while(|ch| *ch == '#').count();
    if (1..=6).contains(&heading_level) {
        // Avoid byte-index slicing with a char-count offset on multibyte text.
        let rest = trimmed.trim_start_matches('#').trim_start();
        if !rest.is_empty() {
            return Some(inline_markdown_line(
                Span::styled(
                    format!("    {} ", "#".repeat(heading_level)),
                    line_styles.code_frame,
                ),
                rest,
                line_styles.heading,
                line_styles.inline_code,
            ));
        }
    }
    if let Some(quote) = trimmed.strip_prefix('>').map(str::trim_start) {
        return Some(inline_markdown_line(
            Span::styled("    ▎ ", line_styles.quote),
            quote,
            line_styles.quote,
            line_styles.inline_code,
        ));
    }
    render_bullet_line(trimmed, line_styles)
}

fn render_numbered_or_plain(trimmed: &str, line_styles: &MarkdownLineStyles) -> Line<'static> {
    if let Some((marker, body)) = parse_markdown_numbered_marker(trimmed) {
        return inline_markdown_line(
            Span::styled(format!("    {marker} "), line_styles.bullet),
            body,
            line_styles.body,
            line_styles.inline_code,
        );
    }
    inline_markdown_line(
        Span::styled("    ", line_styles.body),
        trimmed,
        line_styles.body,
        line_styles.inline_code,
    )
}

fn render_single_markdown_line(
    raw: &str,
    in_code_block: &mut bool,
    code_lang: &mut String,
    line_styles: &MarkdownLineStyles,
    colors: &crate::theme::RatatuiColors,
) -> SingleMarkdownLine {
    if raw.is_empty() {
        return SingleMarkdownLine::Skip;
    }
    let trimmed = raw.trim_start();
    if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
        return SingleMarkdownLine::Rendered(render_code_fence_line(
            trimmed,
            in_code_block,
            code_lang,
            line_styles.code_frame,
        ));
    }
    if *in_code_block {
        return SingleMarkdownLine::Rendered(render_highlighted_code_line(
            &mark_hidden(raw),
            code_lang,
            colors,
        ));
    }
    if trimmed.is_empty() {
        return SingleMarkdownLine::Rendered(Line::from(String::new()));
    }
    if let Some(line) = render_heading_quote_or_bullet(trimmed, line_styles) {
        return SingleMarkdownLine::Rendered(line);
    }
    if trimmed.contains('|') {
        return SingleMarkdownLine::TableCandidate;
    }
    SingleMarkdownLine::Rendered(render_numbered_or_plain(trimmed, line_styles))
}

fn code_block_end_line(code_frame: Style) -> Line<'static> {
    Line::from(vec![Span::styled("    └─ end code", code_frame)])
}

fn hidden_scaffold_notice_line(
    hidden_scaffold_lines: usize,
    colors: &crate::theme::RatatuiColors,
) -> Line<'static> {
    Line::from(vec![Span::styled(
        format!(
            "    [internal orchestration scaffold hidden: {} lines]",
            hidden_scaffold_lines
        ),
        Style::default()
            .fg(colors.status_bar_dim)
            .bg(colors.background)
            .add_modifier(Modifier::ITALIC),
    )])
}

pub(super) fn commit_completed_stream_lines(
    cache: &mut StreamRenderCache,
    stream_lines: &mut Vec<Line<'static>>,
    completed: &str,
    ctx: &StreamRenderContext<'_>,
) -> bool {
    let line_styles = MarkdownLineStyles::new(ctx.styles, ctx.colors);
    let width = usize::from(ctx.content_width);
    for raw in completed.lines() {
        let Some(norm) =
            normalize_markdown_line(raw, ctx.strict_gate, &mut cache.hidden_scaffold_lines)
        else {
            continue;
        };
        match render_single_markdown_line(
            &norm,
            &mut cache.in_code_block,
            &mut cache.code_lang,
            &line_styles,
            ctx.colors,
        ) {
            SingleMarkdownLine::Skip => {}
            SingleMarkdownLine::TableCandidate => return false,
            SingleMarkdownLine::Rendered(line) => {
                let wrapped = wrap_line(line, width);
                let count = wrapped.len();
                stream_lines.extend(wrapped);
                cache.shown_committed_row_counts.push_back(count);
                cache.committed_visual_rows += count;
                cache.total_committed_logical += 1;
            }
        }
    }
    cache.parsed_prefix.push_str(completed);
    true
}

pub(super) fn render_stream_ephemeral_tail(
    cache: &StreamRenderCache,
    tail: &str,
    ctx: &StreamRenderContext<'_>,
) -> Option<Vec<Line<'static>>> {
    let line_styles = MarkdownLineStyles::new(ctx.styles, ctx.colors);
    let mut tail_in_code = cache.in_code_block;
    let mut tail_hidden = cache.hidden_scaffold_lines;
    let mut tail_logical = Vec::new();
    if !tail.is_empty() {
        let mut tail_lang = cache.code_lang.clone();
        for raw in tail.lines() {
            let Some(norm) = normalize_markdown_line(raw, ctx.strict_gate, &mut tail_hidden) else {
                continue;
            };
            match render_single_markdown_line(
                &norm,
                &mut tail_in_code,
                &mut tail_lang,
                &line_styles,
                ctx.colors,
            ) {
                SingleMarkdownLine::Skip => {}
                SingleMarkdownLine::TableCandidate => return None,
                SingleMarkdownLine::Rendered(line) => tail_logical.push(line),
            }
        }
    }
    if tail_in_code {
        tail_logical.push(code_block_end_line(line_styles.code_frame));
    }
    if tail_hidden > 0 {
        tail_logical.push(hidden_scaffold_notice_line(tail_hidden, ctx.colors));
    }
    Some(tail_logical)
}

pub(super) fn stream_trim_notice_line(
    keep: usize,
    total: usize,
    colors: &crate::theme::RatatuiColors,
) -> Line<'static> {
    Line::from(vec![Span::styled(
        format!(
            "    … live stream trimmed (showing last {} of {} lines)",
            keep, total
        ),
        Style::default()
            .fg(colors.status_bar_dim)
            .bg(colors.background)
            .add_modifier(Modifier::ITALIC),
    )])
}

fn push_table_or_fallback(
    trimmed: &str,
    lines: &mut std::iter::Peekable<impl Iterator<Item = String>>,
    rendered: &mut Vec<Line<'static>>,
    line_styles: &MarkdownLineStyles,
    colors: &crate::theme::RatatuiColors,
) {
    // The marker of a list item that starts with a table is not a cell of its header.
    let item = parse_markdown_numbered_marker(trimmed).filter(|(_, body)| {
        body.starts_with('|') && lines.peek().is_some_and(|line| is_header_rule(line))
    });
    if let Some((marker, _)) = item {
        let marker = Span::styled(format!("    {marker}"), line_styles.bullet);
        rendered.push(Line::from(marker));
    }
    let first = item.map_or(trimmed, |(_, body)| body);
    if let Some(rows) = take_table(first, lines) {
        let cell_style = Style::default()
            .fg(colors.status_bar_text)
            .bg(colors.background);
        rendered.extend(table_lines(
            &rows,
            cell_style,
            line_styles.inline_code,
            line_styles.code_frame,
        ));
    } else {
        rendered.push(render_numbered_or_plain(trimmed, line_styles));
    }
}

/// The lines of a reply, which are not yet split into rows.
pub(in crate::tui) fn render_assistant_markdown_lines(
    content: &str,
    styles: &crate::theme::ResolvedStyles,
    colors: &crate::theme::RatatuiColors,
) -> Vec<Line<'static>> {
    let mut rendered: Vec<Line<'static>> = Vec::new();
    let mut in_code_block = false;
    let mut code_lang = String::new();
    let mut hidden_scaffold_lines = 0usize;
    let line_styles = MarkdownLineStyles::new(styles, colors);

    let strict_gate = strict_default_language_output_enabled();
    let content = strip_ansi(content);
    let shown_lines = content.lines().filter_map(|raw| {
        normalize_markdown_line(raw, strict_gate, &mut hidden_scaffold_lines).map(Cow::into_owned)
    });
    let mut lines = shown_lines.peekable();
    while let Some(raw) = lines.next() {
        match render_single_markdown_line(
            &raw,
            &mut in_code_block,
            &mut code_lang,
            &line_styles,
            colors,
        ) {
            SingleMarkdownLine::Skip => {}
            SingleMarkdownLine::Rendered(line) => rendered.push(line),
            SingleMarkdownLine::TableCandidate => push_table_or_fallback(
                raw.trim_start(),
                &mut lines,
                &mut rendered,
                &line_styles,
                colors,
            ),
        }
    }

    if in_code_block {
        rendered.push(code_block_end_line(line_styles.code_frame));
    }
    if hidden_scaffold_lines > 0 {
        rendered.push(hidden_scaffold_notice_line(hidden_scaffold_lines, colors));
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
    out.push(stream_trim_notice_line(keep, total, colors));
    out.extend(lines.into_iter().skip(total.saturating_sub(keep)));
    out
}
