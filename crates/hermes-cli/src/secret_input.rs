// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Reads an API key, token or password without showing it on screen.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::io::{self, BufRead, IsTerminal, Write};

#[cfg(unix)]
use unix::HiddenTyping;
#[cfg(windows)]
use windows::HiddenTyping;

/// Reads one line of standard input, trimmed. At a terminal, what is typed stays
/// hidden and only its length is shown.
pub fn read_secret_line() -> io::Result<String> {
    read_secret(&mut io::stdin().lock())
}

/// Reads like [`read_secret_line`] for a caller that has locked standard input.
pub(crate) fn read_secret(stdin: &mut impl BufRead) -> io::Result<String> {
    // Unit tests pass their own input and must leave the terminal they run in alone.
    let hidden = (!cfg!(test)).then(HiddenTyping::start).flatten();
    read_secret_with(stdin, hidden)
}

fn read_secret_with(stdin: &mut impl BufRead, hidden: Option<HiddenTyping>) -> io::Result<String> {
    // Git Bash can give a Windows program pipes, which it cannot stop from showing the keys.
    let shown = io::stdin().is_terminal().then_some("(shown as you type) ");
    let note = hidden.as_ref().map_or(shown, |_| Some("(hidden) "));
    print!("{}", note.unwrap_or_default());
    let _ = io::stdout().flush();

    let mut line = String::new();
    let read = read_input(stdin, hidden.as_ref(), &mut line);
    if hidden.is_some() {
        // A stray Ctrl+Z would otherwise be saved, unseen, as part of the key.
        line.retain(|c| !c.is_control());
    }
    let secret = line.trim();
    if hidden.is_some() {
        drop(hidden);
        match (read.is_ok(), secret.chars().count()) {
            (false, _) | (true, 0) => println!(),
            (true, count) => println!("{count} characters read"),
        }
    }
    read.map(|()| secret.to_string())
}

fn read_input(
    stdin: &mut impl BufRead,
    hidden: Option<&HiddenTyping>,
    line: &mut String,
) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(guard) = hidden {
        *line = unix::read_line_interruptible(guard.fd())?;
        return Ok(());
    }
    let _ = hidden;
    stdin.read_line(line).map(|_| ())
}
