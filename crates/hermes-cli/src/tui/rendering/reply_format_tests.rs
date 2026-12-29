// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

/// Each run of a style in a reply's inline text, as the look's name and the text.
fn inline_looks(text: &str) -> String {
    let code = Style::default().fg(Color::Red);
    let mut spans = Vec::new();
    push_inline_spans(
        &mut spans,
        inline_markdown_chars(text, Style::default(), code),
    );
    spans
        .iter()
        .map(|span| {
            let mut name = String::new();
            for (modifier, letter) in [
                (Modifier::BOLD, 'b'),
                (Modifier::ITALIC, 'i'),
                (Modifier::CROSSED_OUT, 's'),
                (Modifier::UNDERLINED, 'u'),
            ] {
                if span.style.add_modifier.contains(modifier) {
                    name.push(letter);
                }
            }
            if span.style.fg.is_some() {
                name.push('c');
            }
            match name.as_str() {
                "" => span.content.to_string(),
                name => format!("{name}<{}>", span.content),
            }
        })
        .collect()
}

#[test]
fn replies_show_emphasis_code_and_links_without_their_markers() {
    for (text, shown) in [
        ("plain", "plain"),
        ("a **b c** d", "a b<b c> d"),
        (
            "__A b__ and *i* or _i_, ~~s~~.",
            "b<A b> and i<i> or i<i>, s<s>.",
        ),
        ("***both***", "bi<both>"),
        ("**bold *both* bold**", "b<bold >bi<both>b< bold>"),
        ("*it **both** it*", "i<it >bi<both>i< it>"),
        ("**bold *both***", "b<bold >bi<both>"),
        ("(**b**) 大**b**大", "(b<b>) 大b<b>大"),
        ("use `a*b*c` now", "use c<a*b*c> now"),
        ("``a`b`` c", "c<a`b> c"),
        ("**see `x`**", "b<see >c<x>"),
        ("\\*not\\* \\[x] C:\\dir", "*not* [x] C:\\dir"),
        // Text that only looks like Markdown stays whole.
        ("2 * 3 * 4", "2 * 3 * 4"),
        ("2*3*4 and x**2 + y**2", "2*3*4 and x**2 + y**2"),
        (
            "snake_case_name _private_name",
            "snake_case_name _private_name",
        ),
        ("*open **open ~~open", "*open **open ~~open"),
        ("**** ** *", "**** ** *"),
        ("*a *b", "*a *b"),
        ("`open ``", "`open ``"),
        ("tail\\", "tail\\"),
        ("*", "*"),
        ("`", "`"),
        ("__init__.py and _a_", "__init__.py and i<a>"),
        (
            "a/__init__.py, __pycache__/ x",
            "a/__init__.py, __pycache__/ x",
        ),
        ("a/_b_ e._f_ g-_h_ i=_j_", "a/_b_ e._f_ g-_h_ i=_j_"),
        ("_ann_@mail.example bo@_x_ y", "_ann_@mail.example bo@_x_ y"),
        ("a/*b* (_c_).", "a/*b* (i<c>)."),
        // A marker belongs to the nearest one like it.
        ("*args takes *all* of it", "*args takes i<all> of it"),
        ("_id is the _primary_ key", "_id is the i<primary> key"),
        ("**a **b** c", "**a b<b> c"),
        ("*a **b c*", "i<a **b c>"),
        ("***Note:** text*", "bi<Note:>i< text>"),
        ("*it **both***", "i<it >bi<both>"),
        ("***a* b**", "bi<a>b< b>"),
        ("*a*** ***b*", "i<a>** **i<b>"),
        ("**a* b", "**a* b"),
        ("*a * b*", "i<a * b>"),
        ("*a 2*3 b*", "i<a 2*3 b>"),
        ("'**/a**' :**[x](u)**", "'**/a**' :bu<x>b< (u)>"),
        ("**API**s and **tools**", "b<API>s and b<tools>"),
        (
            "“*a*” —*b*— *Hamlet*'s *x*`y`",
            "“i<a>” —i<b>— i<Hamlet>'s i<x>c<y>",
        ),
        // Signs in code or after a backslash end nothing.
        ("**a `b** c`", "**a c<b** c>"),
        ("*a\\*b* c", "i<a*b> c"),
        ("**`x`** *`y`*", "c<x> c<y>"),
    ] {
        assert_eq!(inline_looks(text), shown, "{text:?}");
    }
    // The end of emphasis is looked for in the next 1,000 characters.
    let long = |len: usize| format!("*{}*", "a".repeat(len));
    assert!(inline_looks(&long(998)).starts_with("i<a"));
    assert_eq!(inline_looks(&long(999)), long(999));
    let late = "a ".repeat(600);
    assert_eq!(inline_looks(&format!("{late}*b*")), format!("{late}i<b>"));
}

