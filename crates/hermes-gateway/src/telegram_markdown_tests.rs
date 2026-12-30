// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{escape_markdown, split_telegram_markdown_v2, to_telegram_markdown_v2};

fn assert_converts(cases: &[(&str, &str)]) {
    for (markdown, telegram) in cases {
        assert_eq!(to_telegram_markdown_v2(markdown), *telegram, "{markdown:?}");
    }
}

#[test]
fn the_message_from_issue_1661_is_formatted() {
    let markdown = "**粗体** *斜体* ~~删除线~~ [link](https://example.org)\n> 引用\n\n```python\nprint(\"你好\")\n```";
    let telegram = "*粗体* _斜体_ ~删除线~ [link](https://example.org)\n>引用\n\n```python\nprint(\"你好\")\n```";
    assert_converts(&[(markdown, telegram)]);
}

#[test]
fn emphasis_may_nest_and_touch() {
    assert_converts(&[
        ("***both***", "_*both*_"),
        ("**a *b* c**", "*a _b_ c*"),
        ("*a **b** c*", "_a *b* c_"),
        ("***a* b**", "*_a_ b*"),
        ("***a** b*", "_*a* b_"),
        ("**a *b***", "*a _b_*"),
        ("**~~a~~**", "*~a~*"),
        ("****a****", "*a*"),
        ("**a****b**", "*a\\*\\*\\*\\*b*"),
        ("*a****b***", "_a*b*_"),
        ("**粗体：**文字", "*粗体：*文字"),
    ]);
}

#[test]
fn marks_that_do_not_pair_stay_text() {
    assert_converts(&[
        ("* item\n- item", "\\* item\n\\- item"),
        ("2 * 3 * 4", "2 \\* 3 \\* 4"),
        ("**2*3 = 6**", "*2\\*3 \\= 6*"),
        ("**rm *.tmp**", "*rm \\*\\.tmp*"),
        ("**open", "\\*\\*open"),
        ("***a*", "\\*\\*_a_"),
        ("*a ~~b* c~~", "_a \\~\\~b_ c\\~\\~"),
        ("**a\nb**", "\\*\\*a\nb\\*\\*"),
        ("~5 and ~6, ~~~x~~~", "\\~5 and \\~6, \\~\\~\\~x\\~\\~\\~"),
        ("****", "\\*\\*\\*\\*"),
        ("*a*b*c*", "_a_b_c_"),
    ]);
}

#[test]
fn underscores_are_text() {
    assert_converts(&[(
        "_a_ snake_case __init__.py",
        "\\_a\\_ snake\\_case \\_\\_init\\_\\_\\.py",
    )]);
}

#[test]
fn reserved_characters_are_escaped_and_other_text_is_not() {
    assert_converts(&[
        ("", ""),
        (
            "a\tb, 'c' & é \u{1f600}\u{1f600}",
            "a\tb, 'c' & é \u{1f600}\u{1f600}",
        ),
        (
            "[x] (y) + {z} | = 1.5!",
            "\\[x\\] \\(y\\) \\+ \\{z\\} \\| \\= 1\\.5\\!",
        ),
        ("a > b...", "a \\> b\\.\\.\\."),
        ("one\r\ntwo\r\n", "one\ntwo\n"),
    ]);
}

#[test]
fn a_backslash_escapes_marks_only() {
    assert_converts(&[
        ("\\*a\\* snake\\_case", "\\*a\\* snake\\_case"),
        ("C:\\Users\\.cargo", "C:\\\\Users\\\\\\.cargo"),
        ("\\\\*a", "\\\\\\*a"),
        ("end\\", "end\\\\"),
    ]);
}

#[test]
fn headings_are_bold() {
    assert_converts(&[
        ("# Title", "*Title*"),
        ("  ###### Six #1 ", "*Six \\#1*"),
        ("## **Bold** and *slanted* `x`", "*Bold and _slanted_ `x`*"),
        ("####### seven", "\\#\\#\\#\\#\\#\\#\\# seven"),
        ("#tag", "\\#tag"),
        ("# ", "\\# "),
    ]);
}

#[test]
fn quotes_keep_their_layout() {
    assert_converts(&[
        ("> a\n>\n> - b\n>   - **c**", ">a\n>\n>\\- b\n>  \\- *c*"),
        (">> nested", ">nested"),
        ("> > nested", ">nested"),
        ("  > indented", ">indented"),
        (">  > odd", "> \\> odd"),
        ("> ## Title", ">*Title*"),
    ]);
}

