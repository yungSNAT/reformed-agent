// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The tab's title, and opt-in OSC 21337 indicators that hold only fixed labels.
use std::io::Write;

use super::PickerKind;

const IDLE: &str = "indicator=#5b5b63;status=Idle;status-color=";
const BUSY: &str = "indicator=#9b7735;status=Working…;status-color=";
const WAITING: &str = "indicator=#005eb8;status=Waiting;status-color=";
const CLEAR: &str = "indicator=;status=;status-color=";

pub(super) struct TabStatus<W: Write> {
    output: W,
    prefix: &'static str,
    suffix: &'static str,
    last: Option<&'static str>,
    titled: bool,
    title: String,
}

impl<W: Write> TabStatus<W> {
    pub(super) fn new(output: W, env: impl Fn(&str) -> Option<String>) -> Self {
        let choice = env("HERMES_TUI_TAB_STATUS");
        let enabled = match choice.as_deref() {
            None => env("USER_TYPE").as_deref() == Some("ant"),
            Some(value) => value == "1",
        };
        let set = |key| env(key).is_some_and(|value| !value.is_empty());
        let (prefix, suffix) = if !enabled || set("NO_COLOR") {
            ("", "")
        } else if set("TMUX") {
            ("\x1bPtmux;\x1b\x1b]", "\x07\x1b\\")
        } else if set("STY") {
            ("\x1bP\x1b]", "\x07\x1b\\")
        } else if set("KITTY_WINDOW_ID")
            || env("TERM").is_some_and(|name| name.contains("kitty"))
            || env("TERM_PROGRAM").as_deref() == Some("kitty")
        {
            ("\x1b]", "\x1b\\")
        } else {
            ("\x1b]", "\x07")
        };
        Self {
            output,
            prefix,
            suffix,
            last: None,
            titled: choice.as_deref() != Some("0"),
            title: String::new(),
        }
    }

    pub(super) fn update(&mut self, processing: bool, picker: Option<&PickerKind>) {
        let label = if matches!(picker, Some(PickerKind::InteractiveQuestion { .. })) {
            WAITING
        } else if processing {
            BUSY
        } else {
            IDLE
        };
        self.set(Some(label));
    }

    /// Names the tab. `title` must hold no control characters.
    pub(super) fn set_title(&mut self, title: String) {
        if !self.titled || title == self.title {
            return;
        }
        // A title that cannot be written must not interrupt an active turn.
        let result = write!(self.output, "\x1b]0;{title}\x07").and_then(|()| self.output.flush());
        if result.is_ok() {
            self.title = title;
        }
    }

    fn set(&mut self, label: Option<&'static str>) {
        if self.prefix.is_empty() || label == self.last {
            return;
        }
        // A failed optional indicator must not interrupt an active turn.
        let result = write!(
            self.output,
            "{}21337;{}{}",
            self.prefix,
            label.unwrap_or(CLEAR),
            self.suffix
        )
        .and_then(|()| self.output.flush());
        if result.is_ok() {
            self.last = label;
        }
    }
}