#[test]
fn names_patterns_and_sums_keep_their_signs() {
    for text in [
        "src/*.rs, lib/*.rs /*x*/ *a/",
        "src/**/*.rs, lib/**/*.rs",
        "src/*, tests/* and **/node_modules/**",
        "**/*.rs,**/*.ts",
        "SELECT *, a.*, b.* FROM t",
        "count(*), sum(*)",
        "['*'] and ['*']",
        "*:80, *-*-* and */5",
        "(a)*(b)*(c) x[i]*y[j]*",
        "[*, *] {*} *; *) *] *} *| *",
        "C:\\src\\__init__.py C:\\logs\\*.log C:\\*a* C:\\[x]",
        "\\\\srv\\_share\\x_ d:\\~~a~~",
        "имя_файла_новое 数据_备份_新 café_été_à _é_é",
        "the __init__ method of __main__",
        "_X_/ _x_.y z",
        "handlers[key](event) f()[0](x) a_[b](c)",
        "src/**/*spec*.ts, *test*.py, logs/*error*",
        "find . -name \"*test*\" -print",
        "Run *_test.py or test_*.py",
        "Set AWS_*_KEY and GCP_*_KEY",
        ".*error.* ^.*foo.*$ A^*A = AA^*",
        "(*a)*(*b) (_x) or (y_)",
        "π*(s) = argmax_a Q*(s,a) α*β*γ 长*宽*高",
        "**kwargs or x**y, **2**3",
        "password: ********, **** **** **** 1234, ****1234****",
        "user **** pass ****, Name: ____ Date: ____",
        "~x~ ~~~y~~~",
        "Use __FILE__:__LINE__, __VA_ARGS__ and ___x___",
        "C:\\Program Files\\App\\_internal\\x.dll",
        "D:\\My Files\\[2024] src",
        "src\\__init__.py",
        "Match [A-Z](\\d+) or [a-z](?:x)",
    ] {
        assert_eq!(inline_looks(text), text);
    }
    for (text, shown) in [
        ("**/etc/hosts** */x*", "b</etc/hosts> */x*"),
        ("**-5 °C** **.env** **:x**", "b<-5 °C> b<.env> b<:x>"),
        (
            "(**\"x\"**) **_'x'_** 是**\"x\"**",
            "(b<\"x\">) bi<'x'> 是b<\"x\">",
        ),
        ("*(x)* *a*", "i<(x)> i<a>"),
        ("**C:\\dir\\**", "b<C:\\dir\\>"),
        ("**C:\\dir** \\_a", "b<C:\\dir> \\_a"),
        ("1C:\\_b snake\\_case", "1C:_b snake_case"),
        ("a\\\\b\\_c \\[ x^2 \\]", "a\\\\b_c [ x^2 ]"),
        ("~~/a/~~ __x Y__", "s</a/> b<x Y>"),
        ("**1) a** (**b (c)**) **`f(`**", "b<1) a> (b<b (c)>) c<f(>"),
        ("see[1](https://a.example)", "seeu<1> (https://a.example)"),
        ("*a* `*`b _c_ d", "i<a> c<*>b i<c> d"),
    ] {
        assert_eq!(inline_looks(text), shown, "{text:?}");
    }
}