#[test]
fn code_spans_keep_their_content() {
    assert_converts(&[
        ("`a_b` c.d", "`a_b` c\\.d"),
        ("`C:\\x` and ``a`b``", "`C:\\\\x` and `a\\`b`"),
        ("`` `x` ``", "`\\`x\\``"),
        ("` `", "` `"),
        ("` a`", "` a`"),
        ("```x```", "`x`"),
        ("**use `*` here**", "*use `*` here*"),
        ("it`s 1.5", "it\\`s 1\\.5"),
        ("``a` b", "\\`\\`a\\` b"),
        ("`a\nb`", "\\`a\nb\\`"),
    ]);
}

#[test]
fn code_blocks_keep_their_content() {
    assert_converts(&[
        ("```\na`b_c \\ **d**\n```", "```\na\\`b_c \\\\ **d**\n```"),
        (
            "```rust title=x\nfn a() {}\n```\n*b*",
            "```rust\nfn a() {}\n```\n_b_",
        ),
        ("~~~~sh\n~~~\n```\n~~~~", "```sh\n~~~\n\\`\\`\\`\n```"),
        ("````md\n```\n````` ", "```md\n\\`\\`\\`\n```"),
        ("```a`b\n*c*", "\\`\\`\\`a\\`b\n_c_"),
        ("```\r\na\r\n```\r\n", "```\na\n```\n"),
    ]);
}

#[test]
fn a_code_block_in_a_list_loses_its_shared_indentation() {
    assert_converts(&[(
        "- a\n  ```\n  if x:\n      y\n z\n  ```",
        "\\- a\n```\nif x:\n    y\nz\n```",
    )]);
}

#[test]
fn an_open_code_block_is_closed() {
    assert_converts(&[("a\n```sh\nls", "a\n```sh\nls\n```"), ("```", "```\n```")]);
}

#[test]
fn links_open_or_stay_as_written() {
    assert_converts(&[
        ("[a.b](https://x.y/z_1)", "[a\\.b](https://x.y/z_1)"),
        ("[**a** b](http://x.y)", "[*a* b](http://x.y)"),
        ("**[a **b** c](http://x.y)**", "*[a b c](http://x.y)*"),
        ("[a](https://x.y/w_(y)\\z)", "[a](https://x.y/w_(y\\)\\\\z)"),
        (
            "[a](<https://x.y/z>) [b](tg://user?id=1)",
            "[a](https://x.y/z) [b](tg://user?id=1)",
        ),
        (
            "[a](HTTPS://x.y/z) [b](TG://user?id=1)",
            "[a](HTTPS://x.y/z) [b](TG://user?id=1)",
        ),
        ("[a](https://x.y \"title\")", "[a](https://x.y)"),
        ("[a](https://x.y z)", "\\[a\\]\\(https://x\\.y z\\)"),
        ("[a](https://)", "\\[a\\]\\(https://\\)"),
        ("[a](tg://)", "\\[a\\]\\(tg://\\)"),
        ("[a](src/main.rs)", "\\[a\\]\\(src/main\\.rs\\)"),
        ("[](https://x.y)", "[https://x\\.y](https://x.y)"),
        ("![pic](https://x.y/z.png)!", "[pic](https://x.y/z.png)\\!"),
        ("![pic](y.png)", "\\!\\[pic\\]\\(y\\.png\\)"),
        ("[a [b] \\] c](http://x.y)", "[a \\[b\\] \\] c](http://x.y)"),
        (
            "[a [b](http://y.z)](http://x.y)",
            "[a \\[b\\]\\(http://y\\.z\\)](http://x.y)",
        ),
        ("[a] (http://x.y) [b", "\\[a\\] \\(http://x\\.y\\) \\[b"),
        ("[a](http://x.y", "\\[a\\]\\(http://x\\.y"),
    ]);
}

