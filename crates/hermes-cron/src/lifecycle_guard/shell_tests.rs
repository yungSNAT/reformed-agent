// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The tokenizer's comment and quoted-newline handling.

use super::*;

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn a_comment_runs_to_the_end_of_its_line() {
    assert_eq!(shlex_tokens("x #abc\ny z"), Ok(words(&["x", "y", "z"])));
    assert_eq!(shlex_tokens("x;#c\n;y"), Ok(words(&["x", ";", ";", "y"])));
}

#[test]
fn a_single_quoted_newline_is_data() {
    assert_eq!(
        command_segments("echo 'a\nb' && ls"),
        [words(&["echo", "a\nb"]), words(&["ls"])]
    );
    assert_eq!(
        command_segments("echo \"it's\nok\""),
        [words(&["echo", "it's\nok"])]
    );
}
