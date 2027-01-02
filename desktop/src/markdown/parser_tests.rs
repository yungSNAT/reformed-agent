// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Edge-case, adversarial, Unicode, CRLF, and AST-parity tests for the Markdown parser.

use std::time::Duration;
use std::time::Instant;

use super::InlineNode;
use super::MarkdownBlock;
use super::parse_blocks;
use super::render_markdown;
use super::sanitize_url;

#[test]
fn handles_empty_lf_crlf_bare_cr_and_double_cr_inputs() {
    assert!(parse_blocks("").is_empty());
    assert!(parse_blocks("   \n\t\r\n  ").is_empty());

    let lf = "# Heading\n\nPara line 1\nPara line 2\n\n> Solo quote\n\n---";
    let crlf = lf.replace('\n', "\r\n");
    assert_eq!(parse_blocks(&crlf), parse_blocks(lf));

    let double_cr = "# Heading\r\r\n\r\nPara line 1\r\r\nPara line 2";
    assert_eq!(
        render_markdown(double_cr).html,
        "<h1>Heading</h1>\n<p>Para line 1 Para line 2</p>"
    );

    let bare_cr = "before\rafter\r";
    assert_eq!(
        parse_blocks(bare_cr),
        vec![MarkdownBlock::Paragraph {
            children: vec![InlineNode::Text {
                text: "before\rafter".to_owned(),
            }],
        }]
    );
}

#[test]
fn terminates_paragraphs_on_every_block_boundary_without_blank_lines() {
    let src = concat!(
        "Para before fence\n```rs\nlet a = 1;\n```\n",
        "Para before heading\n## Sub\n",
        "Para before dash break\n---\n",
        "Para before star break\n* * *\n",
        "Para before underscore break\n___\n",
        "Para before quote\n> Single line quote\n",
        "Para before unordered\n- Bullet\n",
        "Para before ordered\n2. Step\n",
        "Para before blank\n\nFinal para",
    );
    let doc = render_markdown(src);
    assert_eq!(
        doc.html,
        concat!(
            "<p>Para before fence</p>\n",
            "<pre><code class=\"language-rs\">let a = 1;</code></pre>\n",
            "<p>Para before heading</p>\n",
            "<h2>Sub</h2>\n",
            "<p>Para before dash break</p>\n",
            "<hr />\n",
            "<p>Para before star break</p>\n",
            "<hr />\n",
            "<p>Para before underscore break</p>\n",
            "<hr />\n",
            "<p>Para before quote</p>\n",
            "<blockquote><p>Single line quote</p></blockquote>\n",
            "<p>Para before unordered</p>\n",
            "<ul><li>Bullet</li></ul>\n",
            "<p>Para before ordered</p>\n",
            "<ol start=\"2\"><li>Step</li></ol>\n",
            "<p>Para before blank</p>\n",
            "<p>Final para</p>",
        )
    );
}

#[test]
fn keeps_non_boundary_trigger_lines_inside_paragraphs() {
    let src = concat!(
        "Lead line\n",
        "`inline code` on next line\n",
        "#notheading\n",
        "####### seven hashes\n",
        "--not-break\n",
        "-*- mixed\n",
        "*not-list\n",
        "__not-break\n",
        "_word_\n",
        "123 not ordered\n",
        "999999999999999999999. overflow\n",
        "plain continuation 日本語",
    );
    let blocks = parse_blocks(src);
    assert_eq!(blocks.len(), 1);
    assert!(matches!(blocks[0], MarkdownBlock::Paragraph { .. }));
    assert_eq!(
        render_markdown(src).html,
        concat!(
            "<p>Lead line ",
            "<code>inline code</code> on next line ",
            "#notheading ",
            "####### seven hashes ",
            "--not-break ",
            "-*- mixed ",
            "*not-list ",
            "__not-break ",
            "_word_ ",
            "123 not ordered ",
            "999999999999999999999. overflow ",
            "plain continuation 日本語</p>",
        )
    );
}

#[test]
fn handles_code_fence_and_thematic_break_edge_cases() {
    let fences = "```python_3-dev!\ncode\n```\n\n```\n```\n\n```日本語\nutf8\n```";
    assert_eq!(
        render_markdown(fences).html,
        concat!(
            "<pre><code class=\"language-python_3-dev\">code</code></pre>\n",
            "<pre><code></code></pre>\n",
            "<pre><code>utf8</code></pre>",
        )
    );

    for non_break in ["---x", "-*-", "__", " _ - _ "] {
        assert!(matches!(
            parse_blocks(non_break).first(),
            Some(MarkdownBlock::Paragraph { .. })
        ));
    }
    assert_eq!(
        parse_blocks("\u{00A0}-\t-\u{2003}-"),
        vec![MarkdownBlock::ThematicBreak]
    );
}

