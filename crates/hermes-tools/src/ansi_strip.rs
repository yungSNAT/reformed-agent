// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Terminal escape sequences removed from command output before the model
//! sees it.
//!
//! Port of upstream `tools/ansi_strip.py`: a model that sees colour codes in
//! tool output copies them into the files it writes. Covers ECMA-48: CSI
//! (private `?` prefix, colon parameters, intermediate bytes), OSC ended by
//! BEL or ST, DCS, SOS, PM and APC strings, nF escapes, single-byte Fp, Fe
//! and Fs escapes, and 8-bit C1 controls. Unlike upstream, an escape inside a
//! string cancels it, as in a terminal, so a search for the end of a string
//! never passes the next escape and long input takes linear time.

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

fn escape_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            // OSC, ended by BEL or ST
            r"(?:\x1b\]|\x{9d})[^\x07\x1b\x{9c}\x{9d}]*(?:\x07|\x1b\\|\x{9c})",
            // DCS, SOS, PM and APC, ended by ST
            r"|(?:\x1b[PX^_]|[\x{90}\x{98}\x{9e}\x{9f}])",
            r"[^\x1b\x{90}\x{98}\x{9c}\x{9e}\x{9f}]*(?:\x1b\\|\x{9c})",
            r"|(?:\x1b\[|\x{9b})[\x30-\x3f]*[\x20-\x2f]*[\x40-\x7e]", // CSI
            r"|\x1b[\x20-\x2f]+[\x30-\x7e]",                          // nF
            r"|\x1b[\x30-\x7e]",                                      // Fp, Fe, Fs
            r"|[\x{80}-\x{9f}]",                                      // other C1 controls
        ))
        .expect("ANSI escape regex")
    })
}

/// `text` without its terminal escape sequences; borrowed when it has none.
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    let has_escape = text
        .chars()
        .any(|c| c == '\u{1b}' || ('\u{80}'..='\u{9f}').contains(&c));
    if !has_escape {
        return Cow::Borrowed(text);
    }
    escape_regex().replace_all(text, "")
}

/// `text` made safe to print to a terminal: no escape sequences and no control
/// characters but tab and newline. A carriage return becomes a newline, so text
/// after it cannot overwrite what came before.
pub fn sanitize_display_text(text: &str) -> String {
    strip_ansi(text)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|&c| !c.is_control() || c == '\t' || c == '\n')
        .collect()
}

/// Where a sequence that `text` ends in the middle of starts, or the length of
/// `text`. Text that arrives in chunks can end so; [`strip_ansi`] would leave
/// the sequence's own text behind. A string sequence, such as a link's address,
/// is not taken to go past the end of its line.
pub fn unfinished_escape_at(text: &str) -> usize {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            // OSC
            r"(?:(?:\x1b\]|\x{9d})(?:[^\x07\x1b\x{9c}\n]|\x1b[^\x07\x1b\n\\])*\x1b?",
            // DCS, SOS, PM and APC
            r"|(?:\x1b[PX^_]|[\x{90}\x{98}\x{9e}\x{9f}])",
            r"(?:[^\x1b\x{9c}\n]|\x1b[^\x1b\n\\])*\x1b?",
            r"|(?:\x1b\[|\x{9b})[\x30-\x3f]*[\x20-\x2f]*", // CSI
            r"|\x1b[\x20-\x2f]*)$",                        // nF or a lone ESC
        ))
        .expect("unfinished ANSI escape regex")
    })
    .find(text)
    .map_or(text.len(), |found| found.start())
}