#[test]
fn a_link_whose_host_telegram_drops_shows_its_address() {
    let signed_in = "user:a.b@";
    for target in [
        "http://localhost:3000",
        "HTTPS://nas",
        "http://nas:5000/a.b",
        "http://nas?a.b",
        "http://nas#a.b",
        "http://user.name@nas",
        &format!("http://{signed_in}nas:1"),
        "http://[::1",
        "http://[::1]a",
        "http://[nas]:80",
        "http://::1",
        "http://[not.an.ip]",
        "http://[::1.2]",
        "http://[::1.2",
        "http://[::1]a.b",
        "http://a.b]",
        "http://.",
        "http://..",
        "http://a..b",
        "http://localhost.",
        "http://.localhost",
        "http://[::1]:abc",
        "http://[::1]:99999",
        "http://a.b:abc",
        "http://a.b:3000:80",
        "http://a.b:/c",
        "http://a.b:0",
        "http://[::1]:",
        "http:///a.b",
        "http://?a.b",
        "http://:80",
        "http://user.name@",
    ] {
        let shown = to_telegram_markdown_v2(&format!("[open it]({target})"));
        assert_eq!(shown.replace('\\', ""), format!("[open it]({target})"));
        assert!(shown.starts_with("\\[open it\\]\\("), "{shown}");
    }
}

#[test]
fn a_link_with_valid_host_or_special_delimiter_formats_explicitly() {
    let signed_in = "user:a.b@";
    assert_eq!(
        to_telegram_markdown_v2("[open it](http://nas:5000/a.b)"),
        "\\[open it\\]\\(http://nas:5000/a\\.b\\)"
    );
    assert_eq!(
        to_telegram_markdown_v2("[open it](http://localhost\\a.b)"),
        "\\[open it\\]\\(http://localhost\\\\a\\.b\\)"
    );
    assert_eq!(
        to_telegram_markdown_v2("[open it](http://nas\\@example.com)"),
        "\\[open it\\]\\(http://nas\\\\@example\\.com\\)"
    );
    assert_eq!(
        to_telegram_markdown_v2("[open it](<http://localhost:3000>)"),
        "\\[open it\\]\\(<http://localhost:3000\\>\\)"
    );
    for target in [
        "http://127.0.0.1:3000",
        "http://nas.local:5000/a",
        &format!("http://{signed_in}nas.local"),
        "http://[::1]:3000",
        "http://[::1]",
        "https://[2001:db8::1]/a",
        "http://user@[::1]",
        "https://example.com.",
        "http://example.com:1/a",
        "tg://settings",
    ] {
        let link = format!("[open it]({target})");
        assert_eq!(to_telegram_markdown_v2(&link), link);
    }
}

#[test]
fn marks_in_an_address_that_stays_visible_are_not_formatting() {
    assert_converts(&[
        (
            "[*open*](http://nas:5000/search?q=*foo*)",
            "\\[_open_\\]\\(http://nas:5000/search?q\\=\\*foo\\*\\)",
        ),
        (
            "*see [open](http://nas/*a) now*",
            "_see \\[open\\]\\(http://nas/\\*a\\) now_",
        ),
        (
            "![x](http://nas/~~a~~`b`) *c*",
            "\\!\\[x\\]\\(http://nas/\\~\\~a\\~\\~\\`b\\`\\) _c_",
        ),
        (
            "[open](http://nas/my\\_file \"*a*\")",
            "\\[open\\]\\(http://nas/my\\_file \"\\*a\\*\"\\)",
        ),
        ("[a](nas/*b*)", "\\[a\\]\\(nas/_b_\\)"),
    ]);
}

#[test]
fn a_link_labelled_with_its_address_shows_it_once() {
    let link = "[http://nas:5000/a](http://nas:5000/a)";
    assert_converts(&[
        (link, link),
        ("[ http://nas ](<http://nas>)", "[ http://nas ](http://nas)"),
        ("[](http://nas:5000/a)", link),
        ("![ ](http://nas:5000/a)", link),
        (
            "[http://nas:5000](http://nas:5000/a)",
            "\\[http://nas:5000\\]\\(http://nas:5000/a\\)",
        ),
        ("[nas](nas)", "\\[nas\\]\\(nas\\)"),
    ]);
}

#[test]
fn escaped_text_is_shown_exactly() {
    let text = "# **a** _b_ ~~c~~ `d` [e](https://x.y) \\*f\n> g\n~~~\n![h](https://y.z) \\\\ \\";
    let shown: String = to_telegram_markdown_v2(&escape_markdown(text));
    let mut unescaped = String::new();
    let mut chars = shown.chars();
    while let Some(c) = chars.next() {
        unescaped.push(if c == '\\' { chars.next().unwrap() } else { c });
    }
    assert_eq!(unescaped, text);
    assert_eq!(escape_markdown("plain (text) 1.5!"), "plain (text) 1.5!");
}