impl<W: Write> Drop for TabStatus<W> {
    fn drop(&mut self) {
        self.set(None);
        self.set_title(String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequence(vars: &[(&str, &str)]) -> String {
        let mut bytes = Vec::new();
        {
            let mut tab = TabStatus::new(&mut bytes, |key| {
                vars.iter().find(|v| v.0 == key).map(|v| v.1.to_owned())
            });
            let question = PickerKind::InteractiveQuestion {
                prompt: "Never send question text to the tab".into(),
            };
            tab.update(false, None);
            tab.update(false, None);
            tab.update(false, Some(&PickerKind::ModelProvider));
            tab.update(false, Some(&PickerKind::Skin));
            tab.update(false, Some(&PickerKind::Personality));
            tab.update(false, Some(&PickerKind::Backtrack));
            tab.update(true, None);
            tab.update(true, Some(&PickerKind::Skin));
            tab.update(true, Some(&question));
            tab.set(None);
            tab.set(None);
            tab.update(false, Some(&question));
        }
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn tab_status_is_opt_in_and_respects_an_explicit_opt_out() {
        assert_eq!(sequence(&[]), "");
        assert_eq!(sequence(&[("USER_TYPE", "other")]), "");
        assert_eq!(
            sequence(&[("USER_TYPE", "ant"), ("HERMES_TUI_TAB_STATUS", "0")]),
            ""
        );
        assert_eq!(
            sequence(&[("HERMES_TUI_TAB_STATUS", "1"), ("NO_COLOR", "1")]),
            ""
        );
        let mut unused = Vec::new();
        drop(TabStatus::new(&mut unused, |name| {
            (name == "HERMES_TUI_TAB_STATUS").then(|| "1".to_owned())
        }));
        assert!(unused.is_empty());
    }

    #[test]
    fn a_title_is_written_when_it_changes_and_cleared_at_the_end() {
        let titles = |choice: Option<&str>| {
            let mut bytes = Vec::new();
            {
                let mut tab = TabStatus::new(&mut bytes, |name| {
                    let choice = choice.map(str::to_owned);
                    choice.filter(|_| name == "HERMES_TUI_TAB_STATUS")
                });
                for title in ["one", "one", "two"] {
                    tab.set_title(title.to_owned());
                }
            }
            String::from_utf8(bytes).unwrap()
        };
        assert_eq!(titles(None), "\x1b]0;one\x07\x1b]0;two\x07\x1b]0;\x07");
        assert_eq!(titles(Some("0")), "");
    }

    #[test]
    fn a_title_that_was_not_written_is_tried_again() {
        let mut full = [];
        let mut spare = [0u8; 20];
        let mut tab = TabStatus::new(&mut full[..], |_| None);
        tab.set_title("one".to_owned());
        tab.output = &mut spare[..];
        tab.set_title("one".to_owned());
        drop(tab);
        assert!(spare.starts_with(b"\x1b]0;one\x07\x1b]0;\x07"));
    }

    #[test]
    fn tab_status_retries_a_failed_write_without_claiming_the_update() {
        let mut full = [];
        let mut spare = [0u8; 100];
        let mut tab = TabStatus::new(&mut full[..], |name| {
            (name == "HERMES_TUI_TAB_STATUS").then(|| "1".to_owned())
        });
        tab.update(true, None);
        assert_eq!(tab.last, None);
        tab.output = &mut spare[..];
        tab.update(true, None);
        assert_eq!(tab.last, Some(BUSY));
        drop(tab);
        assert!(spare.starts_with(b"\x1b]21337;indicator=#9b7735;status=Working"));
    }

    #[test]
    fn tab_status_emits_distinct_indicators_and_clears_stale_fields() {
        let expected = concat!(
            "\x1b]21337;indicator=#5b5b63;status=Idle;status-color=\x07",
            "\x1b]21337;indicator=#9b7735;status=Working…;status-color=\x07",
            "\x1b]21337;indicator=#005eb8;status=Waiting;status-color=\x07",
            "\x1b]21337;indicator=;status=;status-color=\x07",
            "\x1b]21337;indicator=#005eb8;status=Waiting;status-color=\x07",
            "\x1b]21337;indicator=;status=;status-color=\x07",
        );
        let enabled = ("HERMES_TUI_TAB_STATUS", "1");
        assert_eq!(sequence(&[enabled]), expected);
        assert_eq!(sequence(&[enabled, ("NO_COLOR", "")]), expected);
        assert_eq!(sequence(&[("USER_TYPE", "ant")]), expected);
        assert_eq!(sequence(&[enabled, ("TMUX", ""), ("STY", "")]), expected);
        for term in [
            ("TERM", "xterm-kitty"),
            ("TERM_PROGRAM", "kitty"),
            ("KITTY_WINDOW_ID", "7"),
        ] {
            assert_eq!(
                sequence(&[enabled, term]),
                expected.replace('\x07', "\x1b\\")
            );
        }
        let wrapped = expected.replace('\x07', "\x07\x1b\\");
        assert_eq!(
            sequence(&[enabled, ("TMUX", "1"), ("STY", "1")]),
            wrapped.replace("\x1b]", "\x1bPtmux;\x1b\x1b]")
        );
        assert_eq!(
            sequence(&[enabled, ("STY", "1")]),
            wrapped.replace("\x1b]", "\x1bP\x1b]")
        );
    }
}