/// Strip escape sequences from every string in `value`, such as a process
/// poll's output, before it is serialised: in JSON text they are escaped and
/// [`strip_ansi`] would no longer see them.
pub fn strip_ansi_in_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let Cow::Owned(stripped) = strip_ansi(text) {
                *text = stripped;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_ansi_in_value),
        Value::Object(fields) => fields.values_mut().for_each(strip_ansi_in_value),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{sanitize_display_text, strip_ansi, strip_ansi_in_value, unfinished_escape_at};

    /// Cases from upstream `tests/tools/test_ansi_strip.py`.
    #[test]
    fn removes_every_kind_of_escape_sequence() {
        let cases = [
            ("\x1b[0m", ""),
            ("\x1b[31;1m", ""),
            ("\x1b[38;2;255;0;0m", ""),
            ("\x1b[38:2:255:0:0m\x1b[48:2:0:255:0m", ""),
            ("\x1b[?25h\x1b[?25l\x1b[?1049l\x1b[?2004h", ""),
            ("\x1b[0 q\x1b[2 q\x1b[6 q", ""),
            ("\x1b]0;title\x07", ""),
            ("\x1b]0;title\x1b\\", ""),
            (
                "\x1b]8;;https://example.com\x1b\\click\x1b]8;;\x1b\\",
                "click",
            ),
            ("\x1b7\x1b8\x1b=\x1b>", ""),
            ("\x1bM\x1bc\x1bD\x1bE", ""),
            ("\x1b(A\x1b(B\x1b(0", ""),
            ("\x1bP+q\x1b\\", ""),
            ("\u{9b}31m\u{9b}38;2;255;0;0m", ""),
            ("\u{9c}\u{9d}\u{90}", ""),
            (
                "\x1b[32m#!/usr/bin/env python3\x1b[0m\nprint('hello')",
                "#!/usr/bin/env python3\nprint('hello')",
            ),
            ("\x1b[1m\x1b[31m\x1b[42mhello\x1b[0m", "hello"),
            (
                "def foo(\x1b[33m):\x1b[0m\n    return 42",
                "def foo():\n    return 42",
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(strip_ansi(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn an_unfinished_string_hides_no_text_and_costs_no_repeated_search() {
        for (raw, expected) in [
            ("\x1b_one\ntwo\x1b\\three", "three"),
            ("\u{9d}0;title\x07one\u{9d}0;title\u{9c}two", "onetwo"),
            ("\x1b]one\x1b[31mtwo", "onetwo"),
            ("\x1bPone\x1b[0mtwo", "onetwo"),
            ("\u{9d}one\u{9d}two", "onetwo"),
            // An 8-bit opener or end goes with a 7-bit one.
            (
                "\u{9d}8;;https://hidden.example\x1b\\the docs\u{9d}8;;\x1b\\ now",
                "the docs now",
            ),
            ("\x1b]8;;https://hidden.example\u{9c}the docs", "the docs"),
            (
                "\u{9d}8;;https://hidden.example\x1b\\the docs\x1b]8;;\x07 now",
                "the docs now",
            ),
            ("\u{90}one\u{9c}two\u{9f}three\x1b\\", "two"),
            ("\u{98}one\u{9e}two", "onetwo"),
        ] {
            assert_eq!(strip_ansi(raw), expected, "{raw:?}");
        }
        for opener in ["\x1b]", "\x1bP", "\u{9d}", "\u{90}", "\u{9d}\u{90}"] {
            let text = opener.repeat(100_000);
            assert_eq!(strip_ansi(&text), "", "{opener:?}");
        }
    }

    #[test]
    fn display_text_keeps_no_escape_or_control_but_tab_and_newline() {
        let cases = [
            ("", ""),
            ("caf\u{e9}\tone\ntwo", "caf\u{e9}\tone\ntwo"),
            (
                "_count_r\x1b[13;2:3uows\tindent\n\x00two\x7f",
                "_count_rows\tindent\ntwo",
            ),
            (
                "hello \x1b[2J\x1b]0;pwned\x07 world \u{9b}31m red\x07",
                "hello  world  red",
            ),
            ("one\r\ntwo\rthree", "one\ntwo\nthree"),
            ("back\x08space \x1b", "backspace "),
        ];
        for (raw, expected) in cases {
            assert_eq!(sanitize_display_text(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn strips_every_string_in_a_json_value() {
        let mut value = serde_json::json!({
            "status": "running",
            "output": "\x1b[1mbuild\x1b[0m ok",
            "lines": ["\x1b[33mwarn\x1b[0m", 3]
        });
        strip_ansi_in_value(&mut value);
        assert_eq!(
            value,
            serde_json::json!({"status": "running", "output": "build ok", "lines": ["warn", 3]})
        );
    }

    #[test]
    fn finds_a_sequence_that_the_text_ends_inside() {
        for (whole, unfinished) in [
            ("", ""),
            ("plain", ""),
            ("line\n", ""),
            ("a\x1b[31mb", ""),
            ("a\x1b]8;;https://hid\x07b", ""),
            ("a\x1b]8;;https://hid\x1b\\b", ""),
            ("a\x1bPq\x1b\\b", ""),
            ("a\x1b(B", ""),
            ("a", "\x1b"),
            ("a", "\x1b["),
            ("a", "\x1b[38;2 "),
            ("a", "\x1b("),
            ("a", "\x1b]"),
            ("a", "\x1b]8;;https://hid"),
            ("a", "\x1b]8;;https://hid\x1b"),
            ("a", "\x1b]8;;https://hid\x1b[0m"),
            ("a", "\x1bPq"),
            ("a", "\x1bPq\x1b"),
            ("a", "\u{9b}31"),
            ("a", "\u{9d}8;;https://hid"),
            ("\x1b]8;;https://hid\x1b\\docs", "\x1b]8;;"),
            // A sequence that never ends hides no later line.
            ("a\x1b]8;;https://hid\nb", ""),
            ("a\x1bPq\nb", ""),
            ("a\u{9d}8;;https://hid\nb", ""),
        ] {
            let text = format!("{whole}{unfinished}");
            assert_eq!(unfinished_escape_at(&text), whole.len(), "{text:?}");
        }
    }

    #[test]
    fn leaves_clean_text_alone() {
        for text in [
            "",
            "normal text",
            "line1\nline2\ttab",
            "emoji \u{1f389} and \u{f1} caf\u{e9}",
            "path = 'C:\\\\Users\\\\test'",
            "arr[0] = arr[31]",
        ] {
            assert!(matches!(strip_ansi(text), std::borrow::Cow::Borrowed(t) if t == text));
        }
    }
}