#[test]
fn links_show_their_real_address() {
    for (text, shown) in [
        (
            "[the docs](https://a.example/x)",
            "u<the docs> (https://a.example/x)",
        ),
        ("see ![a plot](p.png)!", "see u<a plot> (p.png)!"),
        ("[**b** `c`](u)", "bu<b>u< >uc<c> (u)"),
        ("**[x](u)** y", "bu<x>b< (u)> y"),
        (
            "[wiki](https://a.example/b_(c)_(d)) e",
            "u<wiki> (https://a.example/b_(c)_(d)) e",
        ),
        (
            "[t](https://a.example \"Title\") [t](v 'T')",
            "u<t> (https://a.example) u<t> (v)",
        ),
        // A label that is an address may name another place.
        (
            "[https://good.example](https://bad.example)",
            "https://bad.example",
        ),
        (
            "[ WWW.good.example ](https://bad.example)",
            "https://bad.example",
        ),
        (
            "[visit www.good.example](https://bad.example)",
            "https://bad.example",
        ),
        (
            "[https:/\u{2060}/good.example](https://bad.example)",
            "https://bad.example",
        ),
        ("[same](same)", "same"),
        ("[](https://a.example/(b)/c)", "https://a.example/(b)/c"),
        (
            "[x](https://a\u{200b}b\u{202e}c.example)",
            "u<x> (https://a\u{fffd}b\u{fffd}c.example)",
        ),
        ("[x\u{202e}y\u{2066}](u)", "u<xy> (u)"),
        // Not links.
        ("[x]", "[x]"),
        ("[x] (y)", "[x] (y)"),
        ("[x]()", "[x]()"),
        ("[x](a b)", "[x](a b)"),
        // Text after an address is never dropped, unless it is a whole title.
        (
            "[x](https://good.example \"@bad.example/)",
            "[x](https://good.example \"@bad.example/)",
        ),
        ("[x](u \"a\" b\")", "[x](u \"a\" b\")"),
        ("[x](u \")", "[x](u \")"),
        (
            "[x](https://good.example\u{a0}\"@bad.example/)",
            "u<x> (https://good.example\u{a0}\"@bad.example/)",
        ),
        (
            "[x](<https://good.example\\> \"@bad.example/>)",
            "u<x> (https://good.example> \"@bad.example/)",
        ),
        ("[x](open", "[x](open"),
        ("a[0](1", "a[0](1"),
        ("hi! [x", "hi! [x"),
        ("[x](a(b", "[x](a(b"),
        ("!", "!"),
    ] {
        assert_eq!(inline_looks(text), shown, "{text:?}");
    }
}

#[test]
fn an_address_shows_exactly_as_it_is() {
    // Shown as written, wherever the address stands.
    for text in [
        "https://h.example/pkg/__init__.py",
        "https://a.example/_x_/y",
        "https://a.example/*x*/~~y~~/**z**",
        "<https://h.example/_x_/y>",
        "<https://h.example/*x*>,",
        "(see https://a.example/_x_).",
        "HTTPS://a.example/*x* b",
        "git+ssh://a.example/*x* b",
        "1https://a.example/*x* b",
        "大https://a.example/*x* b",
        "WWW.a.example/*x* b",
        "https://a.example/[x](y)",
        "https://a.example/ภาษาไทย/cafe\u{301}/é",
        // The sign at the end belongs to the address, as the address has another.
        "_https://a.example/_x_ y_z",
        "*https://a.example/*x* y",
        "[x](https://a.example/_x_ y)",
        "[x](<https://a.example/a)b>)",
        "[x](<https://a.example> y)",
        "[x](<>)",
        "[x](https://a.example/a\\)",
        "www.",
        "://x",
    ] {
        assert_eq!(inline_looks(text), text);
    }
    for (text, shown) in [
        ("**https://h.example/a**", "b<https://h.example/a>"),
        ("**https://h.example/a**.", "b<https://h.example/a>."),
        ("**https://h.example/a/** b", "b<https://h.example/a/> b"),
        ("**https://h.example/a**です", "b<https://h.example/a>です"),
        (
            "**<https://h.example/_a_>** b",
            "b<<https://h.example/_a_>> b",
        ),
        (
            "**_https://h.example/a_** *see https://h.example/b_c*",
            "bi<https://h.example/a> i<see https://h.example/b_c>",
        ),
        (
            "**a https://h.example/**/b** c**",
            "b<a https://h.example/**/b** c>",
        ),
        (
            "https://h.example/a `*b*` *c*",
            "https://h.example/a c<*b*> i<c>",
        ),
        ("https://h.example/a`*b*`", "https://h.example/ac<*b*>"),
        // Emphasis before a link ends in neither its label nor its address.
        ("_[x](https://a.example/_)", "_u<x> (https://a.example/_)"),
        ("*[x*](https://a.example/*)", "*u<x*> (https://a.example/*)"),
        (
            "**[x](https://a.example/**)**",
            "bu<x>b< (https://a.example/**)>",
        ),
        ("**a://** b", "b<a://> b"),
        ("://*x* y", "://*x* y"),
        ("https://a.example/(*`x`*", "https://a.example/(*c<x>*"),
        (
            "[w](https://a.example/(b)/*c*) e",
            "u<w> (https://a.example/(b)/*c*) e",
        ),
        // An escaped sign shows without its backslash, but `<` and `>` hold the address as it is.
        (
            "<https://bad.example\\_.good.example/>",
            "<https://bad.example\\_.good.example/>",
        ),
        ("https://a.example/a\\_b\\c", "https://a.example/a_b\\c"),
        (
            "[x](https://a.example/a\\_b\\)c)",
            "u<x> (https://a.example/a_b)c)",
        ),
        ("[x](C:\\_dir\\a.txt)", "u<x> (C:\\_dir\\a.txt)"),
        (
            "[x](<https://a.example/a b> \"T\")",
            "u<x> (https://a.example/a b)",
        ),
        (
            "[x](<https://a.example/ไทย>)",
            "u<x> (https://a.example/ไทย)",
        ),
        // A hidden character could make it pass for another address.
        (
            "`https://a\u{200b}b.example` `a\u{200b}b` https://a\u{2800}b\u{e0041}",
            "c<https://a\u{fffd}b.example> c<a\u{200b}b> https://a\u{fffd}b\u{fffd}",
        ),
        (
            "https://a\u{200b}b.example/\u{202e}c\u{ad}\u{fe0f}\u{1d173}",
            "https://a\u{fffd}b.example/\u{fffd}c\u{fffd}\u{fffd}\u{fffd}",
        ),
    ] {
        assert_eq!(inline_looks(text), shown, "{text:?}");
    }
}

