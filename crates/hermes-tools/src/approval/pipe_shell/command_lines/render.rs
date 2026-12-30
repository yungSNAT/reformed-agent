// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::ops::Range;

use super::super::lexer::Word;
use crate::approval::token_checks::base_command;

/// Programs whose plain arguments lose their quotes too, as the patterns name
/// their subcommands and targets (`systemctl 'reboot'`).
const PLAIN_ARGS: &[&str] = &[
    "rm",
    "dd",
    "systemctl",
    "init",
    "telinit",
    "docker",
    "apt",
    "apt-get",
    "yum",
    "dnf",
    "pacman",
    "brew",
    "cp",
    "mv",
    "install",
    "killall",
];

/// Where git's subcommand stands in `words`, the first of which is `git`.
pub(in crate::approval) fn git_subcommand_at<'w>(
    words: impl IntoIterator<Item = &'w str>,
) -> Option<usize> {
    let mut skip = true;
    words.into_iter().position(|word| {
        if std::mem::take(&mut skip) {
            return false;
        }
        skip = matches!(
            word,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        );
        !word.starts_with('-')
    })
}

/// Where the files of the sed at `at` start: past its scripts, as `'/etc/d'` is no path.
fn sed_files_at(words: &[&Word], at: usize) -> usize {
    let takes_script = |word: &str| {
        let group = word.starts_with('-') && !word.starts_with("--") && !word.contains('i');
        matches!(word, "--expression" | "--file") || group && word.ends_with(['e', 'f'])
    };
    let args = at + 1..words.len();
    let after_options = args.clone().rfind(|&i| takes_script(&words[i].value));
    let after_options = after_options.map(|i| i + 2);
    let mut operands = args.filter(|&i| !words[i].value.starts_with('-'));
    // The empty word is the suffix of BSD's `-i ''`.
    let first = operands.find(|&i| !words[i].value.is_empty());
    let end = after_options.or(first.map(|i| i + 1));
    end.map_or(words.len(), |end| end.min(words.len()))
}

/// Which `words` lose their quotes when plain, besides commands and options:
/// git's subcommand, sed's files or every argument of a program in `PLAIN_ARGS`.
pub(super) fn dequoted(words: &[&Word], start: Option<usize>) -> Range<usize> {
    let Some(at) = start.filter(|&at| !words[at].computed) else {
        return 0..0;
    };
    let program = base_command(&words[at].value);
    if program == "git" {
        let values = words[at..].iter().map(|word| word.value.as_str());
        return git_subcommand_at(values).map_or(0..0, |sub| at + sub..at + sub + 1);
    }
    if program == "sed" {
        return sed_files_at(words, at)..words.len();
    }
    if PLAIN_ARGS.contains(&program.as_str()) {
        return at..words.len();
    }
    0..0
}

/// The word as the shell passes it when it is a command, option or `dequoted`
/// word of plain characters, a command without its directory; else as written.
fn render<'a>(text: &'a str, word: &'a Word, command: bool, dequoted: bool) -> &'a str {
    let written = &text[word.start..word.end];
    let plain = !word.computed
        && !word.value.is_empty()
        && word
            .value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c));
    match (plain, command) {
        (true, true) => word
            .value
            .rsplit_once('/')
            .map_or(word.value.as_str(), |(_, name)| name),
        (true, false) if word.value.starts_with('-') || dequoted => &word.value,
        _ => written,
    }
}

/// The line that `words` make from `from` on. `commands` holds, in order, where
/// the wrappers and the program stand.
pub(super) fn line(
    text: &str,
    words: &[&Word],
    from: usize,
    commands: &[usize],
    dequoted: &Range<usize>,
) -> String {
    words[from..]
        .iter()
        .zip(from..)
        .map(|(word, at)| {
            let command = commands.binary_search(&at).is_ok();
            render(text, word, command, dequoted.contains(&at))
        })
        .collect::<Vec<_>>()
        .join(" ")
}
