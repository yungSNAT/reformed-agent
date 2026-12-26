// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use crate::platforms::google_chat::format::{
    format_message, resolve_message_name, validate_api_base_url, validate_space_name,
    validate_thread_name,
};

#[test]
fn format_converts_markdown_preserves_code_and_strips_tofu() {
    assert_eq!(format_message(""), "");
    let input = "## Heading\n**bold** and ***both*** [Docs](https://example.test) `\u{200b}**raw**`\n```rs\n**kept**\n```\u{fe0f}\u{e0100}  extra";
    let rendered = format_message(input);
    assert!(rendered.contains("*Heading*"));
    assert!(rendered.contains("*bold*"));
    assert!(rendered.contains("*_both_*"));
    assert!(rendered.contains("<https://example.test|Docs>"));
    assert!(rendered.contains("`\u{200b}**raw**`"));
    assert!(rendered.contains("```rs\n**kept**\n```"));
    assert!(rendered.contains("\u{fe0f}\u{e0100}"));
    assert_eq!(format_message("# \nnext"), "# \nnext");
    assert_eq!(format_message("*a* and *two words*"), "_a_ and _two words_");
    assert_eq!(format_message("2 * 3 * 4"), "2 * 3 * 4");
    assert!(rendered.contains("  extra"));
    assert_eq!(format_message("  - nested"), "  - nested");
    for nested in [
        "**see `code`**",
        "## Heading `code`",
        "[**bold**](https://example.test)",
    ] {
        let out = format_message(nested);
        assert!(!out.contains('\x00'), "leaked placeholder in {out:?}");
    }
    assert_eq!(format_message("**see `code`**"), "*see `code`*");
    assert_eq!(
        format_message("[**bold**](https://example.test)"),
        "<https://example.test|*bold*>"
    );
    assert_eq!(format_message("**a\u{200b}b**"), "*ab*");
    let bomb = "`AAA` `\x00\x020;\x00\x020;` `\x00\x01`";
    assert_eq!(
        format_message(bomb),
        "`AAA` `\x00\x020;\x00\x020;` `\x00\x01`"
    );
}

#[test]
fn format_converts_markdown_inside_other_markdown() {
    for (input, expected) in [
        ("**bold *both* bold**", "*bold _both_ bold*"),
        ("**bold *both***", "*bold _both_*"),
        ("***both* bold**", "*_both_ bold*"),
        ("*italic **both** italic*", "_italic *both* italic_"),
        ("*italic **both***", "_italic *both*_"),
        ("***both***", "*_both_*"),
        (
            "## Title with **bold** and *italic*",
            "*Title with bold and _italic_*",
        ),
        ("## **Title**", "*Title*"),
        (
            "**[label](https://example.test)**",
            "*<https://example.test|label>*",
        ),
        (
            "[a *b*](https://example.test/*c*)",
            "<https://example.test/*c*|a _b_>",
        ),
        ("**a** and **b**", "*a* and *b*"),
    ] {
        assert_eq!(format_message(input), expected, "{input}");
    }
}

#[test]
fn validators_reject_unsafe_resource_names_and_urls() {
    assert_eq!(
        validate_space_name("spaces/AAA_1").expect("space"),
        "spaces/AAA_1"
    );
    for bad in [
        "",
        "users/user-9",
        " spaces/AAA",
        "spaces/AAA\r\n",
        "rooms/1",
        "spaces/../x",
        "spaces/a/b",
        "spaces/.dot",
        "spaces/a.b",
    ] {
        assert!(validate_space_name(bad).is_err(), "{bad:?}");
    }

    assert_eq!(
        validate_thread_name("spaces/AAA/threads/T-1").expect("thread"),
        "spaces/AAA/threads/T-1"
    );
    for bad in [
        "spaces/AAA",
        "spaces/AAA/threads/",
        "spaces/AAA/threads/a/b",
        "users/u1/threads/T-1",
        "spaces/AAA\t/threads/T-1",
        " spaces/AAA/threads/T-1",
    ] {
        assert!(validate_thread_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn message_name_validator_rejects_cross_space_and_whitespace() {
    assert_eq!(
        resolve_message_name("spaces/AAA", "msg.1").expect("bare msg"),
        "spaces/AAA/messages/msg.1"
    );
    assert_eq!(
        resolve_message_name("spaces/AAA", "spaces/AAA/messages/m.2").expect("same space"),
        "spaces/AAA/messages/m.2"
    );
    for bad in [
        "",
        "../x",
        "spaces/AAA/messages/..",
        "spaces/BBB/messages/m.2",
        "spaces/AAA\r\n/messages/m1",
        " m1",
    ] {
        assert!(resolve_message_name("spaces/AAA", bad).is_err(), "{bad:?}");
    }
}

#[test]
fn api_base_url_validator_rejects_unsafe_urls() {
    assert!(validate_api_base_url("https://chat.googleapis.com/v1").is_ok());
    assert!(validate_api_base_url("http://127.0.0.1:8080/v1").is_ok());
    for bad in [
        "",
        "http://chat.googleapis.com/v1",
        format!("https://user:{}@chat.googleapis.com/v1", "pw").as_str(),
        "https://user@chat.example.test/v1",
        format!("https://:{}@chat.example.test/v1", "pw").as_str(),
        "https://chat.googleapis.com/v1?x=1",
        "https://chat.googleapis.com/v1#frag",
        "https://chat.googleapis.com/\r\n",
        "not-a-url",
        "data:text/plain,hi",
    ] {
        assert!(validate_api_base_url(bad).is_err(), "{bad:?}");
    }
}
