// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Comprehensive unit tests for Markdown parsing, HTML escaping, and XSS URL blocking.

use super::InlineNode;
use super::MarkdownBlock;
use super::escape_html;
use super::render_markdown;
use super::sanitize_url;

#[test]
fn escapes_all_html_metacharacters() {
    let escaped = escape_html("<script>alert(\"x\" & 'y')</script>");
    assert_eq!(
        escaped,
        "&lt;script&gt;alert(&quot;x&quot; &amp; &#39;y&#39;)&lt;/script&gt;"
    );
}

#[test]
fn blocks_dangerous_url_schemes_and_allows_safe_ones() {
    for safe in [
        "https://github.com/yungSNAT/reformed-agent",
        "http://127.0.0.1:9120/health",
        "mailto:security@example.test",
        "#section-1",
        "/docs/guide",
        "guide/index.html",
    ] {
        assert_eq!(
            sanitize_url(safe).as_deref(),
            Some(safe),
            "safe url should pass: {safe}"
        );
    }

    for unsafe_url in [
        "",
        "   ",
        "javascript:alert(1)",
        "JAVASCRIPT:alert(1)",
        "java\tscript:alert(1)",
        "java\nscript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "//evil.test/payload.js",
        "\\\\evil.test/x",
        "/\\evil.test/x",
        "\nhttps://example.test",
        "https://example.test\t",
        "https://example.test\r",
        "\x0bhttps://example.test",
        "\x0chttps://example.test",
        "https://example.test/\u{0085}",
        "ftp://example.test/file",
    ] {
        assert_eq!(
            sanitize_url(unsafe_url),
            None,
            "unsafe url must be blocked: {unsafe_url}"
        );
    }
}

#[test]
fn renders_headings_paragraphs_quotes_and_thematic_break() {
    let doc = render_markdown(
        "# Title\r\n\r\nHello **bold** and *italic* with `code`.\r\nSecond line.\r\n\r\n> Quote line\r\n> continued\r\n\r\n---",
    );
    assert_eq!(
        doc.html,
        concat!(
            "<h1>Title</h1>\n",
            "<p>Hello <strong>bold</strong> and <em>italic</em> with <code>code</code>. Second line.</p>\n",
            "<blockquote><p>Quote line continued</p></blockquote>\n",
            "<hr />"
        )
    );
    assert_eq!(doc.blocks.len(), 4);
}

#[test]
fn a_command_fenced_on_one_line_stays_in_its_paragraph() {
    let doc = render_markdown(concat!(
        "Install it with:\n",
        "```npm install left-pad```\n",
        "Then open `config.json`.\n\n",
        "```cargo run```\n\n",
        "Done.\n",
    ));
    assert_eq!(
        doc.html,
        concat!(
            "<p>Install it with: <code>npm install left-pad</code> ",
            "Then open <code>config.json</code>.</p>\n",
            "<p><code>cargo run</code></p>\n<p>Done.</p>",
        )
    );
}

#[test]
fn a_fence_closes_only_at_a_bare_fence_as_long_as_its_own() {
    let doc = render_markdown(concat!(
        "Readme:\n",
        "````markdown\n",
        "# Title\n",
        "```bash\n",
        "npm start\n",
        "```\n",
        "````` not the end\n",
        "`````  \n",
        "After.\n",
    ));
    assert_eq!(
        doc.html,
        concat!(
            "<p>Readme:</p>\n<pre><code class=\"language-markdown\">",
            "# Title\n```bash\nnpm start\n```\n````` not the end</code></pre>\n",
            "<p>After.</p>",
        )
    );
}

#[test]
fn a_code_span_closes_at_as_many_backticks_as_opened_it() {
    for (source, html) in [
        ("`a` b", "<p><code>a</code> b</p>"),
        ("``a`b`` c", "<p><code>a`b</code> c</p>"),
        ("x `` `a` `` y", "<p>x <code>`a`</code> y</p>"),
        ("` a` ` `", "<p><code> a</code> <code> </code></p>"),
        ("``a` b", "<p>``a` b</p>"),
        ("`a``` b", "<p>`a``` b</p>"),
        ("``` `a`", "<p>``` <code>a</code></p>"),
    ] {
        // A letter first keeps the line out of the fence parser.
        let doc = render_markdown(&format!("z {source}"));
        assert_eq!(doc.html, html.replacen("<p>", "<p>z ", 1), "{source}");
    }
}