#[test]
fn split_telegram_markdown_v2_bounds_escaped_utf16_length() {
    let dots = ".".repeat(4096);
    let chunks = split_telegram_markdown_v2(&dots, 4096);
    assert!(chunks.len() >= 2);
    for chunk in &chunks {
        assert!(to_telegram_markdown_v2(chunk).encode_utf16().count() <= 4096);
    }
    assert_eq!(chunks.concat(), dots);

    let cjk_dots = "日.".repeat(8);
    let cjk_chunks = split_telegram_markdown_v2(&cjk_dots, 2);
    assert_eq!(cjk_chunks.concat(), cjk_dots);
    for chunk in &cjk_chunks {
        assert!(
            to_telegram_markdown_v2(chunk).encode_utf16().count() <= 2
                || chunk.chars().count() <= 1
        );
    }

    // Fenced code whose reopened fence cannot shrink via split_markdown still terminates.
    let fenced = "```\n..........\n```";
    let fenced_chunks = split_telegram_markdown_v2(fenced, 8);
    assert!(fenced_chunks.len() >= 2);

    // Exact max_utf16 boundary does not over-split, and max_utf16=1 terminates on escaped chars.
    assert_eq!(split_telegram_markdown_v2("....", 8), vec!["...."]);
    assert_eq!(split_telegram_markdown_v2("....", 7), vec!["..", ".."]);
    assert_eq!(split_telegram_markdown_v2("..", 1), vec![".", "."]);

    // CommonMark rule-of-three multiple-of-3 width and multi-opener triple-closer stack cases.
    assert_eq!(to_telegram_markdown_v2("*a**"), "_a_\\*");
    assert_eq!(to_telegram_markdown_v2("**a***b***"), "*a*_b_\\*\\*");
    assert_eq!(to_telegram_markdown_v2("*a **b***"), "_a *b*_");
    assert_eq!(to_telegram_markdown_v2("**a *b***"), "*a _b_*");
    assert_eq!(to_telegram_markdown_v2("**a *b *c***"), "\\*_a b c_");
}

#[test]
fn split_telegram_markdown_v2_preserves_multibyte_messages_within_utf16_limit() {
    let cjk = "日".repeat(3000);
    assert_eq!(split_telegram_markdown_v2(&cjk, 4096), vec![cjk]);

    let emoji = "😀".repeat(2000);
    assert_eq!(split_telegram_markdown_v2(&emoji, 4096), vec![emoji]);

    let dots = ".".repeat(2048);
    assert_eq!(split_telegram_markdown_v2(&dots, 4096), vec![dots]);

    let bold_fits = format!("**{}**", "a".repeat(4092));
    assert_eq!(
        split_telegram_markdown_v2(&bold_fits, 4096),
        vec![bold_fits]
    );

    let bold_source_over = format!("**{}**", "a".repeat(4094));
    let bold_chunks = split_telegram_markdown_v2(&bold_source_over, 4096);
    assert!(bold_chunks.len() >= 2);
    for chunk in &bold_chunks {
        assert!(chunk.encode_utf16().count() <= 4096);
        assert!(to_telegram_markdown_v2(chunk).encode_utf16().count() <= 4096);
    }

    let long_cjk = "日".repeat(5000);
    let long_chunks = split_telegram_markdown_v2(&long_cjk, 4096);
    assert_eq!(long_chunks.len(), 2);
    assert_eq!(long_chunks[0].chars().count(), 4096);
    assert_eq!(long_chunks[1].chars().count(), 904);
}

#[test]
fn tilde_fence_allows_backticks_in_info_string_and_unmatched_brackets_stay_linear() {
    assert_eq!(
        to_telegram_markdown_v2("~~~text`tag\n*raw*\n~~~"),
        "```text\\`tag\n*raw*\n```"
    );
    assert_eq!(
        to_telegram_markdown_v2("```a`b\n*italic*"),
        "\\`\\`\\`a\\`b\n_italic_"
    );
    let brackets = "[".repeat(4096);
    assert_eq!(to_telegram_markdown_v2(&brackets), "\\[".repeat(4096));
}
