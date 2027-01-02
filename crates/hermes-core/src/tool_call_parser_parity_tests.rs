// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;

use super::*;

fn call_pairs(calls: &[ToolCall]) -> Vec<(&str, &str)> {
    calls
        .iter()
        .map(|call| {
            (
                call.function.name.as_str(),
                call.function.arguments.as_str(),
            )
        })
        .collect()
}

#[test]
fn plain_generics_nested_fences_and_large_html_return_empty_unchanged() {
    let plain = "  Plain reply without markup or fences.  ";
    assert_eq!(
        separate_text_and_calls(plain),
        ("Plain reply without markup or fences.".to_string(), vec![])
    );

    let generics_and_fences = concat!(
        "```rust\n",
        "fn map<T: Clone>(items: Vec<Option<T>>) -> Result<Vec<T>, Box<dyn std::error::Error>> {\n",
        "    // ````nested fence````\n",
        "    Ok(items.into_iter().flatten().collect())\n",
        "}\n",
        "```"
    );
    let (text, calls) = separate_text_and_calls(generics_and_fences);
    assert!(calls.is_empty());
    assert_eq!(text, generics_and_fences);

    let html = "<section class=\"row\"><span>a &lt; b</span></section>\n".repeat(2_000);
    let (html_text, html_calls) = separate_text_and_calls(&html);
    assert!(html_calls.is_empty());
    assert_eq!(html_text, html.trim());
}

#[test]
fn unclosed_tags_and_empty_blocks_preserve_exact_stripping_behavior() {
    // Unclosed tags match the literal pre-check but not the regex -> Cow::Borrowed path.
    let unclosed = "Keep <function_calls> and <tool_call name=\"a\"> and <tool_use> and <tool_call> and ```tool_call";
    let (text, calls) = separate_text_and_calls(unclosed);
    assert!(calls.is_empty());
    assert_eq!(text, unclosed);

    // Empty / invalid blocks yield zero calls but are still stripped from plain text.
    let empty_blocks = concat!(
        "Lead ",
        "<function_calls>no invoke here</function_calls>",
        " mid ",
        "<tool_use><description>nameless</description></tool_use>",
        " more ",
        "<tool_call>42</tool_call>",
        " tail\n",
        "```tool_call\n{bad json}\n```"
    );
    let (stripped, empty_calls) = separate_text_and_calls(empty_blocks);
    assert!(empty_calls.is_empty());
    assert_eq!(stripped, "Lead  mid  more  tail");
}

#[test]
fn stitched_fenced_block_after_function_calls_removal_is_stripped() {
    let stitched = concat!(
        "Start ",
        "```tool<function_calls>ignored</function_calls>_call\n",
        "{\"name\":\"ping\"}\n",
        "```",
        " end"
    );
    let (text, calls) = separate_text_and_calls(stitched);
    assert!(calls.is_empty());
    assert_eq!(text, "Start  end");
}

#[test]
fn xml_format_precedence_matches_original_parser() {
    // <function_calls> takes precedence over every later format.
    let fc_and_tc = concat!(
        "<function_calls><invoke name=\"first\"><parameter name=\"a\">1</parameter></invoke></function_calls>",
        "<tool_call name=\"second\"><argument name=\"b\">2</argument></tool_call>",
        "<tool_use><name>third</name></tool_use>",
        "<tool_call>{\"name\":\"fourth\"}</tool_call>",
        "\n```tool_call\n{\"name\":\"fifth\"}\n```"
    );
    assert_eq!(
        call_pairs(&parse_tool_calls(fc_and_tc).unwrap()),
        [("first", r#"{"a":1}"#)]
    );

    // Empty <function_calls> falls through to <tool_call name='...'> (single-quoted).
    let single_quoted = concat!(
        "<function_calls>empty</function_calls>",
        "<tool_call name='quoted'><argument name='k'>plain text</argument></tool_call>",
        "<tool_use><name>ignored</name></tool_use>"
    );
    assert_eq!(
        call_pairs(&parse_tool_calls(single_quoted).unwrap()),
        [("quoted", r#"{"k":"plain text"}"#)]
    );
}

#[test]
fn tool_use_bare_and_fenced_fallback_order_match_original_parser() {
    // <tool_use> takes precedence over bare <tool_call> and fenced blocks.
    let use_and_bare = concat!(
        "<tool_use><name>chosen</name><arguments>raw text</arguments></tool_use>",
        "<tool_call>{\"name\":\"bare\"}</tool_call>",
        "\n```tool_call\n{\"name\":\"fenced\"}\n```"
    );
    assert_eq!(
        call_pairs(&parse_tool_calls(use_and_bare).unwrap()),
        [("chosen", r#"{"value":"raw text"}"#)]
    );

    // Empty <tool_use> falls through to bare <tool_call> ahead of fenced blocks.
    let bare_over_fenced = concat!(
        "<tool_use><name> </name></tool_use>",
        "<tool_call>{\"name\":\"bare\",\"arguments\":{\"ok\":true}}</tool_call>",
        "\n```tool_call\n{invalid}\n```"
    );
    assert_eq!(
        call_pairs(&parse_tool_calls(bare_over_fenced).unwrap()),
        [("bare", r#"{"ok":true}"#)]
    );

    // Empty XML tags fall through to fenced ```tool_call blocks.
    let fallthrough_fenced = concat!(
        "<function_calls></function_calls><tool_use></tool_use><tool_call>42</tool_call>\n",
        "```tool_call\n{\"name\":\"final\",\"arguments\":{\"n\":3}}\n```"
    );
    assert_eq!(
        call_pairs(&parse_tool_calls(fallthrough_fenced).unwrap()),
        [("final", r#"{"n":3}"#)]
    );
}

#[test]
fn separate_text_and_calls_strips_fenced_tool_call_and_preserves_multiline_order() {
    let fenced = concat!(
        "Before fence.\n",
        "```tool_call\n",
        "[{\"name\":\"one\",\"arguments\":{\"a\":1}},{\"name\":\"two\",\"arguments\":{\"b\":2}}]\n",
        "```\n",
        "After fence."
    );
    let (text, calls) = separate_text_and_calls(fenced);
    assert_eq!(text, "Before fence.\n\nAfter fence.");
    assert_eq!(
        call_pairs(&calls),
        [("one", r#"{"a":1}"#), ("two", r#"{"b":2}"#)]
    );
}

#[test]
fn concurrent_parsing_produces_unique_ids_and_consistent_results() {
    let payload = concat!(
        "Running checks.\n",
        "<function_calls>\n",
        "<invoke name=\"write_file\">\n",
        "<parameter name=\"body\">\n    line 1\n    line 2\n</parameter>\n",
        "</invoke>\n",
        "</function_calls>"
    );
    let ids: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let mut local_ids = Vec::with_capacity(32);
                    for _ in 0..32 {
                        let (text, calls) = separate_text_and_calls(payload);
                        assert_eq!(text, "Running checks.");
                        assert_eq!(calls.len(), 1);
                        let args: serde_json::Value =
                            serde_json::from_str(&calls[0].function.arguments).unwrap();
                        assert_eq!(args["body"], "    line 1\n    line 2");
                        local_ids.push(calls[0].id.clone());
                    }
                    local_ids
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect()
    });
    assert_eq!(ids.len(), 256);
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), 256);
}