#[test]
fn renders_fenced_code_blocks_lists_and_gfm_tables() {
    let src = concat!(
        "```rust!bad\n",
        "let x = \"<b>\";\n",
        "```\n\n",
        "```\n",
        "unclosed fence\n",
    );
    let code_doc = render_markdown(src);
    assert!(
        code_doc.html.contains(
            "<pre><code class=\"language-rust\">let x = &quot;&lt;b&gt;&quot;;</code></pre>"
        ),
        "language must be sanitised and body escaped: {}",
        code_doc.html
    );
    assert!(
        code_doc
            .html
            .contains("<pre><code>unclosed fence</code></pre>"),
        "unclosed fence should still render cleanly"
    );

    let list_table = concat!(
        "- one\n",
        "* two\n\n",
        "1. first\n",
        "2. second\n\n",
        "| Col A | Col B |\n",
        "| --- | :---: |\n",
        "| **val** | `code` |\n",
    );
    let doc = render_markdown(list_table);
    assert!(doc.html.contains("<ul><li>one</li><li>two</li></ul>"));
    assert!(doc.html.contains("<ol><li>first</li><li>second</li></ol>"));
    assert!(doc.html.contains(
        "<table><thead><tr><th>Col A</th><th>Col B</th></tr></thead><tbody><tr><td><strong>val</strong></td><td><code>code</code></td></tr></tbody></table>"
    ));
}

#[test]
fn an_ordered_list_keeps_its_first_number() {
    let steps = "1. Install\n\n2. Configure\n   - Set the port\n3. Start\n   1. Wait\n   2. Check\n4. Use\n5. Stop";
    let doc = render_markdown(steps);
    assert_eq!(
        doc.html,
        concat!(
            "<ol><li>Install</li></ol>\n",
            "<ol start=\"2\"><li>Configure</li></ol>\n",
            "<ul><li>Set the port</li></ul>\n",
            "<ol start=\"3\"><li>Start</li></ol>\n",
            "<ol><li>Wait</li><li>Check</li></ol>\n",
            "<ol start=\"4\"><li>Use</li><li>Stop</li></ol>"
        )
    );
    assert!(matches!(
        doc.blocks[1],
        MarkdownBlock::List {
            ordered: true,
            start: 2,
            ..
        }
    ));

    for (source, html) in [
        ("0. Zero", "<ol start=\"0\"><li>Zero</li></ol>"),
        (
            "2147483647. Last",
            "<ol start=\"2147483647\"><li>Last</li></ol>",
        ),
        ("2147483648. Too large", "<p>2147483648. Too large</p>"),
        (". No number", "<p>. No number</p>"),
        (
            "9. Nine\n10. Ten",
            "<ol start=\"9\"><li>Nine</li><li>Ten</li></ol>",
        ),
        ("- a\n  - b", "<ul><li>a</li><li>b</li></ul>"),
    ] {
        assert_eq!(render_markdown(source).html, html);
    }
}