#[test]
fn handles_table_width_and_alignment_edge_cases() {
    let table = "A | B\n:--- | ---:\n1 | 2 | 3\n4 |";
    let text = |s: &str| vec![InlineNode::Text { text: s.to_owned() }];
    assert_eq!(
        parse_blocks(table),
        vec![MarkdownBlock::Table {
            headers: vec![text("A"), text("B")],
            rows: vec![vec![text("1"), text("2"), text("3")], vec![text("4")]],
        }]
    );
}

#[test]
fn preserves_nested_parens_and_later_links_after_unclosed_parens() {
    let nested = "[wiki](https://example.test/a_(b_(c)))";
    assert_eq!(
        render_markdown(nested).html,
        "<p><a href=\"https://example.test/a_(b_(c))\" rel=\"noopener noreferrer\">wiki</a></p>"
    );

    let after_unclosed = "[a]([ok](https://example.test/path)";
    assert_eq!(
        render_markdown(after_unclosed).html,
        "<p>[a](<a href=\"https://example.test/path\" rel=\"noopener noreferrer\">ok</a></p>"
    );

    let double_bracket_unclosed = "[[a]([b](https://example.test/x)";
    assert_eq!(
        render_markdown(double_bracket_unclosed).html,
        "<p>[[a](<a href=\"https://example.test/x\" rel=\"noopener noreferrer\">b</a></p>"
    );

    let unsafe_after_unclosed = "[a](unclosed [bad](javascript:alert(1))";
    assert_eq!(
        render_markdown(unsafe_after_unclosed).html,
        "<p>[a](unclosed bad</p>"
    );

    let exhausted = "[a](unclosed [b](still_unclosed";
    assert_eq!(
        render_markdown(exhausted).html,
        format!("<p>{exhausted}</p>")
    );

    for (raw, expected) in [
        ("HTTPS://example.test/A", Some("HTTPS://example.test/A")),
        ("Http://example.test/B", Some("Http://example.test/B")),
        ("MAILTO:user@example.test", Some("MAILTO:user@example.test")),
        ("a", Some("a")),
    ] {
        assert_eq!(sanitize_url(raw).as_deref(), expected);
    }
}

#[test]
fn handles_unclosed_emphasis_code_spans_and_unicode_delimiters() {
    for (src, html) in [
        ("**a ** ** end", "<p>**a ** ** end</p>"),
        ("***a ** end", "<p>***a ** end</p>"),
        ("*a * * end", "<p>*a * * end</p>"),
        ("**open*", "<p>*<em>open</em></p>"),
        ("`a` and `unclosed", "<p><code>a</code> and `unclosed</p>"),
        ("``a`", "<p>`<code>a</code></p>"),
        (
            "| A | |\n| --- | --- |\n|  | x |",
            concat!(
                "<table><thead><tr><th>A</th><th></th></tr></thead>",
                "<tbody><tr><td></td><td>x</td></tr></tbody></table>",
            ),
        ),
        (
            "héllo **wörld** and *日本語* with `🚀` and [λ](https://example.test/λ)",
            concat!(
                "<p>héllo <strong>wörld</strong> and <em>日本語</em> with ",
                "<code>🚀</code> and ",
                "<a href=\"https://example.test/λ\" rel=\"noopener noreferrer\">λ</a></p>",
            ),
        ),
        (
            "x\u{00A0}*a*\u{00A0}y",
            "<p>x\u{00A0}<em>a</em>\u{00A0}y</p>",
        ),
        ("a *\u{00A0}b*", "<p>a *\u{00A0}b*</p>"),
    ] {
        assert_eq!(render_markdown(src).html, html, "mismatch for: {src}");
    }
}

#[test]
fn adversarial_parens_and_unclosed_stars_stay_linear_and_exact() {
    let parens_then_link = format!(
        "{}[docs](https://example.test/api)",
        "fn_call(arg) ".repeat(5_000)
    );
    let unclosed_double_stars = format!("**a {}end", "** ".repeat(10_000));
    let triple_then_double = format!("***a {}end", "** ".repeat(10_000));
    let unclosed_then_valid = format!("{}[ok](https://example.test/end)", "[b](".repeat(10_000));

    let started = Instant::now();
    let p_blocks = parse_blocks(&parens_then_link);
    let u_blocks = parse_blocks(&unclosed_double_stars);
    let t_blocks = parse_blocks(&triple_then_double);
    let v_blocks = parse_blocks(&unclosed_then_valid);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "adversarial markdown took {:?}",
        started.elapsed()
    );

    assert!(matches!(
        p_blocks.as_slice(),
        [MarkdownBlock::Paragraph { children }]
            if matches!(
                children.as_slice(),
                [InlineNode::Text { .. }, InlineNode::Link { href, .. }]
                    if href == "https://example.test/api"
            )
    ));
    assert_eq!(u_blocks.len(), 1);
    assert_eq!(t_blocks.len(), 1);
    assert!(matches!(
        v_blocks.as_slice(),
        [MarkdownBlock::Paragraph { children }]
            if matches!(
                children.last(),
                Some(InlineNode::Link { href, .. }) if href == "https://example.test/end"
            )
    ));
}
