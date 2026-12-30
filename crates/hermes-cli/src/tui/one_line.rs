// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Names and titles from a model or the disk, made safe to show on one line.

use hermes_tools::ansi_strip::strip_ansi;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// `text` without terminal codes, line breaks or characters that nobody can see.
pub(super) fn plain(text: &str) -> String {
    crate::kanban::sanitize_text(&strip_ansi(text))
}

/// `text`, or as much of its start as fits `width` columns with a mark.
pub(super) fn keep_start(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let end = fitting(text.chars(), width.saturating_sub(1));
    format!("{}…", &text[..end])
}

/// `text`, or as much of its end as fits `width` columns with a mark.
pub(super) fn keep_end(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let kept = fitting(text.chars().rev(), width.saturating_sub(1));
    format!("…{}", &text[text.len() - kept..])
}

/// How many bytes of `chars` fit `width` columns.
fn fitting(chars: impl Iterator<Item = char>, width: usize) -> usize {
    let mut used = 0usize;
    chars
        .take_while(|ch| {
            used += ch.width().unwrap_or(0);
            used <= width
        })
        .map(char::len_utf8)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_one_line_that_cannot_control_the_terminal() {
        assert_eq!(plain("  Rake\r\n\tthe  leaves\n"), "Rake the leaves");
        assert_eq!(plain("\u{1b}[31mred\u{1b}[0m \u{9b}2Jbox"), "red box");
        assert_eq!(plain("a\u{1b}]0;gone\u{7}b\u{7}c\u{8}d"), "abcd");
        assert_eq!(plain("fix\u{202e}\u{2066}\u{200b}ed"), "fixed");
    }

    #[test]
    fn a_long_text_loses_its_end() {
        assert_eq!(keep_start("abc", 3), "abc");
        assert_eq!(keep_start("abcd", 3), "ab…");
        // Each of these characters takes 2 columns.
        assert_eq!(keep_start("園芸計画", 8), "園芸計画");
        assert_eq!(keep_start("園芸計画", 7), "園芸計…");
        assert_eq!(keep_start("園芸計画", 6), "園芸…");
        assert_eq!(keep_start("abcd", 0), "…");
    }

    #[test]
    fn a_long_path_loses_its_start() {
        assert_eq!(keep_end("a/b", 3), "a/b");
        assert_eq!(keep_end("a/bc", 3), "…bc");
        assert_eq!(keep_end("園芸計画", 8), "園芸計画");
        assert_eq!(keep_end("園芸計画", 6), "…計画");
        assert_eq!(keep_end("園芸計画", 5), "…計画");
        assert_eq!(keep_end("a/bc", 0), "…");
    }
}