#[test]
fn neutralises_xss_raw_html_and_unsafe_markdown_links() {
    let payload = concat!(
        "<script>alert(1)</script> ",
        "[click](javascript:alert(2)) ",
        "[data](data:text/html;base64,PHNjcmlwdD4=) ",
        "[ok](https://example.test/a\"b)"
    );
    let doc = render_markdown(payload);
    assert!(!doc.html.contains("<script>"));
    assert!(!doc.html.contains("javascript:"));
    assert!(!doc.html.contains("data:text/html"));
    assert!(doc.html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(doc.html.contains("click data "));
    assert!(
        doc.html.contains(
            "<a href=\"https://example.test/a&quot;b\" rel=\"noopener noreferrer\">ok</a>"
        )
    );
    assert_eq!(
        render_markdown("[bad](vbscript:msgbox(1))").html,
        "<p>bad</p>"
    );
}

#[test]
fn asterisks_beside_a_space_stay_as_text() {
    for literal in [
        "2 * 3 * 4 = 24",
        "2 * 3* 4",
        "Delete *.log and *.tmp",
        "x ** 2 + y ** 2",
        "call(*args, **kwargs)",
        "call(**first, **second)",
        "a **** b",
    ] {
        assert_eq!(render_markdown(literal).html, format!("<p>{literal}</p>"));
    }
}

#[test]
fn emphasis_ends_at_its_own_marker() {
    for (source, html) in [
        (
            "**bold** and *italic*",
            "<strong>bold</strong> and <em>italic</em>",
        ),
        ("*a **b** c*", "<em>a <strong>b</strong> c</em>"),
        ("*a **b***", "<em>a <strong>b</strong></em>"),
        ("**a *b* c**", "<strong>a <em>b</em> c</strong>"),
        ("*a * b*", "<em>a * b</em>"),
        ("**a ** b**", "<strong>a ** b</strong>"),
        (
            "Keep *.log and *.tmp, but *not* **.bak",
            "Keep *.log and *.tmp, but <em>not</em> **.bak",
        ),
        (
            "Pass **a or **b, **not** both",
            "Pass **a or **b, <strong>not</strong> both",
        ),
    ] {
        assert_eq!(render_markdown(source).html, format!("<p>{html}</p>"));
    }
}

#[test]
fn handles_malformed_inline_delimiters_and_non_table_pipes_safely() {
    let edge = "`` **** empty **unclosed *em [not-a-link] [broken](nope | solo pipe\nnot sep\n#notheading\n--";
    let doc = render_markdown(edge);
    assert_eq!(doc.blocks.len(), 1);
    assert!(matches!(
        &doc.blocks[0],
        MarkdownBlock::Paragraph { children }
            if children.iter().any(|node| matches!(node, InlineNode::Text { .. }))
    ));

    let wiki = render_markdown("[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language))");
    assert!(
        wiki.html
            .contains("href=\"https://en.wikipedia.org/wiki/Rust_(programming_language)\""),
        "balanced parentheses inside safe URLs must be preserved: {}",
        wiki.html
    );

    let bad_table = "| a | b |\n| x | y |\n";
    let bad_table_doc = render_markdown(bad_table);
    assert!(
        matches!(
            bad_table_doc.blocks.first(),
            Some(MarkdownBlock::Paragraph { .. })
        ),
        "pipe rows without valid separator must stay paragraph"
    );

    let short_line = render_markdown("just | one");
    assert!(matches!(
        short_line.blocks.first(),
        Some(MarkdownBlock::Paragraph { .. })
    ));

    let empty_header_table = render_markdown("|||\n|---|\n");
    assert!(matches!(
        empty_header_table.blocks.first(),
        Some(MarkdownBlock::Table { .. })
    ));
}

#[test]
fn unclosed_inline_delimiters_stay_linear_and_parse_blocks_matches_render() {
    let cases = [
        "[".repeat(50_000),
        format!("{}a]x", "[".repeat(25_000)),
        format!("{}a](unclosed", "[".repeat(25_000)),
        "[b](".repeat(25_000),
        format!("{})", "[b](".repeat(25_000)),
        format!("*a {}", "**x ".repeat(10_000)),
        "*".repeat(50_000),
        "**a ".repeat(10_000),
        "`".repeat(50_000),
    ];
    let started = std::time::Instant::now();
    for input in &cases {
        let blocks = super::parse_blocks(input);
        assert_eq!(blocks.len(), 1);
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "inline parser took {:?} on pathological unclosed delimiters",
        started.elapsed()
    );
    let sample = "Hello **bold** and [link](https://example.com)";
    assert_eq!(super::parse_blocks(sample), render_markdown(sample).blocks);
}
