// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::reply_format_tests::{inline_looks, reply_lines};
use super::*;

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