#[test]
fn an_address_stays_whole_in_and_out_of_tables() {
    let cells = |line: &str| parse_table_cells(line).unwrap_or_default();
    let none: [&str; 0] = [];
    assert_eq!(cells("see https://a.example/?q=a|b now"), none);
    assert_eq!(cells("[a b](https://a.example/?q=a|b)"), none);
    assert_eq!(
        cells("x | https://a.example/?q=a|b"),
        ["x", "https://a.example/?q=a|b"]
    );
    assert_eq!(cells("a|https://a.example"), ["a", "https://a.example"]);
    assert_eq!(cells("https://a.example | b"), ["https://a.example", "b"]);
    assert_eq!(
        cells("|https://a.example|https://b.example|"),
        ["https://a.example", "https://b.example"]
    );
    assert_eq!(
        cells("| https://a.example/?q=a\\|b | c |"),
        ["https://a.example/?q=a|b", "c"]
    );
    for address in [
        "https://a.example/a/long/way/down",
        "Www.a.example/a/long/way/down",
    ] {
        let line = reply_lines(&format!("| {address} | b |"))[0].to_string();
        assert_eq!(line, format!("    │ {address} │ b │"));
    }
}

fn reply_lines(content: &str) -> Vec<Line<'static>> {
    let theme = Theme::default_theme();
    render_assistant_markdown_lines(
        content,
        &theme.resolved_styles(),
        &theme.colors.to_ratatui_colors(),
    )
}

#[test]
fn every_kind_of_reply_line_is_formatted() {
    let text = |content: &str| -> Vec<String> {
        reply_lines(content).iter().map(Line::to_string).collect()
    };
    assert_eq!(
        text("# A **b**\n> q `c`\n- i *j*\n- [ ] open\n- [x] done\n* [X] done\n1. n [l](u)\np _q_"),
        [
            "    # A b",
            "    ▎ q c",
            "    • i j",
            "    ☐ open",
            "    ☑ done",
            "    ☑ done",
            "    1. n l (u)",
            "    p q",
        ]
    );
    let address = "https://a.example/a/long/way/down";
    assert_eq!(
        text(&format!(
            "| **123456789012345678901234** | 1234567890123456789012345 | [x]({address}) |"
        )),
        [format!(
            "    │ 123456789012345678901234 │ 12345678901234567890123… │ x ({address}) │"
        )]
    );
}

#[test]
fn a_wrapped_reply_keeps_each_style_on_its_own_text() {
    let words = "word ".repeat(14);
    let lines = reply_lines(&format!("{words} **bold  words** `end`"));
    let text: Vec<String> = lines.iter().map(Line::to_string).collect();
    assert_eq!(
        text,
        [format!("    {words}bold"), "    words end".to_string()]
    );
    let bold = |line: &Line<'_>| -> Vec<String> {
        line.spans
            .iter()
            .filter(|span| span.style.add_modifier.contains(Modifier::BOLD))
            .map(|span| span.content.to_string())
            .collect()
    };
    assert_eq!(bold(&lines[0]), ["bold"]);
    assert_eq!(bold(&lines[1]), ["words", "end"]);
}

#[test]
fn code_in_more_languages_is_coloured() {
    for (lang, keyword) in [
        ("go", "func"),
        ("SQL", "select"),
        ("yaml", "true"),
        ("yml", "null"),
        ("jsx", "const"),
        ("tsx", "export"),
        ("shell", "then"),
    ] {
        assert!(keyword_set_for_lang(lang).contains(&keyword), "{lang}");
    }
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    for (lang, comment) in [
        ("rust", "  // it's 1 note"),
        ("tsx", "// note"),
        ("Go", "// note"),
        ("py", "# note"),
        ("shell", "# note"),
        ("yml", "# note"),
        ("sql", "-- note"),
    ] {
        let line = render_highlighted_code_line(comment, lang, &colors);
        assert_eq!(line.spans.len(), 2, "{lang}");
        assert_eq!(line.spans[1].content, comment);
        assert!(line.spans[1].style.add_modifier.contains(Modifier::ITALIC));
    }
    for (lang, code) in [("sql", "# note"), ("json", "// note"), ("rust", "x // y")] {
        let line = render_highlighted_code_line(code, lang, &colors);
        assert!(line.spans.len() > 2, "{lang}");
    }
}

const HIDDEN_LINK: &str = "Read \x1b]8;;https://hidden.example\x1b\\the docs\x1b]8;;\x07 now";

fn conversation_text(messages: &[Message], state: &mut TuiState) -> Vec<String> {
    let theme = Theme::default_theme();
    let styles = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();
    build_transcript_lines(messages, state, &styles, &colors, 80)
        .iter()
        .map(Line::to_string)
        .collect()
}

#[test]
fn hidden_link_codes_never_show_in_the_conversation() {
    let mut reply = Message::assistant(HIDDEN_LINK);
    reply.reasoning_content = Some(HIDDEN_LINK.to_string());
    let lines = conversation_text(
        &[Message::user(HIDDEN_LINK), reply],
        &mut TuiState::default(),
    );
    let shown = lines
        .iter()
        .filter(|line| line.trim() == "Read the docs now");
    assert_eq!(shown.count(), 3, "{lines:?}");
    assert!(!lines.concat().contains("hidden.example"), "{lines:?}");

    let nested = serde_json::json!({ "result": HIDDEN_LINK }).to_string();
    let object = serde_json::json!({ "result": nested }).to_string();
    for result in [HIDDEN_LINK, nested.as_str(), object.as_str()] {
        let card = format_tool_message_lines(result).join("\n");
        assert!(card.contains("Read the docs now"), "{card:?}");
        assert!(!card.contains("hidden.example"), "{card:?}");
    }
}

#[test]
fn a_link_code_that_is_still_arriving_never_shows() {
    let parts = [
        ("Read ", true),
        ("\x1b]8;;https://hidden.example\x1b\\", false),
        ("the docs", true),
        ("\x1b]8;;\x07", false),
        (" now", true),
    ];
    let (mut text, mut shown) = (String::new(), String::new());
    for (ch, visible) in parts
        .iter()
        .flat_map(|(part, visible)| part.chars().map(move |ch| (ch, *visible)))
    {
        text.push(ch);
        if visible {
            shown.push(ch);
        }
        let mut state = TuiState {
            stream_buffer: text.clone(),
            ..TuiState::default()
        };
        let lines = conversation_text(&[], &mut state);
        assert_eq!(lines[1..lines.len() - 2].concat().trim(), shown.trim());

        // Reasoning arrives in chunks, wherever they are cut.
        state.append_live_thinking(&text);
        state.append_live_thinking(&HIDDEN_LINK[text.len()..]);
        let thinking: String = state.live_thinking.split_whitespace().collect();
        assert_eq!(thinking, "Readthedocsnow", "{text:?}");
    }
    assert_eq!(text, HIDDEN_LINK);

    // A finished reply keeps the text after a code that never ends.
    let lines = conversation_text(
        &[Message::assistant("Send \x1b]0;name then BEL to set it.")],
        &mut TuiState::default(),
    );
    let reply = lines.concat();
    assert!(reply.contains("0;name then BEL to set it."), "{reply}");

    let mut state = TuiState::default();
    state.push_activity("Read \x1b]8;;https://hid…");
    assert_eq!(state.recent_activity, ["01. Read"]);
    // A new turn does not wait for the end of a code from the last one.
    state.append_live_thinking("\x1b]8;;https://hid");
    state.begin_processing_cycle("test");
    state.append_live_thinking("den");
    assert_eq!(state.live_thinking, "den");
}
